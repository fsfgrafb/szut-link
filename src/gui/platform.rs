use super::*;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{
    ptr::null_mut,
    sync::atomic::{AtomicBool, AtomicU32, Ordering},
};
use windows_sys::Win32::{
    Foundation::*,
    System::{Registry::*, Threading::*},
    UI::{Shell::*, WindowsAndMessaging::*},
};
const TRAY: u32 = WM_APP + 141;

// Native title-bar dragging enters a modal Windows loop that suspends
// Slint's timers. Move the client directly while TouchArea holds capture.
pub(super) fn enable_drag(w: &Desktop) {
    let weak = w.as_weak();
    let anchor = std::cell::Cell::new(None);
    w.on_drag_window(move |start| {
        let Some(w) = weak.upgrade() else { return };
        let mut cursor = POINT::default();
        // SAFETY: cursor points to a live, writable screen coordinate.
        if unsafe { GetCursorPos(&mut cursor) } == 0 {
            anchor.set(None);
            return;
        }
        if start {
            let pos = w.window().position();
            anchor.set(Some((cursor.x - pos.x, cursor.y - pos.y)));
        } else if let Some((x, y)) = anchor.get() {
            let target = slint::PhysicalPosition::new(cursor.x - x, cursor.y - y);
            if w.window().position() != target {
                w.window().set_position(target);
            }
        }
    });
}
pub static ACTION: AtomicU32 = AtomicU32::new(0);
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
static TRAY_LOST: AtomicBool = AtomicBool::new(false);
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

pub fn startup_error(error: &anyhow::Error) {
    let text = wide(&format!(
        "无法启动，请检查 client.toml 和状态目录。\n\n{error:#}"
    ));
    unsafe {
        MessageBoxW(
            null_mut(),
            text.as_ptr(),
            windows_sys::w!("SZUT Link"),
            MB_ICONERROR | MB_OK,
        );
    }
}
// A member of Administrators may still be running with a filtered UAC token.
// Test the effective token, without requesting elevation or changing privileges.
pub fn can_manage_adapter() -> bool {
    use windows_sys::Win32::Security::{
        CheckTokenMembership, CreateWellKnownSid, SECURITY_MAX_SID_SIZE,
        WinBuiltinAdministratorsSid,
    };
    let mut storage = [0u32; (SECURITY_MAX_SID_SIZE as usize).div_ceil(4)];
    let mut size = SECURITY_MAX_SID_SIZE;
    let sid = storage.as_mut_ptr().cast();
    let mut member = 0;
    // SAFETY: storage is aligned and sized for any SID. A null token selects
    // the caller's effective access token. Neither function retains the buffers.
    unsafe {
        CreateWellKnownSid(WinBuiltinAdministratorsSid, null_mut(), sid, &mut size) != 0
            && CheckTokenMembership(null_mut(), sid, &mut member) != 0
            && member != 0
    }
}

pub fn first(handoff: bool) -> bool {
    let name = wide("Local\\szut-link-desktop-v1");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        // A successful runas can start the new process just before the previous
        // UI exits. Never keep its mutex alive while waiting for it to close.
        unsafe {
            let mutex = CreateMutexW(null_mut(), 0, name.as_ptr());
            let error = GetLastError();
            if !mutex.is_null() && error != ERROR_ALREADY_EXISTS {
                // Keep the first handle open for the lifetime of this process.
                return true;
            }
            if !mutex.is_null() {
                CloseHandle(mutex);
            } else if error != ERROR_ACCESS_DENIED {
                return true;
            }
            if !handoff || Instant::now() >= deadline {
                let hwnd = FindWindowW(null_mut(), wide("SZUT Link").as_ptr());
                if !hwnd.is_null() {
                    PostMessageW(hwnd, TRAY, 0, WM_LBUTTONUP as isize);
                }
                return false;
            }
        }
        thread::sleep(Duration::from_millis(50));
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
const RUN_KEY: windows_sys::core::PCWSTR =
    windows_sys::w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_NAME: windows_sys::core::PCWSTR = windows_sys::w!("szut-link");

fn startup_command() -> Result<Vec<u16>> {
    Ok(wide(&format!(
        "\"{}\" --autostart",
        env::current_exe()?.display()
    )))
}

pub fn autostart_enabled() -> Result<bool> {
    let expected = startup_command()?;
    let mut actual = vec![0u16; expected.len()];
    let mut bytes = size_of_val(actual.as_slice()) as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            RUN_KEY,
            RUN_NAME,
            RRF_RT_REG_SZ,
            null_mut(),
            actual.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    match status {
        ERROR_SUCCESS => Ok(actual == expected),
        ERROR_FILE_NOT_FOUND | ERROR_MORE_DATA => Ok(false),
        _ => anyhow::bail!("无法读取开机自启设置，错误码 {status}"),
    }
}

pub fn autostart(enable: bool) -> Result<()> {
    let status = if enable {
        let command = startup_command()?;
        unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                RUN_KEY,
                RUN_NAME,
                REG_SZ,
                command.as_ptr().cast(),
                size_of_val(command.as_slice()) as u32,
            )
        }
    } else {
        unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_NAME) }
    };
    ensure!(
        status == ERROR_SUCCESS || (!enable && status == ERROR_FILE_NOT_FOUND),
        "无法更改开机自启，错误码 {status}"
    );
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
        if msg != 0 && msg == TASKBAR_CREATED.load(Ordering::Acquire) {
            TRAY_LOST.store(true, Ordering::Release);
        }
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
// NOTIFYICONDATAW reserves 128 UTF-16 words, including the terminator.
// A long node name must not push the live rates out of the tooltip.
fn tray_tip(node: &str, status: &str, download: &str, upload: &str) -> String {
    let mut tip = format!("SZUT Link  {status}");
    let rates = format!("\n{download}\n{upload}");
    if !node.is_empty() {
        tip.push('\n');
        let mut left =
            127usize.saturating_sub(tip.encode_utf16().count() + rates.encode_utf16().count());
        for ch in node.chars() {
            if ch.len_utf16() > left {
                break;
            }
            left -= ch.len_utf16();
            tip.push(ch);
        }
    }
    tip.push_str(&rates);
    tip
}

