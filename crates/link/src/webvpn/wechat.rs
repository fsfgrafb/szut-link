use super::*;
use regex::Regex;
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use tokio::time::{sleep, timeout};

pub enum Event<'a> {
    Image { side: usize, bits: &'a str },
    Status(&'static str),
}

fn uuid(page: &str) -> Result<String> {
    let re = Regex::new(r#"(?:/connect/qrcode/|\bG\s*=\s*["']|uuid=)([A-Za-z0-9_-]{8,128})"#)?;
    Ok(re.captures(page).context("微信未返回二维码")?[1].to_owned())
}
fn poll_status(text: &str) -> Result<(u16, Option<String>)> {
    let status = Regex::new(r"wx_errcode\s*=\s*(\d+)")?
        .captures(text)
        .context("无法识别微信状态")?[1]
        .parse()?;
    let code = Regex::new(r#"wx_code\s*=\s*['"]([a-zA-Z0-9_-]+)['"]"#)?
        .captures(text)
        .map(|m| m[1].to_owned());
    Ok((status, code))
}

// Sample the actual image, including its version and orientation. Keep the quiet zone
// in both renderers. Never log the image, decoded URL or authorization code.
fn matrix(bytes: &[u8]) -> Result<(usize, String)> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(1536);
    limits.max_image_height = Some(1536);
    reader.limits(limits);
    let img = reader.decode()?.to_luma8();
    let mut detector = quircs::Quirc::default();
    let code = detector
        .identify(img.width() as _, img.height() as _, &img)
        .flatten()
        .find(|c| c.decode().is_ok())
        .context("微信二维码图像无法识别")?;
    let n = code.size as usize;
    ensure!((21..=177).contains(&n), "invalid QR dimensions");
    let side = n + 8;
    let mut bits = String::with_capacity(side * side);
    for y in 0..side {
        for x in 0..side {
            let black = if (4..n + 4).contains(&x) && (4..n + 4).contains(&y) {
                let i = (y - 4) * n + x - 4;
                code.cell_bitmap[i / 8] & (1 << (i % 8)) != 0
            } else {
                false
            };
            bits.push(if black { '1' } else { '0' });
        }
    }
    Ok((side, bits))
}

async fn fetch(client: &Client, url: Url) -> Result<reqwest::Response> {
    client
        .get(url)
        .send()
        .await
        .map_err(http_error)?
        .error_for_status()
        .map_err(http_error)
}
impl Session {
    pub async fn wechat(&self, notify: impl FnMut(Event<'_>) -> Result<()>) -> Result<()> {
        timeout(Duration::from_secs(360), self.scan_wechat(notify))
            .await
            .context("微信登录超时")?
    }
    async fn scan_wechat(&self, mut notify: impl FnMut(Event<'_>) -> Result<()>) -> Result<()> {
        self.prepare().await?;
        let redirect = "https://cas.szut.edu.cn/cas/login?service=https%3A%2F%2Fwebvpn.szut.edu.cn%2Flogin%3Fcas_login%3Dtrue&client_name=WeiXinClient";
        // The public WeChat endpoints do not need any CAS or WebVPN cookies.
        let wx = Client::builder()
            .redirect(Policy::none())
            .user_agent("Mozilla/5.0")
            .no_proxy()
            .timeout(Duration::from_secs(40))
            .build()?;
        for _ in 0..3 {
            let mut nonce = [0u8; 16];
            getrandom::fill(&mut nonce).map_err(|_| anyhow::anyhow!("无法创建登录状态"))?;
            let state = format!("{:032x}", u128::from_le_bytes(nonce));
            let url = Url::parse_with_params(
                "https://open.weixin.qq.com/connect/qrconnect",
                [
                    ("appid", "wx16c67d169e7a9290"),
                    ("redirect_uri", redirect),
                    ("response_type", "code"),
                    ("scope", "snsapi_login"),
                    ("state", &state),
                ],
            )?;
            let page = fetch(&wx, url).await?.text().await.map_err(http_error)?;
            let id = uuid(&page)?;
            let mut response = fetch(
                &wx,
                Url::parse(&format!("https://open.weixin.qq.com/connect/qrcode/{id}"))?,
            )
            .await?;
            let mut data = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(http_error)? {
                ensure!(data.len() + chunk.len() <= 2 * 1024 * 1024, "二维码过大");
                data.extend_from_slice(&chunk);
            }
            let (side, bits) = matrix(&data)?;
            notify(Event::Image { side, bits: &bits })?;
            let mut last = None;
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(175) {
                let mut url = Url::parse("https://lp.open.weixin.qq.com/connect/l/qrconnect")?;
                url.query_pairs_mut().append_pair("uuid", &id).append_pair(
                    "_",
                    &SystemTime::now()
                        .duration_since(UNIX_EPOCH)?
                        .as_millis()
                        .to_string(),
                );
                if let Some(status) = last {
                    url.query_pairs_mut()
                        .append_pair("last", &format!("{status}"));
                }
                let text = fetch(&wx, url).await?.text().await.map_err(http_error)?;
                let (status, code) = poll_status(&text)?;
                match status {
                    405 => {
                        let code = code.context("微信确认后未返回授权码")?;
                        notify(Event::Status("正在验证 WebVPN 会话"))?;
                        let mut callback = Url::parse(redirect)?;
                        callback
                            .query_pairs_mut()
                            .append_pair("code", &code)
                            .append_pair("state", &state);
                        fetch(&self.client, callback).await?;
                        ensure!(
                            self.valid().await?,
                            "扫码后未能确认 WebVPN 登录，请检查账号绑定"
                        );
                        self.cookie()?;
                        return Ok(());
                    }
                    404 if last != Some(404) => notify(Event::Status("已扫码，请在手机上确认"))?,
                    402 => break,
                    403 => bail!("微信登录已取消"),
                    404 | 408 | 500 => {}
                    _ => bail!("未知微信状态 {status}"),
                }
                last = Some(status);
                sleep(Duration::from_millis(1500)).await;
            }
            notify(Event::Status("二维码已过期"))?;
        }
        bail!("请重新发起扫码")
    }
}

#[test]
fn parse_wechat() {
    assert_eq!(
        uuid(r#"<img src="/connect/qrcode/example_123"/>"#).unwrap(),
        "example_123"
    );
    assert_eq!(poll_status("window.wx_errcode=404;").unwrap(), (404, None));
    assert_eq!(
        poll_status("wx_errcode = 405;wx_code='abc';").unwrap(),
        (405, Some("abc".into()))
    );
    assert!(uuid("no code").is_err());
}
