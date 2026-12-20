use super::*;
use std::time::Instant;
use tokio::time::{sleep, timeout};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    WeChat,
    WeCom,
}

impl Provider {
    pub fn label(self) -> &'static str {
        match self {
            Self::WeChat => "微信",
            Self::WeCom => "企业微信",
        }
    }
    pub(super) fn callback(self) -> Result<Url> {
        let mut url = Url::parse("https://cas.szut.edu.cn/cas/login")?;
        url.query_pairs_mut()
            .append_pair("service", WEBVPN_SERVICE)
            .append_pair(
                "client_name",
                match self {
                    Self::WeChat => "WeiXinClient",
                    Self::WeCom => "QyWeiXinClient",
                },
            );
        Ok(url)
    }
}

pub enum Event<'a> {
    Image { side: usize, bits: &'a str },
    Scanned,
    Verifying,
    Expired,
}

pub(super) enum Step {
    Wait,
    Scanned,
    Confirmed(String),
    Expired,
}

/// A single challenge owns the polling loop. Dropping it also cancels any
/// in-flight request. Late idle replies cannot turn a scan back into a new QR.
pub(super) async fn poll(
    notify: &mut impl FnMut(Event<'_>) -> Result<()>,
    mut next: impl AsyncFnMut(bool) -> Result<Step>,
) -> Result<Option<String>> {
    let mut scanned = false;
    loop {
        match next(scanned).await? {
            Step::Scanned if !scanned => {
                scanned = true;
                notify(Event::Scanned)?;
            }
            Step::Wait | Step::Scanned => {}
            Step::Expired => return Ok(None),
            Step::Confirmed(code) => {
                ensure!(!code.trim().is_empty(), "扫码确认缺少授权结果");
                return Ok(Some(code));
            }
        }
    }
}

fn new_state() -> Result<String> {
    let mut nonce = [0u8; 16];
    getrandom::fill(&mut nonce).map_err(|_| anyhow::anyhow!("无法创建登录状态"))?;
    Ok(format!("{:032x}", u128::from_le_bytes(nonce)))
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
        .context("二维码图像无法识别")?;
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

pub(super) async fn read(mut response: reqwest::Response, limit: usize) -> Result<Vec<u8>> {
    ensure!(
        response.status().is_success(),
        "扫码请求返回 {}",
        response.status()
    );
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(http_error)? {
        ensure!(data.len() + chunk.len() <= limit, "扫码响应过大");
        data.extend_from_slice(&chunk);
    }
    Ok(data)
}
pub(super) async fn fetch(client: &Client, url: Url) -> Result<Vec<u8>> {
    read(
        client.get(url).send().await.map_err(http_error)?,
        512 * 1024,
    )
    .await
}

pub(super) async fn show(
    client: &Client,
    url: Url,
    notify: &mut impl FnMut(Event<'_>) -> Result<()>,
) -> Result<()> {
    let bytes = read(
        client.get(url).send().await.map_err(http_error)?,
        2 * 1024 * 1024,
    )
    .await?;
    let (side, bits) = matrix(&bytes)?;
    notify(Event::Image { side, bits: &bits })
}

impl Session {
    pub async fn scan(
        &self,
        provider: Provider,
        notify: impl FnMut(Event<'_>) -> Result<()>,
    ) -> Result<()> {
        timeout(
            Duration::from_secs(360),
            self.scan_loop(provider, notify, false),
        )
        .await
        .context("扫码登录超时")?
    }
    /// The desktop cancels the future when the login view is dismissed.
    pub async fn scan_until_cancelled(
        &self,
        provider: Provider,
        notify: impl FnMut(Event<'_>) -> Result<()>,
    ) -> Result<()> {
        self.scan_loop(provider, notify, true).await
    }
    async fn scan_loop(
        &self,
        provider: Provider,
        mut notify: impl FnMut(Event<'_>) -> Result<()>,
        repeat: bool,
    ) -> Result<()> {
        // Never share school cookies with an identity provider.
        let client = Client::builder()
            .redirect(Policy::none())
            .user_agent("Mozilla/5.0")
            .no_proxy()
            .timeout(Duration::from_secs(40))
            .build()?;
        for attempt in 0.. {
            if attempt % 3 == 0 {
                self.prepare().await?;
            }
            let state = new_state()?;
            let mut callback = provider.callback()?;
            let start = Instant::now();
            let result = match provider {
                Provider::WeChat => {
                    wechat::wait(&client, callback.as_str(), &state, &mut notify).await?
                }
                Provider::WeCom => {
                    wecom::wait(&client, callback.as_str(), &state, &mut notify).await?
                }
            };
            if let Some(code) = result {
                notify(Event::Verifying)?;
                callback
                    .query_pairs_mut()
                    .append_pair("code", &code)
                    .append_pair("state", &state);
                if provider == Provider::WeCom {
                    callback.query_pairs_mut().append_pair("appid", wecom::APP);
                }
                return self.finish_scan(callback).await;
            }
            notify(Event::Expired)?;
            if !repeat && attempt == 2 {
                bail!("请重新发起扫码");
            }
            sleep(Duration::from_secs(3).saturating_sub(start.elapsed())).await;
        }
        unreachable!()
    }

    // The last navigation can return 204 even when the original page stays
    // visible. Only the independent probe and a usable ticket establish success.
    async fn finish_scan(&self, callback: Url) -> Result<()> {
        self.client
            .get(callback)
            .send()
            .await
            .map_err(http_error)?
            .error_for_status()
            .map_err(http_error)?;
        ensure!(
            self.valid().await?,
            "扫码后未能确认 WebVPN 登录，请检查账号绑定"
        );
        self.cookie()?;
        Ok(())
    }
}

#[test]
fn callback_keeps_service_separate_from_provider() {
    for (provider, name) in [
        (Provider::WeChat, "WeiXinClient"),
        (Provider::WeCom, "QyWeiXinClient"),
    ] {
        let url = provider.callback().unwrap();
        assert_eq!(
            url.as_str(),
            format!(
                "https://cas.szut.edu.cn/cas/login?service=https%3A%2F%2Fwebvpn.szut.edu.cn%2Flogin%3Fcas_login%3Dtrue&client_name={name}"
            )
        );
    }
}

#[cfg(test)]
#[path = "scan_tests.rs"]
mod tests;