#[test]
fn tooltip_keeps_both_rates_on_their_own_lines() {
    let tip = tray_tip("主节点", "已连接", "↓ 0.5 KiB/s", "↑ 1.2 KiB/s");
    assert_eq!(tip, "SZUT Link  已连接\n主节点\n↓ 0.5 KiB/s\n↑ 1.2 KiB/s");
    let long = tray_tip(&"🚀".repeat(120), "已连接", "↓ 15 MiB/s", "↑ 3 KiB/s");
    assert!(long.encode_utf16().count() <= 127);
    assert!(long.ends_with("\n↓ 15 MiB/s\n↑ 3 KiB/s"));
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
            _ => unsafe { FindWindowW(null_mut(), wide("SZUT Link").as_ptr()) },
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
            // Slint applies its title on first show. A tray-only launch must
            // already be discoverable by a second instance before then.
            if !w.window().is_visible() {
                SetWindowTextW(hwnd, windows_sys::w!("SZUT Link"));
            }
            let created = RegisterWindowMessageW(windows_sys::w!("TaskbarCreated"));
            if created != 0 {
                TASKBAR_CREATED.store(created, Ordering::Release);
                // Explorer normally runs at a lower integrity level than our UI.
                ChangeWindowMessageFilterEx(hwnd, created, MSGFLT_ALLOW, null_mut());
            }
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
    pub fn popup(&self, w: &Desktop, enabled: bool, peers: &[Peer], current: usize) {
        tray_menu::popup(self.data.hWnd, w, enabled, peers, current);
    }
    pub fn update(&mut self, enabled: bool, w: &Desktop) -> bool {
        if TRAY_LOST.swap(false, Ordering::AcqRel) {
            self.last.clear();
        }
        if !enabled {
            self.remove();
            return false;
        }
        let tip = tray_tip(
            &w.get_current().label,
            &w.get_status(),
            &w.get_download_rate(),
            &w.get_upload_rate(),
        );
        if tip == self.last {
            return true;
        }
        let color: u32 = if w.get_login() || w.get_status() == "验证登录态" {
            0xff8894a6
        } else if w.get_connected() {
            0xff10b989
        } else if w.get_status() == "连接失败" || w.get_status() == "等待网络" {
            0xffed4758
        } else if w.get_enabled_now() {
            0xffffad36
        } else {
            0xff509bf5
        };
        let alpha = include_bytes!(concat!(env!("OUT_DIR"), "/tray.alpha"));
        let pixels = alpha.map(|a| {
            let mix = |n: u32| (((color >> n) & 255) * u32::from(a) + 127) / 255;
            (u32::from(a) << 24) | (mix(16) << 16) | (mix(8) << 8) | mix(0)
        });
        unsafe {
            self.data.hIcon = CreateIcon(
                null_mut(),
                32,
                32,
                1,
                32,
                [0u8; 128].as_ptr(),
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
        tray_menu::dismiss();
        self.remove()
    }
}
#[cfg(feature = "gui-smoke")]
pub(super) fn check_hidden_tray(w: &Desktop) -> Result<()> {
    let mut tray = Tray::new(w)?;
    let hwnd = tray.data.hWnd;
    let mut title = [0u16; 32];
    let len = unsafe { GetWindowTextW(hwnd, title.as_mut_ptr(), title.len() as i32) };
    ensure!(String::from_utf16_lossy(&title[..len as usize]) == "SZUT Link");
    ensure!(tray.update(true, w), "tray registration failed");
    ensure!(
        unsafe { IsWindowVisible(hwnd) } == 0,
        "unexpected visible window"
    );
    Ok(())
}
pub fn show(w: &Desktop) {
    if !w.window().is_visible() {
        let _ = w.show();
        return;
    }
    w.window().set_minimized(false);
    unsafe {
        let h = FindWindowW(null_mut(), wide("SZUT Link").as_ptr());
        if !h.is_null() {
            ShowWindow(h, SW_RESTORE);
            SetForegroundWindow(h);
        }
    }
}

pub fn hide() {
    unsafe {
        let h = FindWindowW(null_mut(), wide("SZUT Link").as_ptr());
        if !h.is_null() {
            ShowWindow(h, SW_HIDE);
        }
    }
}

pub const NODE_BASE: u32 = 100;
