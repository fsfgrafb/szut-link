//! Short-lived native tool windows. The tray owner stays hidden and Slint's
//! event loop keeps running during both the menu and its opacity transitions.
use super::{
    Desktop, Peer,
    platform::{ACTION, NODE_BASE},
};
use std::{
    cell::{Cell, RefCell},
    ptr::null_mut,
    rc::Rc,
    sync::atomic::Ordering,
    time::Instant,
};
use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        UI::{HiDpi::*, Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*},
    },
    core::w,
};

thread_local! {
    static ACTIVE: RefCell<Option<Rc<Menu>>> = const { RefCell::new(None) };
}

const SWITCH: usize = 2;
const EXIT: usize = 5;
const NONE: usize = usize::MAX;

#[cfg(test)]
pub(super) mod tests;

struct Row {
    title: Vec<u16>,
    glyph: u16,
    disabled: bool,
}

impl Row {
    fn new(title: &str, glyph: u16, disabled: bool) -> Self {
        Self {
            title: title.encode_utf16().chain([0]).collect(),
            glyph,
            disabled,
        }
    }
}

struct Panel {
    hwnd: HWND,
    rect: RECT,
    rows: Vec<Row>,
    selected: Cell<usize>,
    offset: Cell<usize>,
    capacity: usize,
    alpha: Cell<u8>,
    open: Cell<bool>,
}

impl Panel {
    fn new(rows: Vec<Row>, rect: RECT, capacity: usize, child: bool) -> Option<Self> {
        unsafe {
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW
                    | WS_EX_TOPMOST
                    | WS_EX_LAYERED
                    | if child { WS_EX_NOACTIVATE } else { 0 },
                w!("STATIC"),
                w!("SZUT Link Menu"),
                WS_POPUP,
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
            );
            if hwnd.is_null() {
                return None;
            }
            let panel = Self {
                hwnd,
                rect,
                rows,
                capacity,
                selected: Cell::new(NONE),
                offset: Cell::new(0),
                alpha: Cell::new(0),
                open: Cell::new(false),
            };
            if SetWindowSubclass(hwnd, Some(events), 1, usize::from(child)) == 0
                || SetLayeredWindowAttributes(hwnd, 0, 0, LWA_ALPHA) == 0
            {
                return None;
            }
            Some(panel)
        }
    }

    fn select(&self, index: usize) {
        if self.selected.replace(index) == index {
            return;
        }
        if index != NONE {
            self.offset.set(
                self.offset
                    .get()
                    .min(index)
                    .max((index + 1).saturating_sub(self.capacity)),
            );
        }
        unsafe {
            InvalidateRect(self.hwnd, null_mut(), 0);
        }
    }

    fn contains(&self, p: POINT) -> bool {
        p.x >= self.rect.left
            && p.x < self.rect.right
            && p.y >= self.rect.top
            && p.y < self.rect.bottom
    }
}

impl Drop for Panel {
    fn drop(&mut self) {
        unsafe {
            RemoveWindowSubclass(self.hwnd, Some(events), 1);
            DestroyWindow(self.hwnd);
        }
    }
}

struct Menu {
    main: Panel,
    nodes: Panel,
    dpi: i32,
    text: HFONT,
    icons: HFONT,
    chevron: HFONT,
    background: COLORREF,
    ink: COLORREF,
    muted: COLORREF,
    accent: COLORREF,
    soft: COLORREF,
    line: COLORREF,
    animate: bool,
    last: Cell<Instant>,
    command: Cell<u32>,
}

fn rgb(c: slint::Color) -> COLORREF {
    u32::from_le_bytes([c.red(), c.green(), c.blue(), 0])
}

