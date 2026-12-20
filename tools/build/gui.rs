fn main() {
    #[cfg(feature = "gui")]
    icons();
    if std::env::var_os("CARGO_FEATURE_GUI").is_some()
        && std::env::var("TARGET").is_ok_and(|target| target.ends_with("windows-msvc"))
    {
        println!("cargo:rustc-link-arg-bin=szut-link-gui=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg-bin=szut-link-gui=/MANIFESTDEPENDENCY:type='win32' name='Microsoft.Windows.Common-Controls' version='6.0.0.0' processorArchitecture='*' publicKeyToken='6595b64144ccf1df' language='*'"
        );
    }
}

#[cfg(feature = "gui")]
fn icons() {
    use resvg::{
        tiny_skia::{Pixmap, Transform},
        usvg,
    };
    use std::{fs, path::PathBuf, process::Command};
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    println!("cargo:rerun-if-changed=src/gui/logo.svg");
    println!("cargo:rerun-if-changed=src/gui/app.slint");
    println!("cargo:rerun-if-changed=src/gui/icons");
    for name in [
        "home", "power", "node", "logs", "settings", "exit", "check", "chevron",
    ] {
        let path = format!("src/gui/icons/{name}.svg");
        let tree =
            usvg::Tree::from_data(&fs::read(path).unwrap(), &usvg::Options::default()).unwrap();
        let mut pm = Pixmap::new(68, 68).unwrap();
        let scale = 68. / tree.size().width();
        resvg::render(&tree, Transform::from_scale(scale, scale), &mut pm.as_mut());
        fs::write(
            out.join(format!("{name}.alpha")),
            pm.pixels().iter().map(|p| p.alpha()).collect::<Vec<_>>(),
        )
        .unwrap();
    }
    let tree = usvg::Tree::from_data(
        include_bytes!("../../src/gui/logo.svg"),
        &usvg::Options::default(),
    )
    .unwrap();
    let sizes = [16u32, 20, 24, 32, 48, 64, 128, 256];
    let mut ico = vec![0, 0, 1, 0, sizes.len() as u8, 0];
    let mut images = Vec::new();
    for n in sizes {
        let mut pm = Pixmap::new(n, n).unwrap();
        let scale = n as f32 / tree.size().width();
        resvg::render(&tree, Transform::from_scale(scale, scale), &mut pm.as_mut());
        if n == 32 {
            fs::write(
                out.join("tray.alpha"),
                pm.pixels().iter().map(|p| p.alpha()).collect::<Vec<_>>(),
            )
            .unwrap();
        }
        let png = pm.encode_png().unwrap();
        if n == 256 {
            fs::write(out.join("logo.png"), &png).unwrap();
        }
        ico.extend([n as u8, n as u8, 0, 0, 1, 0, 32, 0]);
        ico.extend((png.len() as u32).to_le_bytes());
        ico.extend(((6 + 16 * sizes.len() + images.len()) as u32).to_le_bytes());
        images.extend(png);
    }
    ico.extend(images);
    fs::write(out.join("logo.ico"), ico).unwrap();
    if !std::env::var("TARGET").unwrap().ends_with("windows-msvc") {
        return;
    }
    fs::write(out.join("icon.rc"), "1 ICON \"logo.ico\"\n").unwrap();
    let kits = PathBuf::from(std::env::var_os("ProgramFiles(x86)").unwrap_or_default())
        .join("Windows Kits/10/bin");
    let rc = fs::read_dir(kits)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|dir| dir.path().join("x64/rc.exe"))
        .filter(|p| p.exists())
        .max()
        .unwrap_or_else(|| "rc.exe".into());
    assert!(
        Command::new(rc)
            .current_dir(&out)
            .args(["/nologo", "icon.rc"])
            .status()
            .unwrap()
            .success()
    );
    println!(
        "cargo:rustc-link-arg-bin=szut-link-gui={}",
        out.join("icon.res").display()
    );
}
