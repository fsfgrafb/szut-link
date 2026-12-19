use super::*;
use anyhow::{Result, ensure};
use std::ptr::{null, null_mut};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    System::LibraryLoader::GetModuleHandleW,
    UI::{HiDpi::*, Input::KeyboardAndMouse::EnableWindow, WindowsAndMessaging::*},
};
fn wide(t: &str) -> Vec<u16> {
    t.encode_utf16().chain([0]).collect()
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_CLOSE => {
            EVENT.set(Some(EXIT));
            0
        }
        WM_COMMAND => {
            let id = w & 0xffff;
            let notification = w >> 16;
            if (id == PICK && notification == CBN_SELCHANGE as usize)
                || (matches!(ITEMS.get(id), Some((Kind::Button, ..))) && notification == 0)
            {
                EVENT.set(Some(id));
            }
            0
        }
        // SAFETY: forward the original message unchanged.
        _ => unsafe { DefWindowProcW(hwnd, msg, w, l) },
    }
}

pub struct Ui {
    window: HWND,
    controls: Vec<HWND>,
    font: HFONT,
    heading: HFONT,
    qr: Cell<(HWND, HBITMAP)>,
}
impl Ui {
    pub fn new() -> Result<Self> {
        // SAFETY: all HWNDs belong to this thread. String pointers live through their synchronous calls.
        unsafe {
            SetProcessDPIAware();
            let module = GetModuleHandleW(null());
            let class = wide("SzutLinkDesktop");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(proc),
                hInstance: module,
                lpszClassName: class.as_ptr(),
                hCursor: LoadCursorW(null_mut(), IDC_ARROW),
                hbrBackground: (COLOR_BTNFACE + 1) as _,
                ..Default::default()
            };
            ensure!(RegisterClassW(&wc) != 0, "RegisterClassW failed");
            let dpi = GetDpiForSystem() as i32;
            let scale = |v: i32| v * dpi / 96;
            let mut rect = RECT {
                right: scale(WIDTH),
                bottom: scale(HEIGHT),
                ..Default::default()
            };
            let style = WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
            AdjustWindowRect(&mut rect, style, 0);
            let window = CreateWindowExW(
                0,
                class.as_ptr(),
                wide("szut-link").as_ptr(),
                style,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                rect.right - rect.left,
                rect.bottom - rect.top,
                null_mut(),
                null_mut(),
                module,
                null(),
            );
            ensure!(!window.is_null(), "window creation failed");
            let font = CreateFontW(
                -scale(15),
                0,
                0,
                0,
                400,
                0,
                0,
                0,
                DEFAULT_CHARSET as _,
                0,
                0,
                0,
                0,
                wide("Microsoft YaHei UI").as_ptr(),
            );
            let heading = CreateFontW(
                -scale(20),
                0,
                0,
                0,
                650,
                0,
                0,
                0,
                DEFAULT_CHARSET as _,
                0,
                0,
                0,
                0,
                wide("Segoe UI").as_ptr(),
            );
            let mut controls = vec![];
            for (id, (kind, text, x, y, w, h)) in ITEMS.iter().enumerate() {
                let (name, flags, extra) = match kind {
                    Button => ("BUTTON", WS_TABSTOP, 0),
                    Field => ("EDIT", WS_TABSTOP | ES_AUTOHSCROLL as u32, WS_EX_CLIENTEDGE),
                    Combo => (
                        "COMBOBOX",
                        WS_TABSTOP | CBS_DROPDOWNLIST as u32 | WS_VSCROLL,
                        0,
                    ),
                    Label => ("STATIC", 0x80 | if id == STATUS { 2 } else { 0 }, 0),
                };
                let child = CreateWindowExW(
                    extra,
                    wide(name).as_ptr(),
                    wide(text).as_ptr(),
                    WS_CHILD | WS_VISIBLE | flags,
                    scale(*x),
                    scale(*y),
                    scale(*w),
                    scale(if id == PICK { 240 } else { *h }),
                    window,
                    id as _,
                    module,
                    null(),
                );
                ensure!(!child.is_null(), "cannot create {name}");
                SendMessageW(
                    child,
                    WM_SETFONT,
                    if id == 0 { heading } else { font } as _,
                    1,
                );
                controls.push(child);
            }
            ShowWindow(window, SW_SHOW);
            Ok(Self {
                window,
                controls,
                font,
                heading,
                qr: Cell::new((null_mut(), null_mut())),
            })
        }
    }
    pub fn hide_code(&self) {
        let (image, bitmap) = self.qr.replace((null_mut(), null_mut()));
        if !image.is_null() {
            unsafe {
                DestroyWindow(image);
                DeleteObject(bitmap);
                for &w in &self.controls[PICK..=PROMPT] {
                    ShowWindow(w, SW_SHOW);
                }
            }
        }
    }
    pub fn show_code(&self, side: usize, bits: &[u8]) -> Result<()> {
        self.hide_code();
        // SAFETY: CreateBitmap copies all 32-bit pixels. The control and bitmap
        // stay on this GUI thread and are destroyed in reverse order.
        unsafe {
            let dpi = GetDpiForSystem() as i32;
            let (width, pixels) = raster(side, bits, (294 * dpi / 96) as usize);
            let w = width as i32;
            let bitmap = CreateBitmap(w, w, 1, 32, pixels.as_ptr().cast());
            ensure!(!bitmap.is_null(), "无法创建二维码");
            let image = CreateWindowExW(
                0,
                wide("STATIC").as_ptr(),
                null(),
                WS_CHILD | 0x0e,
                (WIDTH * dpi / 96 - w) / 2,
                (390 * dpi / 96 - w) / 2,
                w,
                w,
                self.window,
                null_mut(),
                GetModuleHandleW(null()),
                null(),
            );
            if image.is_null() {
                DeleteObject(bitmap);
                anyhow::bail!("无法显示二维码")
            }
            for &widget in &self.controls[PICK..=PROMPT] {
                ShowWindow(widget, SW_HIDE);
            }
            SendMessageW(image, 0x0172, 0, bitmap as _);
            ShowWindow(image, SW_SHOW);
            self.qr.set((image, bitmap));
        }
        Ok(())
    }
    pub fn event(&self, idle: bool) -> Option<usize> {
        // Pump one message at a time so commands cannot overwrite each other.
        unsafe {
            let mut msg = MSG::default();
            if idle && EVENT.get().is_none() {
                WaitMessage();
            }
            while EVENT.get().is_none() && PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0
            {
                if IsDialogMessageW(self.window, &msg) == 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            EVENT.take()
        }
    }
    pub fn set(&self, i: usize, s: &str) {
        unsafe {
            SetWindowTextW(self.controls[i], wide(s).as_ptr());
        }
    }
    pub fn get(&self, i: usize) -> String {
        unsafe {
            let h = self.controls[i];
            let mut buf = vec![0; GetWindowTextLengthW(h) as usize + 1];
            let len = GetWindowTextW(h, buf.as_mut_ptr(), buf.len() as _);
            String::from_utf16_lossy(&buf[..len as usize])
        }
    }
    pub fn mask(&self, on: bool) {
        unsafe {
            SendMessageW(self.controls[INPUT], 0xcc, if on { 0x25cf } else { 0 }, 0);
        }
    }
    pub fn enable(&self, i: usize, on: bool) {
        unsafe {
            EnableWindow(self.controls[i], on.into());
        }
    }
    pub fn list(&self, names: impl Iterator<Item = String>, selected: usize) {
        let h = self.controls[PICK];
        unsafe {
            SendMessageW(h, CB_RESETCONTENT, 0, 0);
            for name in names {
                SendMessageW(h, CB_ADDSTRING, 0, wide(&name).as_ptr() as _);
            }
            SendMessageW(h, CB_SETCURSEL, selected, 0);
        }
    }
    pub fn selected(&self) -> usize {
        unsafe { SendMessageW(self.controls[PICK], CB_GETCURSEL, 0, 0) as usize }
    }
}
impl Drop for Ui {
    fn drop(&mut self) {
        self.hide_code();
        unsafe {
            DestroyWindow(self.window);
            DeleteObject(self.font);
            DeleteObject(self.heading);
        }
    }
}