// The build script rasterizes the same SVGs used by the bottom navigation.
fn paint_icon(dc: HDC, icon: &[u8; 68 * 68], x: i32, y: i32, side: i32, ink: u32, bg: u32) {
    let mut pixels = Vec::with_capacity(icon.len());
    for &alpha in icon {
        let a = u32::from(alpha);
        let mix = |shift: u32| {
            (((ink >> shift) & 255) * a + ((bg >> shift) & 255) * (255 - a) + 127) / 255
        };
        pixels.push(mix(0) << 16 | mix(8) << 8 | mix(16));
    }
    let mut info = BITMAPINFO::default();
    info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
    info.bmiHeader.biWidth = 68;
    info.bmiHeader.biHeight = -68;
    info.bmiHeader.biPlanes = 1;
    info.bmiHeader.biBitCount = 32;
    unsafe {
        SetStretchBltMode(dc, HALFTONE);
        SetBrushOrgEx(dc, 0, 0, null_mut());
        StretchDIBits(
            dc,
            x - side / 2,
            y - side / 2,
            side,
            side,
            0,
            0,
            68,
            68,
            pixels.as_ptr().cast(),
            &info,
            DIB_RGB_COLORS,
            SRCCOPY,
        );
    }
}
fn position(work: RECT, x: i32, y: i32, width: i32, height: i32) -> RECT {
    let left = x.min(work.right - width).max(work.left);
    let top = y.min(work.bottom - height).max(work.top);
    RECT {
        left,
        top,
        right: left + width,
        bottom: top + height,
    }
}

