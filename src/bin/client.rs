#[path = "../cli/mod.rs"]
mod cli;

fn main() -> anyhow::Result<()> {
    cli::run(std::env::args().skip(1))
}
