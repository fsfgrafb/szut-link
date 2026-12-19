//! Exercise the complete CAS request sequence using a loopback HTTP fixture.
//! No real account, verification service, cookie or user configuration is used.
use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[test]
fn email_code_status_distinguishes_unbound_from_transient_failure() -> Result<()> {
    assert!(!code_already_sent("success", true)?);
    assert!(code_already_sent(" \"valid\"\n", true)?);
    assert_eq!(
        code_already_sent("unbind", true).unwrap_err().to_string(),
        "email not bound to a CAS account"
    );
    for (response, email) in [("unbind", false), ("unexpected response", true)] {
        assert_eq!(
            code_already_sent(response, email).unwrap_err().to_string(),
            "verification request rejected"
        );
    }
    Ok(())
}

#[test]
fn password_routes_are_scoped_to_the_gateway() -> Result<()> {
    let root = Url::parse(ROOT)?;
    let index = root.join("test/im/securitycenter/modifyPwd/index.zf")?;
    assert_eq!(
        activation_form(&root, &index, "")?,
        Some((index.join("update.zf")?, ""))
    );
    assert!(activation_form(&root, &root, "<form id='login'></form>")?.is_none());
    for href in [
        "https://unexpected.invalid/im/securitycenter/modifyPwd/update.zf",
        "http://webvpn.szut.edu.cn/im/securitycenter/modifyPwd/update.zf",
        "https://webvpn.szut.edu.cn:8443/im/securitycenter/modifyPwd/update.zf",
        "/unrelated/update.zf",
    ] {
        let html = format!(r#"<form action="{href}" id="upPwd">"#);
        assert!(activation_form(&root, &index, &html).is_err());
    }
    Ok(())
}

async fn login_fixture(source: CodeSource, account: &str, activation: Option<bool>) -> Result<()> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let mut session = Session::new(None)?;
    session.root = Url::parse(&format!("http://{}/", listener.local_addr()?))?;
    let mut expected = vec!["login", "/set-fingerprint", "login"];
    if source == CodeSource::Request {
        expected.push(if account.contains('@') {
            "v2/services/sendEmailYzm"
        } else {
            "v2/services/sedsms"
        });
    }
    expected.extend(["v2/getPubKey", "POST login"]);
    if activation.is_some() {
        expected.extend(["getPublicKey.zf", "checkMmcl.zf"]);
        if activation == Some(true) {
            expected.extend(["update.zf", "/login"]);
        }
    }
    if activation != Some(false) {
        expected.push(PROBE);
    }
    let backend = async {
        let modulus = "f".repeat(128);
        let expected_password = PublicKey {
            modulus: modulus.clone(),
            exponent: "10001".into(),
        }
        .encode("local-test-password")?;
        for step in expected {
            let (mut stream, _) = listener.accept().await?;
            let mut raw = Vec::new();
            let mut buf = [0; 2048];
            loop {
                let n = stream.read(&mut buf).await?;
                ensure!(n > 0 && raw.len() < 16384, "truncated test request");
                raw.extend_from_slice(&buf[..n]);
                if let Some(end) = raw.windows(4).position(|part| part == b"\r\n\r\n") {
                    let head = std::str::from_utf8(&raw[..end])?.to_ascii_lowercase();
                    let len = head
                        .lines()
                        .find_map(|line| line.strip_prefix("content-length: "))
                        .unwrap_or("0")
                        .parse::<usize>()?;
                    if raw.len() >= end + 4 + len {
                        break;
                    }
                }
            }
            let req = std::str::from_utf8(&raw)?;
            let (headers, body) = req.split_once("\r\n\r\n").unwrap();
            let first = headers.lines().next().unwrap();
            let method = if matches!(step, "POST login" | "update.zf") {
                "POST"
            } else {
                "GET"
            };
            assert!(first.starts_with(method), "wrong method at {step}");
            let path = first.split_whitespace().nth(1).unwrap();
            let actual = path.split('?').next().unwrap();
            let suffix = step.strip_prefix("POST ").unwrap_or(step);
            assert!(actual.ends_with(suffix), "unexpected endpoint at {step}");
            assert!(!req.contains("local-test-password"));
            let mut status = "200 OK";
            let mut extra = "";
            let content = match step {
                "login" => r#"<input value="challenge" name="execution">"#.to_string(),
                "v2/services/sendEmailYzm" | "v2/services/sedsms" => "success".to_owned(),
                "v2/getPubKey" => format!(r#"{{"modulus":"{modulus}","exponent":"10001"}}"#),
                "POST login" => {
                    assert!(body.contains("execution=challenge") && body.contains("password="));
                    if activation.is_some() {
                        r#"<form id="other"><input name="username" value="wrong"><input type="password" name="unrelated"></form><form id="upPwd" action="/im/securitycenter/modifyPwd/update.zf"><input name="username" value="demo"><input name="url" value="test"><input type="password" name="oldPassword"><input type="password" name="newPassword"><input type="password" name="confirmPassword"></form>"#.to_owned()
                    } else {
                        String::new()
                    }
                }
                "getPublicKey.zf" => format!("{modulus};10001"),
                "checkMmcl.zf" => {
                    assert!(path.ends_with(&format!("?subNewPwd={expected_password}")));
                    activation.unwrap().to_string()
                }
                "update.zf" => {
                    assert!(body.contains("username=demo") && !body.contains("unrelated"));
                    for field in [
                        "subOldPwd",
                        "subNewPwd",
                        "oldPassword",
                        "newPassword",
                        "confirmPassword",
                    ] {
                        assert_eq!(
                            body.split('&')
                                .filter(|p| *p == format!("{field}={expected_password}"))
                                .count(),
                            1
                        );
                    }
                    "修改密码成功".to_string()
                }
                PROBE => {
                    status = "302 Found";
                    extra = "Location: /indexcs/simple.jsp?loginErr=0\r\n";
                    String::new()
                }
                _ => String::new(),
            };
            let response = format!(
                "HTTP/1.1 {status}\r\n{extra}Set-Cookie: {TICKET}=test-only; Path=/\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{content}",
                content.len()
            );
            stream.write_all(response.as_bytes()).await?;
        }
        Ok::<(), anyhow::Error>(())
    };
    let login = async {
        let (mut codes, mut passwords) = (0, 0);
        let result = session
            .authenticate(account, source, |label| {
                if label == ACTIVATION_PROMPT {
                    passwords += 1;
                    Ok("local-test-password".to_string())
                } else {
                    codes += 1;
                    Ok("105621".to_string())
                }
            })
            .await;
        if activation == Some(false) {
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains("password policy rejected")
            );
        } else {
            result?;
        }
        assert_eq!((codes, passwords), (1, usize::from(activation.is_some())));
        Ok::<(), anyhow::Error>(())
    };
    tokio::time::timeout(Duration::from_secs(6), async {
        tokio::try_join!(backend, login)
    })
    .await??;
    Ok(())
}

#[tokio::test]
async fn existing_email_code_skips_resending_and_asks_for_one_password() -> Result<()> {
    login_fixture(CodeSource::Existing, "test@example.invalid", Some(true)).await
}

#[tokio::test]
async fn server_policy_rejection_stops_before_update() -> Result<()> {
    login_fixture(CodeSource::Request, "test@example.invalid", Some(false)).await
}

#[tokio::test]
async fn normal_login_never_requests_a_password() -> Result<()> {
    login_fixture(CodeSource::Existing, "10000000000", None).await?;
    login_fixture(CodeSource::Request, "10000000000", None).await?;
    login_fixture(CodeSource::Existing, "test@example.invalid", None).await
}