impl Menu {
    fn new(
        w: &Desktop,
        enabled: bool,
        peers: &[Peer],
        current: usize,
        dpi: i32,
        pt: POINT,
        work: RECT,
    ) -> Option<Self> {
        let px = |n: i32| (n * dpi + 48) / 96;
        let rows = vec![
            Row::new("首页", 0, false),
            Row::new(
                if enabled {
                    "关闭转发"
                } else {
                    "开启转发"
                },
                0xe7e8,
                w.get_login() || peers.is_empty(),
            ),
            Row::new("切换节点", 0xe968, peers.is_empty()),
            Row::new("日志", 0, false),
            Row::new("设置", 0, false),
            Row::new("退出", 0xe8bb, false),
        ];
        let height = px(6) * 2 + px(34) * 6 + px(9);
        let width = px(172);
        let x = if pt.x + width > work.right {
            pt.x - width
        } else {
            pt.x
        };
        let y = if pt.y + height > work.bottom {
            pt.y - height
        } else {
            pt.y
        };
        let main = Panel::new(rows, position(work, x, y, width, height), 6, false)?;
        let width = px(192);
        let capacity = ((work.bottom - work.top - px(6) * 2) / px(34)).max(1) as usize;
        let height = px(6) * 2 + px(34) * peers.len().min(capacity) as i32;
        let x = if main.rect.right + width <= work.right {
            main.rect.right
        } else {
            main.rect.left - width
        };
        let y = main.rect.top + px(34) * SWITCH as i32;
        let rows = peers
            .iter()
            .enumerate()
            .map(|(i, p)| Row::new(&p.label, if current == i { 0xe73e } else { 0 }, false))
            .collect();
        let nodes = Panel::new(rows, position(work, x, y, width, height), capacity, true)?;
        let font = |size, face| unsafe {
            CreateFontW(
                -px(size),
                0,
                0,
                0,
                FW_NORMAL as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET.into(),
                0,
                0,
                CLEARTYPE_QUALITY.into(),
                0,
                face,
            )
        };
        let mut motion = 1i32;
        unsafe {
            SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&raw mut motion).cast(), 0);
        }
        let menu = Self {
            main,
            nodes,
            dpi,
            text: font(14, w!("Microsoft YaHei UI")),
            icons: font(14, w!("Segoe MDL2 Assets")),
            chevron: font(9, w!("Segoe MDL2 Assets")),
            background: rgb(w.get_panel()),
            ink: rgb(w.get_ink()),
            muted: rgb(w.get_muted()),
            accent: rgb(w.get_accent()),
            soft: rgb(w.get_soft()),
            line: rgb(w.get_line()),
            animate: motion != 0,
            last: Cell::new(Instant::now()),
            command: Cell::new(0),
        };
        for panel in [&menu.main, &menu.nodes] {
            unsafe {
                let r = panel.rect;
                let region = CreateRoundRectRgn(
                    0,
                    0,
                    r.right - r.left + 1,
                    r.bottom - r.top + 1,
                    px(16),
                    px(16),
                );
                if SetWindowRgn(panel.hwnd, region, 0) == 0 {
                    DeleteObject(region);
                }
            }
        }
        Some(menu)
    }
    fn px(&self, n: i32) -> i32 {
        (n * self.dpi + 48) / 96
    }
    fn panel(&self, child: bool) -> &Panel {
        if child { &self.nodes } else { &self.main }
    }
    fn top(&self, child: bool, slot: usize) -> i32 {
        self.px(6)
            + self.px(34) * slot as i32
            + if !child && slot == EXIT {
                self.px(9)
            } else {
                0
            }
    }
    fn hit(&self, child: bool, pt: POINT) -> usize {
        let p = self.panel(child);
        let y = pt.y - p.rect.top;
        (0..p.rows.len().min(p.capacity))
            .find(|&i| {
                let top = self.top(child, i);
                y >= top && y < top + self.px(34)
            })
            .map_or(NONE, |i| i + p.offset.get())
    }
    fn paint(&self, child: bool, dc: HDC) {
        let p = self.panel(child);
        let px = |n| self.px(n);
        let width = p.rect.right - p.rect.left;
        let height = p.rect.bottom - p.rect.top;
        unsafe {
            let saved = SaveDC(dc);
            if saved == 0 {
                return;
            }
            let brush = GetStockObject(DC_BRUSH);
            SetDCBrushColor(dc, self.background);
            FillRect(
                dc,
                &RECT {
                    left: 0,
                    top: 0,
                    right: width,
                    bottom: height,
                },
                brush,
            );
            SetBkMode(dc, TRANSPARENT as i32);
            for (slot, row) in p
                .rows
                .iter()
                .skip(p.offset.get())
                .take(p.capacity)
                .enumerate()
            {
                let top = self.top(child, slot);
                let mut r = RECT {
                    top,
                    left: 0,
                    right: width,
                    bottom: top + px(34),
                };
                if !child && slot == EXIT {
                    let y = top - px(5);
                    SetDCBrushColor(dc, self.line);
                    FillRect(
                        dc,
                        &RECT {
                            top: y,
                            bottom: y + 1,
                            ..r
                        },
                        brush,
                    );
                }
                let hover = p.selected.get() == slot + p.offset.get() && !row.disabled;
                if hover {
                    SetDCBrushColor(dc, self.soft);
                    FillRect(dc, &r, brush);
                }
                SelectObject(dc, self.icons);
                SetTextColor(dc, if child { self.accent } else { self.muted });
                if !child && row.glyph == 0 {
                    let icon = match slot {
                        0 => include_bytes!(concat!(env!("OUT_DIR"), "/home.alpha")),
                        3 => include_bytes!(concat!(env!("OUT_DIR"), "/logs.alpha")),
                        _ => include_bytes!(concat!(env!("OUT_DIR"), "/settings.alpha")),
                    };
                    paint_icon(
                        dc,
                        icon,
                        px(21),
                        top + px(17),
                        px(17),
                        self.muted,
                        if hover { self.soft } else { self.background },
                    );
                } else if row.glyph != 0 {
                    let mut icon = RECT {
                        left: px(9),
                        right: px(33),
                        ..r
                    };
                    DrawTextW(
                        dc,
                        &row.glyph,
                        1,
                        &mut icon,
                        DT_SINGLELINE | DT_CENTER | DT_VCENTER,
                    );
                }
                if !child && slot == SWITCH && !row.disabled {
                    SelectObject(dc, self.chevron);
                    let mut arrow = RECT {
                        left: width - px(32),
                        right: width - px(8),
                        ..r
                    };
                    DrawTextW(
                        dc,
                        &0xe76cu16,
                        1,
                        &mut arrow,
                        DT_SINGLELINE | DT_CENTER | DT_VCENTER,
                    );
                }
                SelectObject(dc, self.text);
                SetTextColor(dc, if row.disabled { self.muted } else { self.ink });
                r.left = px(38);
                r.right -= px(if child { 12 } else { 32 });
                DrawTextW(
                    dc,
                    row.title.as_ptr(),
                    -1,
                    &mut r,
                    DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX,
                );
            }
            RestoreDC(dc, saved);
        }
    }

    fn toggle(&self, child: bool, open: bool) {
        let p = self.panel(child);
        if p.open.replace(open) == open {
            return;
        }
        unsafe {
            if open {
                ShowWindow(p.hwnd, SW_SHOWNOACTIVATE);
                InvalidateRect(p.hwnd, null_mut(), 0);
                UpdateWindow(p.hwnd);
            }
            self.last.set(Instant::now());
            if !self.animate || SetTimer(self.main.hwnd, 1, 15, None) == 0 {
                self.fade(255);
            }
        }
    }
    fn fade(&self, step: u8) {
        let mut done = true;
        for p in [&self.main, &self.nodes] {
            let before = p.alpha.get();
            let next = if p.open.get() {
                before.saturating_add(step)
            } else {
                before.saturating_sub(step)
            };
            done &= next == if p.open.get() { 255 } else { 0 };
            if next != before {
                p.alpha.set(next);
                unsafe {
                    SetLayeredWindowAttributes(p.hwnd, 0, next, LWA_ALPHA);
                }
            }
            if !p.open.get() && next == 0 && before != 0 {
                unsafe {
                    ShowWindow(p.hwnd, SW_HIDE);
                }
            }
        }
        if done {
            unsafe {
                KillTimer(self.main.hwnd, 1);
            }
            if !self.main.open.get() {
                dismiss();
                if self.command.get() != 0 {
                    ACTION.store(self.command.get(), Ordering::Release);
                }
            }
        }
    }
    fn close(&self, command: u32) {
        if !self.main.open.get() {
            return;
        }
        self.command.set(command);
        self.nodes.open.set(false);
        self.toggle(false, false);
        unsafe {
            if GetCapture() == self.main.hwnd {
                ReleaseCapture();
            }
        }
    }
    fn submenu(&self, show: bool) {
        unsafe {
            KillTimer(self.main.hwnd, 2);
        }
        if !show {
            self.nodes.select(NONE);
        }
        self.toggle(true, show && !self.nodes.rows.is_empty());
    }
    fn choose(&self, child: bool) {
        let p = self.panel(child);
        let i = p.selected.get();
        if p.rows.get(i).is_none_or(|row| row.disabled) {
            return;
        }
        if child {
            self.close(NODE_BASE + i as u32);
        } else if i == SWITCH {
            self.submenu(true);
            self.nodes.select(0);
        } else {
            self.close(i as u32 + 1);
        }
    }
    fn pointer(&self, msg: u32) {
        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt) } == 0 {
            return;
        }
        self.point_at(msg, pt);
    }
    fn point_at(&self, msg: u32, pt: POINT) {
        let child = self.nodes.open.get() && self.nodes.contains(pt);
        if !child && !self.main.contains(pt) {
            if matches!(msg, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN) {
                self.close(0);
            }
            return;
        }
        let index = self.hit(child, pt);
        let panel = self.panel(child);
        if panel.selected.get() != index {
            panel.select(index);
            if !child {
                // Wait before opening so moving past this row won't flash a submenu.
                if index != SWITCH {
                    self.submenu(false);
                } else if !self.nodes.open.get()
                    && unsafe { SetTimer(self.main.hwnd, 2, 145, None) } == 0
                {
                    self.submenu(true);
                }
            }
        }
        if matches!(msg, WM_LBUTTONUP | WM_RBUTTONUP) {
            self.choose(child);
        }
    }
    fn key(&self, key: u16) {
        let child = self.nodes.open.get() && self.nodes.selected.get() != NONE;
        let p = self.panel(child);
        match key {
            VK_ESCAPE | VK_LEFT if self.nodes.open.get() => self.submenu(false),
            VK_ESCAPE | VK_TAB => self.close(0),
            VK_RIGHT if !child && p.selected.get() == SWITCH => self.choose(false),
            VK_RETURN | VK_SPACE => self.choose(child),
            VK_UP | VK_DOWN | VK_HOME | VK_END => {
                if !child {
                    self.submenu(false);
                }
                let n = p.rows.len();
                let reverse = matches!(key, VK_UP | VK_END);
                let mut i = p.selected.get();
                if i == NONE || matches!(key, VK_HOME | VK_END) {
                    i = if reverse { 0 } else { n - 1 };
                }
                for _ in 0..n {
                    i = if reverse {
                        (i + n - 1) % n
                    } else {
                        (i + 1) % n
                    };
                    if !p.rows[i].disabled {
                        p.select(i);
                        break;
                    }
                }
            }
            _ => {}
        }
    }
}

