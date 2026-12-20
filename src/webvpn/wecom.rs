use super::scan::{self, Event, Step};
use super::*;
use serde::Deserialize;
use tokio::time::sleep;

pub(super) const APP: &str = "wx643bcb9083bcb6cf";
const AGENT: &str = "1000055";
const ROOT_URL: &str = "https://open.work.weixin.qq.com";
const POLL: &str = "/wwopen/sso/lp/qrConnect";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Settings {
    appid: String,
    key: String,
    state: String,
    #[serde(rename = "redirect_uri")]
    redirect: String,
    qr_url: String,
    long_poll_method: String,
    long_poll_post_url: String,
}

fn parse_page(page: &str, callback: &str, state: &str) -> Result<(Settings, Url)> {
    let (_, rest) = page
        .split_once("window.settings")
        .context("企业微信未返回扫码配置")?;
    let json = rest
        .trim_start()
        .strip_prefix('=')
        .context("企业微信配置格式错误")?;
    // Read a single JSON value. Never execute the enclosing script.
    let settings = Settings::deserialize(&mut serde_json::Deserializer::from_str(json))
        .map_err(|_| anyhow::anyhow!("企业微信扫码配置不完整"))?;
    ensure!(
        settings.appid == APP && settings.state == state && settings.redirect == callback,
        "企业微信返回的登录信息不匹配"
    );
    ensure!(
        settings.long_poll_method.eq_ignore_ascii_case("post")
            && settings.long_poll_post_url == POLL,
        "企业微信查询方式已变更"
    );
    let image = Url::parse(ROOT_URL)?.join(&settings.qr_url)?;
    ensure!(
        image.origin() == Url::parse(ROOT_URL)?.origin()
            && image.username().is_empty()
            && image.password().is_none()
            && image.path() == "/wwopen/sso/qrImg"
            && !settings.key.is_empty()
            && image
                .query_pairs()
                .any(|(k, v)| k == "key" && v == settings.key),
        "企业微信二维码地址不匹配"
    );
    Ok((settings, image))
}

#[derive(Deserialize)]
struct Reply {
    status: String,
    auth_code: Option<String>,
}
fn step(data: &[u8]) -> Result<Step> {
    let reply: Reply =
        serde_json::from_slice(data).map_err(|_| anyhow::anyhow!("企业微信状态响应无效"))?;
    Ok(match reply.status.as_str() {
        "QRCODE_SCAN_NEVER" => Step::Wait,
        "QRCODE_SCAN_ING" => Step::Scanned,
        "QRCODE_SCAN_SUCC" => Step::Confirmed(
            reply
                .auth_code
                .filter(|code| !code.trim().is_empty())
                .context("企业微信未返回授权码")?,
        ),
        "QRCODE_SCAN_FAIL" => bail!("企业微信登录已取消"),
        "QRCODE_SCAN_ERR" => Step::Expired,
        _ => bail!("未知企业微信扫码状态"),
    })
}
pub(super) async fn wait(
    client: &Client,
    callback: &str,
    state: &str,
    notify: &mut impl FnMut(Event<'_>) -> Result<()>,
) -> Result<Option<String>> {
    let url = Url::parse_with_params(
        "https://open.work.weixin.qq.com/wwopen/sso/qrConnect",
        [
            ("appid", APP),
            ("agentid", AGENT),
            ("redirect_uri", callback),
            ("state", state),
        ],
    )?;
    let page = scan::fetch(client, url.clone()).await?;
    let (config, image) = parse_page(std::str::from_utf8(&page)?, callback, state)?;
    scan::show(client, image, notify).await?;
    let poll = Url::parse(ROOT_URL)?.join(POLL)?;
    let mut failures = 0;
    scan::poll(notify, async |scanned| {
        sleep(Duration::from_secs(2)).await;
        let mut form = vec![
            ("key", config.key.as_str()),
            ("redirect_uri", callback),
            ("appid", APP),
        ];
        if scanned {
            form.push(("lastStatus", "QRCODE_SCAN_ING"));
        }
        let reply = client
            .post(poll.clone())
            .header("Origin", ROOT_URL)
            .header("Referer", url.as_str())
            .header("X-Requested-With", "XMLHttpRequest")
            .form(&form)
            .timeout(Duration::from_secs(65))
            .send()
            .await;
        let response = match reply {
            Err(err) if failures < 2 && (err.is_timeout() || err.is_connect()) => {
                failures += 1;
                return Ok(Step::Wait);
            }
            other => other.map_err(http_error)?,
        };
        ensure!(
            response
                .headers()
                .get("content-type")
                .and_then(|h| h.to_str().ok())
                .is_some_and(|v| v.starts_with("application/json")),
            "企业微信未返回扫码状态，请刷新重试"
        );
        let data = scan::read(response, 32 * 1024).await?;
        failures = 0;
        step(&data)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scoped_settings_only() {
        let callback = scan::Provider::WeCom.callback().unwrap();
        let config = serde_json::json!({"key":"demo","appid":APP,"state":"sample","redirect_uri":callback.as_str(),
            "qrUrl":"//open.work.weixin.qq.com/wwopen/sso/qrImg?key=demo",
            "longPollMethod":"post","longPollPostUrl":POLL});
        let page = format!("<script>window.settings = {config}; window.other = 42;</script>");
        assert!(parse_page(&page, callback.as_str(), "sample").is_ok());
        assert!(parse_page(&page, callback.as_str(), "different").is_err());
        for altered in [
            page.replace("weixin.qq.com", "example.com"),
            page.replace("QyWeiXinClient", "WeiXinClient"),
            page.replace("key=demo", "key=other"),
            page.replace(POLL, "/other"),
        ] {
            assert!(parse_page(&altered, callback.as_str(), "sample").is_err());
        }
    }
    #[test]
    fn only_authorized_reply_completes() {
        assert!(matches!(
            step(br#"{"status":"QRCODE_SCAN_NEVER","auth_code":""}"#),
            Ok(Step::Wait)
        ));
        assert!(matches!(
            step(br#"{"status":"QRCODE_SCAN_ING","auth_code":"unused"}"#),
            Ok(Step::Scanned)
        ));
        assert!(
            matches!(step(br#"{"status":"QRCODE_SCAN_SUCC","auth_code":"test"}"#),Ok(Step::Confirmed(v)) if v=="test")
        );
        assert!(matches!(
            step(br#"{"status":"QRCODE_SCAN_ERR"}"#),
            Ok(Step::Expired)
        ));
        for json in [
            r#"{"status":"QRCODE_SCAN_FAIL"}"#,
            r#"{"status":"QRCODE_SCAN_SUCC","auth_code":""}"#,
            r#"{"status":"QRCODE_SCAN_SUCC"}"#,
            r#"{"status":"unexpected"}"#,
            "html",
        ] {
            assert!(step(json.as_bytes()).is_err());
        }
    }
}
