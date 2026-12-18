use anyhow::{Context, Result, bail};
use szut_link::{logging, server};
#[tokio::main]
async fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let mut file = None;
    let mut check = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-c" | "--config" => file = Some(args.next().context("expected file")?),
            "check" => check = true,
            "--version" => {
                println!("{}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            "-h" | "--help" => {
                println!("szut-link-server [-c server.toml] [check]");
                return Ok(());
            }
            _ => bail!("unknown argument {arg}"),
        }
    }
    let default = std::path::Path::new("/etc/szut-link/server.toml");
    let text = match file {
        Some(f) => std::fs::read_to_string(f)?,
        None if default.try_exists()? => std::fs::read_to_string(default)?,
        None => String::new(),
    };
    let config = szut_config::Server::parse(&text)?;
    anyhow::ensure!(config.udp_idle_secs > 0, "invalid UDP timeout");
    if check {
        println!("listen {}", config.listen);
        return Ok(());
    }
    logging::init("szut-link-server");
    server::run(config).await
}
