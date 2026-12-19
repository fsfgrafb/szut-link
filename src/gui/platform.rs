use super::*;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{
    ptr::null_mut,
    sync::atomic::{AtomicU32, Ordering},
};
use windows_sys::Win32::{
    Foundation::*,
    System::{Registry::*, Threading::*},
    UI::{Shell::*, WindowsAndMessaging::*},
};
const TRAY: u32 = WM_APP + 141;
pub static ACTION: AtomicU32 = AtomicU32::new(0);
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
pub fn first() -> bool {
    unsafe {
        let mutex = CreateMutexW(null_mut(), 0, wide("Local\\szut-link-desktop-v1").as_ptr());
        if !mutex.is_null() && GetLastError() == ERROR_ALREADY_EXISTS {
            let hwnd = FindWindowW(null_mut(), wide("szut-link").as_ptr());
            if !hwnd.is_null() {
                PostMessageW(hwnd, TRAY, 0, WM_LBUTTONUP as isize);
            }
            return false;
        }
        true
    }
}
pub fn dark() -> bool {
    unsafe {
        let mut value = 1u32;
        let mut size = 4;
        RegGetValueW(
            HKEY_CURRENT_USER,
            wide("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize").as_ptr(),
            wide("AppsUseLightTheme").as_ptr(),
            RRF_RT_REG_DWORD,
            null_mut(),
            (&mut value as *mut u32).cast(),
            &mut size,
        );
        value == 0
    }
}
pub fn autostart(enable: bool) -> Result<()> {
    use std::os::windows::process::CommandExt;
    let mut cmd = Command::new("reg.exe");
    cmd.creation_flags(0x08000000).args([
        if enable { "add" } else { "delete" },
        r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
        "/v",
        "szut-link",
        "/f",
    ]);
    if enable {
        cmd.args([
            "/t",
            "REG_SZ",
            "/d",
            &format!("\"{}\" --autostart", env::current_exe()?.display()),
        ]);
    }
    ensure!(cmd.output()?.status.success(), "无法更改开机自启");
    Ok(())
}
unsafe extern "system" fn hook(
    h: HWND,
    msg: u32,
    w: usize,
    l: isize,
    id: usize,
    _: usize,
) -> isize {
    unsafe {
        if msg == TRAY {
            let act = match l as u32 {
                WM_LBUTTONUP => {
                    if w == 0 {
                        1
                    } else {
                        7
                    }
                }
                WM_RBUTTONUP => 8,
                _ => 0,
            };
            if act != 0 {
                ACTION.store(act, Ordering::Release)
            }
            return 0;
        }
        if msg == WM_NCDESTROY {
            RemoveWindowSubclass(h, Some(hook), id);
        }
        DefSubclassProc(h, msg, w, l)
    }
}
pub struct Tray {
    data: NOTIFYICONDATAW,
    last: String,
}
impl Tray {
    pub fn new(w: &Desktop) -> Result<Self> {
        let handle = w.window().window_handle();
        let hwnd = match handle.window_handle().map(|h| h.as_raw()) {
            Ok(RawWindowHandle::Win32(raw)) => raw.hwnd.get() as HWND,
            _ => unsafe { FindWindowW(null_mut(), wide("szut-link").as_ptr()) },
        };
        let mut pid = 0;
        unsafe {
            GetWindowThreadProcessId(hwnd, &mut pid);
        }
        ensure!(pid == std::process::id(), "无窗口句柄");
        let mut data = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: TRAY,
            ..Default::default()
        };
        unsafe {
            let style = GetWindowLongW(data.hWnd, GWL_STYLE);
            SetWindowLongW(
                data.hWnd,
                GWL_STYLE,
                style & !((WS_MAXIMIZEBOX | WS_THICKFRAME) as i32),
            );
            ensure!(
                SetWindowSubclass(data.hWnd, Some(hook), 1, 0) != 0,
                "托盘初始化失败"
            );
        }
        data.szTip.fill(0);
        Ok(Self {
            data,
            last: String::new(),
        })
    }
    pub fn update(&mut self, enabled: bool, w: &Desktop) -> bool {
        if !enabled {
            self.remove();
            return false;
        }
        let tip = format!(
            "szut-link · {} · {}\n{}",
            w.get_current().label,
            w.get_status(),
            w.get_rates()
        );
        if tip == self.last {
            return true;
        }
        let color: u32 = if w.get_login() {
            0xff3384ff
        } else if w.get_connected() {
            0xff10b989
        } else if w.get_status() == "连接失败" || w.get_status() == "等待网络" {
            0xffed4758
        } else if w.get_enabled_now() {
            0xffffad36
        } else {
            0xff8894a6
        };
        let mut pixels = [0u32; 256];
        for (i, p) in pixels.iter_mut().enumerate() {
            let x = (i % 16) as i32 * 2 - 15;
            let y = (i / 16) as i32 * 2 - 15;
            if x * x + y * y <= 210 {
                *p = if x.abs() < 3 && y.abs() < 9
                    || x * x + y * y > 78 && x * x + y * y < 126 && y > -6
                {
                    0xffffffff
                } else {
                    color
                };
            }
        }
        unsafe {
            self.data.hIcon = CreateIcon(
                null_mut(),
                16,
                16,
                1,
                32,
                [0u8; 32].as_ptr(),
                pixels.as_ptr().cast(),
            );
            self.data.szTip.fill(0);
            for (dst, c) in self.data.szTip.iter_mut().take(127).zip(tip.encode_utf16()) {
                *dst = c
            }
            let ok = (!self.last.is_empty() && Shell_NotifyIconW(NIM_MODIFY, &self.data) != 0)
                || Shell_NotifyIconW(NIM_ADD, &self.data) != 0;
            DestroyIcon(self.data.hIcon);
            if ok {
                self.last = tip
            }
            ok
        }
    }
    fn remove(&mut self) {
        if !self.last.is_empty() {
            unsafe {
                Shell_NotifyIconW(NIM_DELETE, &self.data);
            }
            self.last.clear()
        }
    }
}
impl Drop for Tray {
    fn drop(&mut self) {
        self.remove()
    }
}
pub fn show(w: &Desktop) {
    let _ = w.show();
    w.window().set_minimized(false);
    unsafe {
        let h = FindWindowW(null_mut(), wide("szut-link").as_ptr());
        if !h.is_null() {
            ShowWindow(h, SW_RESTORE);
            SetForegroundWindow(h);
        }
    }
}

