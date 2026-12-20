use super::*;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

#[test]
fn offline_qr_preserves_the_payload_and_quiet_zone() -> Result<()> {
    // Same inert fixture as the desktop smoke test. Keep real login images out
    // of fixtures, crash reports and visual snapshot exports.
    let bits = include_str!("../../tools/test/qr.txt")
        .lines()
        .collect::<String>();
    let gray = image::GrayImage::from_fn(232, 232, |x, y| {
        let black = bits.as_bytes()[((y / 8) * 29 + x / 8) as usize] == b'1';
        image::Luma([if black { 0 } else { 255 }])
    });
    let mut reader = quircs::Quirc::default();
    let code = reader
        .identify(232, 232, gray.as_raw())
        .next()
        .context("missing fixture QR")??;
    assert_eq!(code.decode()?.payload, b"SZUT Link test");
    let mut png = std::io::Cursor::new(Vec::new());
    gray.write_to(&mut png, image::ImageFormat::Png)?;
    assert_eq!(matrix(png.get_ref())?, (29, bits));
    Ok(())
}

#[tokio::test]
async fn scanned_is_reported_once_per_image_even_after_an_idle_reply() -> Result<()> {
    let mut notices = 0;
    let mut notify = |event: Event<'_>| {
        assert!(matches!(event, Event::Scanned));
        notices += 1;
        Ok(())
    };
    for last in [Step::Expired, Step::Confirmed("fixture".into())] {
        let expired = matches!(last, Step::Expired);
        let mut steps = [
            (false, Step::Wait),
            (false, Step::Scanned),
            (true, Step::Wait),
            (true, Step::Scanned),
            (true, last),
        ]
        .into_iter();
        let result = poll(&mut notify, async |scanned| {
            let (expected, step) = steps.next().expect("polled after completion");
            assert_eq!(scanned, expected);
            Ok(step)
        })
        .await?;
        assert_eq!(result.as_deref(), (!expired).then_some("fixture"));
        assert_eq!(steps.len(), 0);
    }
    assert_eq!(notices, 2);
    Ok(())
}

#[tokio::test]
async fn cancellation_and_invalid_confirmation_end_the_poll() {
    let mut calls = 0;
    let cancelled = poll(&mut |_| bail!("cancelled"), async |_| {
        calls += 1;
        assert_eq!(calls, 1);
        Ok(Step::Scanned)
    })
    .await;
    assert!(cancelled.is_err());
    assert!(
        poll(&mut |_| Ok(()), async |_| Ok(
            Step::Confirmed(String::new())
        ))
        .await
        .is_err()
    );
}

#[tokio::test]
async fn no_content_still_requires_a_verified_session() -> Result<()> {
    let accepted = "302 Found\r\nLocation: /indexcs/simple.jsp?loginErr=0";
    for (probe, give_ticket, expected) in [
        (accepted, true, true),
        (accepted, false, false),
        (
            "302 Found\r\nLocation: https://example.invalid/indexcs/simple.jsp?loginErr=0",
            true,
            false,
        ),
        (
            "302 Found\r\nLocation: /indexcs/simple.jsp?loginErr=1&loginErr=0",
            true,
            false,
        ),
        ("302 Found\r\nLocation: /login", true, false),
        ("200 OK", true, false),
        ("204 No Content", true, false),
        ("503 Service Unavailable", true, false),
    ] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let mut session = Session::new(None)?;
        session.root = Url::parse(&format!("http://{}/", listener.local_addr()?))?;
        let callback = session.root.join("mock-completion")?;
        let server = async {
            for (path, status) in [("/mock-completion", "204 No Content"), (PROBE, probe)] {
                let (mut stream, _) = listener.accept().await?;
                let mut request = tokio::io::BufReader::new(&mut stream);
                let mut line = String::new();
                request.read_line(&mut line).await?;
                ensure!(
                    line.starts_with(&format!("GET {path} ")),
                    "unexpected probe"
                );
                let mut cookie_sent = false;
                loop {
                    line.clear();
                    ensure!(request.read_line(&mut line).await? > 0, "truncated request");
                    if line == "\r\n" {
                        break;
                    }
                    cookie_sent |= line.contains("=mock-ticket");
                }
                assert_eq!(cookie_sent, path == PROBE && give_ticket);
                let mut reply = format!("HTTP/1.1 {status}\r\nConnection: close\r\n");
                if path != PROBE && give_ticket {
                    write!(reply, "Set-Cookie: {TICKET}=mock-ticket; Path=/\r\n")?;
                }
                reply.push_str("\r\n");
                stream.write_all(reply.as_bytes()).await?;
            }
            Ok::<_, anyhow::Error>(())
        };
        let client = async {
            let outcome = session.finish_scan(callback).await;
            assert_eq!(outcome.is_ok(), expected, "probe: {probe}");
            Ok::<_, anyhow::Error>(())
        };
        timeout(Duration::from_secs(5), async {
            tokio::try_join!(server, client)
        })
        .await??;
    }
    Ok(())
}
