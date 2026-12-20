#[cfg(test)]
mod login_tests;
pub mod scan;
pub mod wechat;
mod wecom;
use aes::{
    Aes128,
    cipher::{Block, BlockEncrypt, KeyInit},
};
use anyhow::{Context, Result, ensure};
use std::{fmt::Write, net::SocketAddrV4};
use tokio_tungstenite::tungstenite::{
    client::IntoClientRequest,
    http::{HeaderValue, Request},
};

fn gateway(endpoint: SocketAddrV4) -> String {
    // IPv4 text is at most 15 bytes, so CFB uses only the initial block.
    let key = b"wrdvpnisthebest!";
    let cipher = Aes128::new(key.into());
    let mut block = Block::<Aes128>::from(*key);
    cipher.encrypt_block(&mut block);
    let mut url = format!(
        "wss://webvpn.szut.edu.cn/ws-{}/77726476706e69737468656265737421",
        endpoint.port()
    );
    for (byte, mask) in endpoint.ip().to_string().bytes().zip(block) {
        write!(url, "{:02x}", byte ^ mask).unwrap();
    }
    url.push('/');
    url
}

pub fn request(endpoint: SocketAddrV4, cookie: &str) -> Result<Request<()>> {
    ensure!(
        !cookie.trim().is_empty(),
        "WebVPN requires a valid Cookie header on stdin"
    );
    let mut request = gateway(endpoint).into_client_request()?;
    let mut header = HeaderValue::from_str(cookie.trim()).context("invalid Cookie header")?;
    header.set_sensitive(true);
    request.headers_mut().insert("Cookie", header);
    Ok(request)
}

use anyhow::bail;
use num_bigint::BigUint;
use reqwest::{
    Client, Url,
    cookie::{CookieStore, Jar},
    redirect::Policy,
};
use std::{sync::Arc, time::Duration};

const ROOT: &str = "https://webvpn.szut.edu.cn";
const WEBVPN_SERVICE: &str = "https://webvpn.szut.edu.cn/login?cas_login=true";
const CAS: &str = "/https/77726476706e69737468656265737421f3f652d2342a7d44300d8db9d6562d/cas/";
const PROBE: &str = "/http/77726476706e69737468656265737421a1a70fcd7f7e3b02305adbf5/";
const TICKET: &str = "wengine_vpn_ticketwebvpn_szut_edu_cn";

/// Extract just the validated session cookie without constructing an HTTP client.
pub fn ticket(header: &str) -> Result<String> {
    let value = header
        .split(';')
        .map(str::trim)
        .find_map(|item| item.strip_prefix(TICKET)?.strip_prefix('='))
        .context("missing WebVPN ticket")?;
    ensure!(
        !value.is_empty() && value.bytes().all(|c| c.is_ascii_graphic()),
        "invalid WebVPN ticket"
    );
    Ok(format!("{TICKET}={value}"))
}

#[derive(serde::Deserialize)]
struct PublicKey {
    modulus: String,
    exponent: String,
}
impl PublicKey {
    fn encode(&self, plain: &str) -> Result<String> {
        let modulus =
            BigUint::parse_bytes(self.modulus.as_bytes(), 16).context("invalid public key")?;
        let exponent =
            BigUint::parse_bytes(self.exponent.as_bytes(), 16).context("invalid exponent")?;
        ensure!(
            (512..=4096).contains(&modulus.bits()) && exponent.bits() <= 32,
            "unexpected public key"
        );
        let width = 2 * (modulus.bits().div_ceil(16) as usize - 1);
        ensure!(
            !plain.is_empty() && plain.is_ascii() && plain.len() <= width,
            "invalid input length or characters"
        );
        let bytes: Vec<_> = plain.bytes().rev().collect();
        let hex = BigUint::from_bytes_le(&bytes)
            .modpow(&exponent, &modulus)
            .to_str_radix(16);
        Ok(format!("{hex:0>width$}", width = hex.len().div_ceil(4) * 4))
    }
}