pub fn hide() {
    unsafe {
        let h = FindWindowW(null_mut(), wide("szut-link").as_ptr());
        if !h.is_null() {
            ShowWindow(h, SW_HIDE);
        }
    }
}

pub fn drag() {
    unsafe {
        let h = FindWindowW(null_mut(), wide("szut-link").as_ptr());
        if !h.is_null() {
            windows_sys::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture();
            PostMessageW(h, WM_NCLBUTTONDOWN, HTCAPTION as usize, 0);
        }
    }
}
pub fn popup(menu: &QuickMenu) -> Result<()> {
    unsafe {
        let mut pt = POINT::default();
        GetCursorPos(&mut pt);
        menu.show()?;
        // The winit backend creates the native window after show returns.
        slint::Timer::single_shot(Duration::from_millis(35), move || {
            let h = FindWindowW(null_mut(), wide("szut-link · 快捷菜单").as_ptr());
            if !h.is_null() {
                let mut r = RECT::default();
                GetWindowRect(h, &mut r);
                let x = (pt.x - (r.right - r.left)).max(GetSystemMetrics(SM_XVIRTUALSCREEN));
                let y = (pt.y - (r.bottom - r.top)).max(GetSystemMetrics(SM_YVIRTUALSCREEN));
                SetWindowPos(h, HWND_TOPMOST, x, y, 0, 0, SWP_NOSIZE | SWP_SHOWWINDOW);
                SetForegroundWindow(h);
            }
        });
    }
    Ok(())
}
pub fn menu_dismissed() -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, VK_ESCAPE, VK_LBUTTON,
    };
    unsafe {
        let h = FindWindowW(null_mut(), wide("szut-link · 快捷菜单").as_ptr());
        if h.is_null() {
            return false;
        }
        let mut rect = RECT::default();
        let mut pt = POINT::default();
        GetWindowRect(h, &mut rect);
        GetCursorPos(&mut pt);
        let outside =
            pt.x < rect.left || pt.x >= rect.right || pt.y < rect.top || pt.y >= rect.bottom;
        (GetForegroundWindow() == h && GetAsyncKeyState(VK_ESCAPE as i32) < 0)
            || (outside && GetAsyncKeyState(VK_LBUTTON as i32) < 0)
    }
}
