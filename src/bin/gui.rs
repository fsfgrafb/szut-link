#![windows_subsystem = "windows"]
#[cfg(windows)]
#[path = "../gui/mod.rs"]
mod gui;
#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    gui::run()
}
#[cfg(not(windows))]
fn main() {
    eprintln!("The desktop client requires Windows");
    std::process::exit(1);
}
