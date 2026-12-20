pub use super::scan::Event;
use super::scan::{self, Provider, Step};
use super::*;
use regex::Regex;
use std::sync::LazyLock;
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use tokio::time::sleep;

fn uuid(page: &str) -> Result<String> {
    let re = Regex::new(r#"(?:/connect/qrcode/|\bG\s*=\s*["']|uuid=)([A-Za-z0-9_-]{8,128})"#)?;
    Ok(re.captures(page).context("微信未返回二维码")?[1].to_owned())
}

#[derive(Default)]
struct Poll {
    last: Option<u16>,
}

impl Poll {
    fn update(&mut self, text: &str) -> Result<Step> {
        static STATUS: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"\bwx_errcode\s*=\s*(\d+)\b").unwrap());
        static CODE: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r#"\bwx_code\s*=\s*['"]([a-zA-Z0-9_-]+)['"]"#).unwrap());
        let status = STATUS.captures(text).context("无法识别微信状态")?[1].parse()?;
        self.last = Some(status);
        match status {
            402 => Ok(Step::Expired),
            403 => bail!("微信登录已取消"),
            404 => Ok(Step::Scanned),
            408 | 500 => Ok(Step::Wait),
            405 => {
                let code = CODE
                    .captures(text)
                    .and_then(|m| m.get(1))
                    .context("微信确认后未返回授权码")?;
                Ok(Step::Confirmed(code.as_str().to_owned()))
            }
            _ => bail!("未知微信状态 {status}"),
        }
    }
}

impl Session {
    pub async fn wechat(&self, notify: impl FnMut(Event<'_>) -> Result<()>) -> Result<()> {
        self.scan(Provider::WeChat, notify).await
    }
    pub async fn wechat_until_cancelled(
        &self,
        notify: impl FnMut(Event<'_>) -> Result<()>,
    ) -> Result<()> {
        self.scan_until_cancelled(Provider::WeChat, notify).await
    }
}

pub(super) async fn wait(
    wx: &Client,
    redirect: &str,
    state: &str,
    notify: &mut impl FnMut(Event<'_>) -> Result<()>,
) -> Result<Option<String>> {
    let url = Url::parse_with_params(
        "https://open.weixin.qq.com/connect/qrconnect",
        [
            ("appid", "wx16c67d169e7a9290"),
            ("redirect_uri", redirect),
            ("response_type", "code"),
            ("scope", "snsapi_login"),
            ("state", state),
        ],
    )?;

    let page = scan::fetch(wx, url).await?;
    let id = uuid(std::str::from_utf8(&page)?)?;
    scan::show(
        wx,
        Url::parse(&format!("https://open.weixin.qq.com/connect/qrcode/{id}"))?,
        notify,
    )
    .await?;
    let mut poll = Poll::default();
    let start = Instant::now();
    scan::poll(notify, async |scanned| {
        if start.elapsed() >= Duration::from_secs(175) {
            return Ok(Step::Expired);
        }
        let mut url = Url::parse("https://lp.open.weixin.qq.com/connect/l/qrconnect")?;
        url.query_pairs_mut().append_pair("uuid", &id).append_pair(
            "_",
            &SystemTime::now()
                .duration_since(UNIX_EPOCH)?
                .as_millis()
                .to_string(),
        );
        if let Some(status) = poll.last {
            url.query_pairs_mut()
                .append_pair("last", &format!("{status}"));
        }

        let text = scan::fetch(wx, url).await?;
        let step = poll.update(std::str::from_utf8(&text)?)?;
        if matches!(step, Step::Wait) || (scanned && matches!(step, Step::Scanned)) {
            sleep(Duration::from_millis(1500)).await;
        }
        Ok(step)
    })
    .await
}
#[test]
fn parse_wechat() {
    assert_eq!(
        uuid(r#"<img src="/connect/qrcode/example_123"/>"#).unwrap(),
        "example_123"
    );
    assert!(uuid("no code").is_err());
}

#[test]
fn scan_is_not_confirmation() -> Result<()> {
    let mut poll = Poll::default();
    assert!(matches!(poll.update("wx_errcode=408;")?, Step::Wait));
    assert!(matches!(
        poll.update("window.wx_errcode=404;wx_code='unused';")?,
        Step::Scanned
    ));
    assert_eq!(poll.last, Some(404));
    for status in [408, 500] {
        let reply = format!("wx_errcode = {status};");
        assert!(matches!(poll.update(&reply)?, Step::Wait));
        assert_eq!(poll.last, Some(status));
    }
    assert!(matches!(
        poll.update("wx_errcode = 405;wx_code='abc';")?,
        Step::Confirmed(code) if code == "abc"
    ));
    Ok(())
}

#[test]
fn expired_qr_restarts_and_cancelled_or_invalid_poll_stops() -> Result<()> {
    let mut poll = Poll::default();
    assert!(matches!(poll.update("wx_errcode=404")?, Step::Scanned));
    assert!(matches!(poll.update("wx_errcode=402")?, Step::Expired));
    let mut next = Poll::default();
    assert!(matches!(next.update("wx_errcode=404")?, Step::Scanned));
    for text in [
        "wx_errcode=403",
        "wx_errcode=405;wx_code=''",
        "wx_errcode=405",
        "wx_errcode=499",
        "no status",
    ] {
        assert!(next.update(text).is_err());
    }
    Ok(())
}
