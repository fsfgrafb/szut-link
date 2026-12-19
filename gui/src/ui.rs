use std::cell::Cell;

pub const EXIT: usize = 99;

pub const STATUS: usize = 1;
pub const PICK: usize = 2;
pub const RELOAD: usize = 3;
pub const NAME: usize = 4;
pub const ADDRESS: usize = 5;
pub const VIA: usize = 6;
pub const NEW: usize = 7;
pub const SAVE: usize = 8;
pub const DELETE: usize = 9;
pub const PROBE: usize = 10;
pub const CONNECT: usize = 11;
pub const METRICS: usize = 12;
pub const LOGIN: usize = 13;
pub const QR: usize = 14;
pub const PROMPT: usize = 15;
pub const INPUT: usize = 16;
pub const SUBMIT: usize = 17;
pub const NOTICE: usize = 18;
pub enum Kind {
    Label,
    Button,
    Field,
    Combo,
}
use Kind::*;
pub const WIDTH: i32 = 500;
pub const HEIGHT: i32 = 464;
// Logical coordinates in the common 96-DPI layout. Both backends use system widgets.
pub const ITEMS: &[(Kind, &str, i32, i32, i32, i32)] = &[
    (Label, "szut-link", 20, 14, 170, 30),
    (Label, "未连接", 208, 14, 272, 30),
    (Combo, "", 20, 52, 360, 32),
    (Button, "刷新", 388, 52, 92, 32),
    (Field, "", 20, 97, 144, 32),
    (Field, "", 172, 97, 202, 32),
    (Button, "直连", 382, 97, 98, 32),
    (Button, "新增", 20, 139, 105, 32),
    (Button, "保存", 134, 139, 105, 32),
    (Button, "删除", 248, 139, 105, 32),
    (Button, "测延迟", 362, 139, 118, 32),
    (Button, "连接", 20, 186, 460, 40),
    (Label, "↑ —       ↓ —       RTT —", 20, 232, 460, 32),
    (Button, "邮箱 / 短信登录", 20, 278, 224, 34),
    (Button, "微信扫码", 254, 278, 226, 34),
    (Label, "WebVPN", 20, 317, 460, 28),
    (Field, "", 20, 350, 338, 32),
    (Button, "提交", 366, 350, 114, 32),
    (Label, "", 20, 392, 460, 62),
];
thread_local! {pub static EVENT:Cell<Option<usize>>=const{Cell::new(None)};}
#[cfg(windows)]
#[path = "win.rs"]
mod platform;
#[cfg(target_os = "linux")]
#[path = "gtk.rs"]
mod platform;
pub use platform::Ui;

// Render an integral number of physical pixels per module to prevent interpolation.
fn raster(side: usize, bits: &[u8], limit: usize) -> (usize, Vec<u32>) {
    let scale = (limit / side).max(1);
    let width = side * scale;
    let pixels = (0..width * width)
        .map(|i| {
            let cell = (i / width / scale) * side + i % width / scale;
            if bits[cell] == b'1' {
                0xff000000
            } else {
                0xffffffff
            }
        })
        .collect();
    (width, pixels)
}