fn input(html: &str, name: &str) -> Result<String> {
    let input = regex::Regex::new(r#"(?is)<input\b[^>]*>"#)?;
    let attrs = regex::Regex::new(r#"(?i)\b(name|value)\s*=\s*["']([^"']*)["']"#)?;
    for field in input.find_iter(html) {
        let mut key = None;
        let mut val = None;
        for attr in attrs.captures_iter(field.as_str()) {
            if attr[1].eq_ignore_ascii_case("name") {
                key = Some(attr[2].to_owned());
            } else {
                val = Some(attr[2].to_owned());
            }
        }
        if key.as_deref() == Some(name) {
            return val.context("missing authentication form value");
        }
    }
    bail!("missing authentication field {name}")
}

fn http_error(error: reqwest::Error) -> anyhow::Error {
    error.without_url().into()
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CodeSource {
    Request,
    Existing,
}

fn code_already_sent(status: &str, email: bool) -> Result<bool> {
    match status.trim().trim_matches('"') {
        "success" => Ok(false),
        "valid" => Ok(true),
        "unbind" if email => bail!("email not bound to a CAS account"),
        _ => bail!("verification request rejected"),
    }
}

pub const ACTIVATION_PROMPT: &str = "Current password to activate WebVPN: ";
const PASSWORD_PATH: &str = "/im/securitycenter/modifyPwd/";

fn activation_form<'a>(root: &Url, page: &Url, html: &'a str) -> Result<Option<(Url, &'a str)>> {
    let on_password_page = page.path().ends_with(&format!("{PASSWORD_PATH}index.zf"));
    if !on_password_page && !html.contains("upPwd") {
        return Ok(None);
    }
    let form = regex::Regex::new(r#"(?is)<form\b[^>]*\sid\s*=\s*["']upPwd["'][^>]*>"#)?;
    let action = regex::Regex::new(r#"(?i)\saction\s*=\s*["']([^"']+)["']"#)?;
    let tag = form.find(html);
    let target = tag
        .and_then(|t| action.captures(t.as_str()))
        .map(|attrs| page.join(&attrs[1]))
        .transpose()?;
    let target = match target {
        Some(url) => url,
        None if on_password_page => page.join("update.zf")?,
        None => return Ok(None),
    };
    ensure!(
        page.origin() == root.origin()
            && target.origin() == root.origin()
            && target
                .path()
                .ends_with(&format!("{PASSWORD_PATH}update.zf"))
            && target.username().is_empty()
            && target.password().is_none(),
        "unexpected password form"
    );
    let fields = if let Some(tag) = tag {
        let inner = &html[tag.end()..];
        let end = regex::Regex::new(r"(?i)</form\s*>")?
            .find(inner)
            .context("unexpected password form")?;
        &inner[..end.start()]
    } else {
        html
    };
    Ok(Some((target, fields)))
}

// The standard form uses two submitted pairs. Some versions also name a
// confirmation input. Only use the names provided by this validated form.
fn activation_fields(body: &str, encoded: &str) -> Result<Vec<(String, String)>> {
    let mut fields = Vec::new();
    for name in ["subOldPwd", "subNewPwd", "oldPassword", "newPassword"] {
        fields.push((name.to_owned(), encoded.to_owned()));
    }
    let tags = regex::Regex::new(r"(?is)<input\b[^>]*>")?;
    let name = regex::Regex::new(r#"(?i)\sname\s*=\s*["']([^"']+)["']"#)?;
    let password = regex::Regex::new(r#"(?i)\stype\s*=\s*["']?password\b"#)?;
    for tag in tags.find_iter(body) {
        let Some(key) = name.captures(tag.as_str()) else {
            continue;
        };
        let key = &key[1];
        if (password.is_match(tag.as_str())
            || matches!(
                key,
                "confirmPassword" | "repeatPassword" | "subConfirmPwd" | "rePassword"
            ))
            && !matches!(key, "username" | "url")
            && !fields.iter().any(|(k, _)| k == key)
        {
            fields.push((key.to_owned(), encoded.to_owned()));
        }
    }
    Ok(fields)
}

pub struct Session {
    jar: Arc<Jar>,
    client: Client,
    check: Client,
    root: Url,
}

impl Session {
    pub fn valid_header(header: &str) -> bool {
        ticket(header).is_ok()
    }

    pub fn new(header: Option<&str>) -> Result<Self> {
        let jar = Arc::new(Jar::default());
        let root = Url::parse(ROOT)?;
        if let Some(header) = header {
            jar.add_cookie_str(&format!("{}; Path=/; Secure", ticket(header)?), &root);
        }
        let make = || {
            Client::builder()
                .cookie_provider(jar.clone())
                .no_proxy()
                .timeout(Duration::from_secs(45))
                .user_agent("Mozilla/5.0 Chrome/124 Safari/537.36")
        };
        let client = make()
            .redirect(Policy::custom(|attempt| {
                if attempt.previous().len() >= 12
                    || attempt.url().scheme() != "https"
                    || !matches!(
                        attempt.url().host_str(),
                        Some("webvpn.szut.edu.cn" | "cas.szut.edu.cn")
                    )
                {
                    attempt.stop()
                } else {
                    attempt.follow()
                }
            }))
            .build()?;
        let check = make().redirect(Policy::none()).build()?;
        Ok(Self {
            jar,
            client,
            check,
            root,
        })
    }

    pub fn cookie(&self) -> Result<String> {
        ticket(
            self.jar
                .cookies(&self.root)
                .context("session has no cookies")?
                .to_str()?,
        )
    }

    pub async fn valid(&self) -> Result<bool> {
        let response = self
            .check
            .get(self.root.join(PROBE)?)
            .send()
            .await
            .map_err(http_error)?;
        let location = response
            .headers()
            .get("location")
            .and_then(|h| h.to_str().ok())
            .unwrap_or("");
        if response.status().is_redirection() {
            let url = self.root.join(location)?;
            if url.origin() == self.root.origin() && url.path().ends_with("/indexcs/simple.jsp") {
                let mut results = url.query_pairs().filter(|(key, _)| key == "loginErr");
                if results.next().is_some_and(|(_, value)| value == "0") && results.next().is_none()
                {
                    return Ok(true);
                }
            }
            if url.path().ends_with("/login") {
                return Ok(false);
            }
        }
        bail!("unexpected session response {}", response.status())
    }

    pub async fn refresh(&self) -> Result<bool> {
        if !self.valid().await? {
            return Ok(false);
        }
        let response = self
            .check
            .get(self.root.join("/wengine-vpn/cookie")?)
            .query(&[
                ("method", "get"),
                ("host", "cas.szut.edu.cn"),
                ("scheme", "https"),
                ("path", "/personal-center"),
                (
                    "vpn_timestamp",
                    &chrono::Utc::now().timestamp_millis().to_string(),
                ),
            ])
            .send()
            .await
            .map_err(http_error)?;
        if response.status().is_redirection() {
            return self.valid().await;
        }
        ensure!(
            response.status().is_success(),
            "refresh returned {}",
            response.status()
        );
        self.cookie()?;
        Ok(true)
    }

    async fn prepare(&self) -> Result<(String, String)> {
        let mut login = self.root.join(CAS)?.join("login")?;
        login
            .query_pairs_mut()
            .append_pair("service", WEBVPN_SERVICE);
        let login = login.to_string();
        let get = |url: String| async move {
            self.client
                .get(url)
                .send()
                .await
                .map_err(http_error)?
                .error_for_status()
                .map_err(http_error)?
                .text()
                .await
                .map_err(http_error)
        };
        get(login.clone()).await?;
        self.client
            .get(
                self.root
                    .join("/set-fingerprint?fingerprint=5a0b00fe6ae8277a4bfadd4e103f6e1c")?,
            )
            .header("Referer", self.root.join("/fingerprint")?.as_str())
            .send()
            .await
            .map_err(http_error)?
            .error_for_status()
            .map_err(http_error)?;
        let html = get(login.clone()).await?;
        Ok((login, html))
    }

    pub async fn authenticate(
        &self,
        identity: &str,
        source: CodeSource,
        mut prompt: impl FnMut(&str) -> Result<String>,
    ) -> Result<()> {
        let email = identity.contains('@');
        let (path, param) = if email {
            ("sendEmailYzm", "email")
        } else {
            ensure!(
                identity.len() == 11 && identity.bytes().all(|c| c.is_ascii_digit()),
                "expected email or mobile number"
            );
            ("sedsms", "mobile")
        };
        let (login, html) = self.prepare().await?;
        let execution = input(&html, "execution")?;
        let cas = self.root.join(CAS)?;
        let existing = if source == CodeSource::Request {
            let status = self
                .client
                .get(cas.join(&format!("v2/services/{path}"))?)
                .query(&[(param, identity)])
                .send()
                .await
                .map_err(http_error)?
                .error_for_status()
                .map_err(http_error)?
                .text()
                .await
                .map_err(http_error)?;
            code_already_sent(&status, email)?
        } else {
            true
        };
        let key: PublicKey = self
            .client
            .get(cas.join("v2/getPubKey")?)
            .send()
            .await
            .map_err(http_error)?
            .error_for_status()
            .map_err(http_error)?
            .json()
            .await
            .map_err(http_error)?;
        let code = prompt(if existing {
            "Existing verification code: "
        } else {
            "Verification code: "
        })?;
        let encrypted = key.encode(code.trim())?;
        let response = self
            .client
            .post(&login)
            .header("Origin", ROOT)
            .header("Referer", &login)
            .form(&[
                ("username", identity),
                ("password", &encrypted),
                ("execution", &execution),
                ("rememberMe", "true"),
                ("_eventId", "submit"),
            ])
            .send()
            .await
            .map_err(http_error)?;
        let page = response.url().clone();
        let body = response
            .error_for_status()
            .map_err(http_error)?
            .text()
            .await
            .map_err(http_error)?;
        if let Some((target, form)) = activation_form(&self.root, &page, &body)? {
            let username = input(form, "username")?;
            let url = input(form, "url")?;
            let ajax = |path: &str| -> Result<reqwest::RequestBuilder> {
                Ok(self
                    .check
                    .get(target.join(path)?)
                    .header("Referer", page.as_str())
                    .header("X-Requested-With", "XMLHttpRequest"))
            };
            let public = ajax("getPublicKey.zf")?
                .send()
                .await
                .map_err(http_error)?
                .error_for_status()
                .map_err(http_error)?
                .text()
                .await
                .map_err(http_error)?;
            let (modulus, exponent) = public.trim().split_once(';').context("invalid form key")?;
            let key = PublicKey {
                modulus: modulus.into(),
                exponent: exponent.into(),
            };
            let encoded = key.encode(&prompt(ACTIVATION_PROMPT)?)?;
            let mut fields = activation_fields(form, &encoded)?;
            fields.extend([("username".into(), username), ("url".into(), url)]);
            let allowed = ajax("checkMmcl.zf")?
                .query(&[("subNewPwd", &encoded)])
                .send()
                .await
                .map_err(http_error)?
                .error_for_status()
                .map_err(http_error)?
                .text()
                .await
                .map_err(http_error)?;
            ensure!(allowed.trim() == "true", "password policy rejected");
            let result = self
                .check
                .post(target)
                .header("Origin", ROOT)
                .header("Referer", page.as_str())
                .form(&fields)
                .send()
                .await
                .map_err(http_error)?
                .error_for_status()
                .map_err(http_error)?
                .text()
                .await
                .map_err(http_error)?;
            ensure!(
                result.contains("修改密码成功"),
                "CAS password update could not be confirmed"
            );
            self.client
                .get(self.root.join("/login?cas_login=true")?)
                .send()
                .await
                .map_err(http_error)?
                .error_for_status()
                .map_err(http_error)?;
        }
        ensure!(self.valid().await?, "WebVPN login failed");
        self.cookie()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticket_is_scoped_and_stripped() {
        let raw = format!("other=ignored; {TICKET}=value; third=ignored");
        assert_eq!(ticket(&raw).unwrap(), format!("{TICKET}=value"));
        assert!(ticket("other=foo").is_err());
        assert!(ticket(&format!("{TICKET}=foo\r\nInjected: bar")).is_err());
    }

    #[test]
    fn parse_execution_in_either_order() {
        assert_eq!(
            input(
                "<input type='hidden' value='a-b' name='execution'>",
                "execution"
            )
            .unwrap(),
            "a-b"
        );
        assert!(input("<input name='username' value='other'>", "execution").is_err());
    }

    #[test]
    fn cached_session_uses_only_webvpn_ticket() {
        let header = format!("other=private; {TICKET}=abc");
        let session = Session::new(Some(&header)).unwrap();
        assert_eq!(session.cookie().unwrap(), format!("{TICKET}=abc"));
    }
    #[tokio::test]
    async fn renewal_picks_up_rotated_ticket_and_detects_expiry() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut session = Session::new(None).unwrap();
        session.root = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        session
            .jar
            .add_cookie_str(&format!("{TICKET}=initial; Path=/"), &session.root);
        let mock = tokio::spawn(async move {
            for (i, response) in [
                "302 Found\r\nLocation: /indexcs/simple.jsp?loginErr=0".to_owned(),
                format!("200 OK\r\nSet-Cookie: {TICKET}=rotated; Path=/"),
                "302 Found\r\nLocation: /login".to_owned(),
                "503 Unavailable".to_owned(),
            ]
            .into_iter()
            .enumerate()
            {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut buf = [0; 4096];
                let n = stream.read(&mut buf).await.unwrap();
                let request = std::str::from_utf8(&buf[..n]).unwrap();
                if i == 1 {
                    assert!(request.starts_with("GET /wengine-vpn/cookie?"));
                }
                if i == 2 {
                    assert!(request.contains("=rotated"));
                }
                stream
                    .write_all(
                        format!(
                            "HTTP/1.1 {response}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
                        )
                        .as_bytes(),
                    )
                    .await
                    .unwrap();
            }
        });
        assert!(session.refresh().await.unwrap());
        assert_eq!(session.cookie().unwrap(), format!("{TICKET}=rotated"));
        assert!(!session.refresh().await.unwrap());
        assert!(session.refresh().await.is_err());
        mock.await.unwrap();
    }
}
