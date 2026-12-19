fn main() {
    if std::env::var_os("CARGO_FEATURE_GUI").is_some()
        && std::env::var("TARGET").is_ok_and(|target| target.ends_with("windows-msvc"))
    {
        println!("cargo:rustc-link-arg-bin=szut-link-gui=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg-bin=szut-link-gui=/MANIFESTDEPENDENCY:type='win32' name='Microsoft.Windows.Common-Controls' version='6.0.0.0' processorArchitecture='*' publicKeyToken='6595b64144ccf1df' language='*'"
        );
    }
}