impl Drop for Menu {
    fn drop(&mut self) {
        unsafe {
            DeleteObject(self.icons);
            DeleteObject(self.chevron);
            DeleteObject(self.text);
        }
    }
}

pub(super) fn dismiss() {
    // Drop outside the RefCell borrow: DestroyWindow can dispatch messages.
    drop(ACTIVE.with(|a| a.take()));
}

// SAFETY: the subclass is installed only on these two UI-thread tool windows.
// Cloning before dispatch keeps both alive during nested focus/paint messages.
unsafe extern "system" fn events(
    hwnd: HWND,
    msg: u32,
    key: usize,
    param: isize,
    _: usize,
    data: usize,
) -> isize {
    unsafe {
        if let Some(m) = ACTIVE.with_borrow(Clone::clone) {
            match msg {
                WM_PAINT => {
                    let mut paint = PAINTSTRUCT::default();
                    let dc = BeginPaint(hwnd, &mut paint);
                    m.paint(data != 0, dc);
                    EndPaint(hwnd, &paint);
                    return 0;
                }
                WM_ERASEBKGND => return 1,
                WM_TIMER if key == 2 => {
                    KillTimer(hwnd, 2);
                    if m.main.open.get() && m.main.selected.get() == SWITCH {
                        m.submenu(true);
                    }
                    return 0;
                }
                WM_TIMER if key == 1 => {
                    let ms = m.last.replace(Instant::now()).elapsed().as_millis();
                    m.fade((ms * 255 / 120).clamp(1, 255) as u8);
                    return 0;
                }
                WM_ACTIVATE if key & 0xffff == 0 && data == 0 => m.close(0),
                WM_CANCELMODE | WM_CAPTURECHANGED => m.close(0),
                WM_KEYDOWN if m.main.open.get() => {
                    m.key(key as u16);
                    return 0;
                }
                WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP
                | WM_MBUTTONDOWN
                    if m.main.open.get() =>
                {
                    m.pointer(msg);
                    return 0;
                }
                WM_MOUSEWHEEL if m.nodes.open.get() => {
                    let p = &m.nodes;
                    let delta = (key >> 16) as i16;
                    let offset =
                        p.offset
                            .get()
                            .saturating_add_signed(if delta > 0 { -3 } else { 3 });
                    p.offset
                        .set(offset.min(p.rows.len().saturating_sub(p.capacity)));
                    m.pointer(WM_MOUSEMOVE);
                    InvalidateRect(p.hwnd, null_mut(), 0);
                    return 0;
                }
                _ => {}
            }
        }
        DefSubclassProc(hwnd, msg, key, param)
    }
}

pub(super) fn popup(hwnd: HWND, w: &Desktop, enabled: bool, peers: &[Peer], current: usize) {
    dismiss();
    unsafe {
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt) == 0 {
            return;
        }
        let monitor = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(monitor, &mut info) == 0 {
            return;
        }
        let (mut dpi, mut y) = (0, 0);
        if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut y) != 0 {
            dpi = GetDpiForWindow(hwnd);
        }
        let Some(menu) = Menu::new(
            w,
            enabled,
            peers,
            current,
            dpi.max(96) as i32,
            pt,
            info.rcWork,
        ) else {
            return;
        };
        let menu = Rc::new(menu);
        ACTIVE.set(Some(menu.clone()));
        menu.toggle(false, true);
        let main = menu.main.hwnd;
        SetForegroundWindow(main);
        SetFocus(main);
        SetCapture(main);
        if GetCapture() != main {
            menu.close(0);
        }
    }
}
