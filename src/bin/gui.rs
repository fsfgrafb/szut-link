#![windows_subsystem = "windows"]
#[cfg(all(windows, feature = "portable"))]
#[path = "../cli/mod.rs"]
mod cli;
#[cfg(windows)]
#[path = "../gui/mod.rs"]
mod gui;
#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    // Workers inherit the redirected pipes, but never initialize Slint or request UAC.
    #[cfg(feature = "portable")]
    if std::env::args().nth(1).as_deref() == Some("--worker") {
        return cli::run(std::env::args().skip(2));
    }
    gui::run()
}
#[cfg(not(windows))]
fn main() {
    eprintln!("The desktop client requires Windows");
    std::process::exit(1);
}
