//! Keep native popup navigation and positioning. Draw the rows with the same
//! palette as the main window, even when its theme differs from Windows.
use super::{Desktop, Peer, platform::NODE_BASE};
use std::{cell::RefCell, ptr::null_mut};
use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        UI::{Controls::*, HiDpi::*, WindowsAndMessaging::*},
    },
    core::w,
};

thread_local! {
    // TrackPopupMenu sends measure/draw synchronously to its owner on this thread.
    static ACTIVE: RefCell<Option<Menu>> = const { RefCell::new(None) };
}

struct Item {
    title: Vec<u16>,
    glyph: u16,
    id: u32,
}

struct Menu {
    items: Vec<Item>,
    dpi: i32,
    dark: bool,
    text: HFONT,
    icons: HFONT,
    background: HBRUSH,
    ink: COLORREF,
    muted: COLORREF,
    accent: COLORREF,
    soft: COLORREF,
    line: COLORREF,
}

fn rgb(c: slint::Color) -> COLORREF {
    u32::from_le_bytes([c.red(), c.green(), c.blue(), 0])
}

impl Menu {
    fn new(w: &Desktop, dpi: i32) -> Self {
        let font = |size: i32, face| unsafe {
            CreateFontW(
                -(size * dpi + 48) / 96,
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
        Self {
            items: Vec::new(),
            dpi,
            dark: w.get_dark(),
            text: font(15, w!("Microsoft YaHei UI")),
            icons: font(16, w!("Segoe MDL2 Assets")),
            background: unsafe { CreateSolidBrush(rgb(w.get_panel())) },
            ink: rgb(w.get_ink()),
            muted: rgb(w.get_muted()),
            accent: rgb(w.get_accent()),
            soft: rgb(w.get_soft()),
            line: rgb(w.get_line()),
        }
    }

    fn px(&self, n: i32) -> i32 {
        (n * self.dpi + 48) / 96
    }

    fn create(&self) -> HMENU {
        unsafe {
            let menu = CreatePopupMenu();
            if !menu.is_null() {
                SetMenuInfo(
                    menu,
                    &MENUINFO {
                        cbSize: size_of::<MENUINFO>() as u32,
                        fMask: MIM_BACKGROUND | MIM_STYLE,
                        dwStyle: MNS_NOCHECK,
                        hbrBack: self.background,
                        ..Default::default()
                    },
                );
            }
            menu
        }
    }

    fn append(&mut self, menu: HMENU, id: u32, label: &str, glyph: u16, state: u32, sub: HMENU) {
        let mut title: Vec<_> = label.encode_utf16().chain([0]).collect();
        // Keep a native text label for accessibility. Only an index, never a
        // pointer into the Vec, is passed back through itemData.
        let info = MENUITEMINFOW {
            cbSize: size_of::<MENUITEMINFOW>() as u32,
            fMask: MIIM_FTYPE | MIIM_STRING | MIIM_ID | MIIM_STATE | MIIM_DATA | MIIM_SUBMENU,
            fType: MFT_OWNERDRAW,
            fState: state,
            wID: id,
            dwItemData: self.items.len() + 1,
            dwTypeData: title.as_mut_ptr(),
            hSubMenu: sub,
            ..Default::default()
        };
        if unsafe { InsertMenuItemW(menu, u32::MAX, 1, &info) } != 0 {
            self.items.push(Item { title, glyph, id });
        } else if !sub.is_null() {
            unsafe {
                DestroyMenu(sub);
            }
        }
    }

    fn build(&mut self, enabled: bool, login: bool, peers: &[Peer], current: usize) -> HMENU {
        let menu = self.create();
        if menu.is_null() {
            return menu;
        }
        let power = if enabled {
            "关闭转发"
        } else {
            "开启转发"
        };
        let nodes = if peers.is_empty() {
            null_mut()
        } else {
            self.create()
        };
        if !nodes.is_null() {
            for (index, peer) in peers.iter().enumerate() {
                let state = if index == current {
                    MFS_CHECKED
                } else {
                    MFS_ENABLED
                };
                self.append(
                    nodes,
                    NODE_BASE + index as u32,
                    &peer.label,
                    0,
                    state,
                    null_mut(),
                );
            }
        }
        for (id, label, glyph) in [
            (1, "首页", 0xe80f),
            (2, power, 0xe7e8),
            (3, "切换节点", 0xe968),
            (4, "日志", 0xe81c),
            (5, "设置", 0xe713),
            (6, "退出", 0xe8bb),
        ] {
            let sub = if id == 3 { nodes } else { null_mut() };
            let disabled = (id == 2 && (login || peers.is_empty())) || (id == 3 && nodes.is_null());
            self.append(
                menu,
                id,
                label,
                glyph,
                if disabled { MFS_DISABLED } else { MFS_ENABLED },
                sub,
            );
        }
        menu
    }

    fn draw(&self, row: &Item, item: &DRAWITEMSTRUCT) {
        let dc = item.hDC;
        let px = |n| self.px(n);
        let mut r = item.rcItem;
        let disabled = item.itemState & (ODS_GRAYED | ODS_DISABLED) != 0;
        let selected = !disabled && item.itemState & ODS_SELECTED != 0;
        let checked = item.itemState & ODS_CHECKED != 0;
        let color = if disabled {
            self.muted
        } else if selected || checked {
            self.accent
        } else {
            self.ink
        };
        unsafe {
            let saved = SaveDC(dc);
            if saved == 0 {
                return;
            }
            FillRect(dc, &r, self.background);
            SelectObject(dc, GetStockObject(DC_BRUSH));
            SelectObject(dc, GetStockObject(NULL_PEN));
            if row.id == 6 {
                let y = r.top + px(4);
                SetDCBrushColor(dc, self.line);
                let divider = RECT {
                    left: r.left + px(12),
                    right: r.right - px(12),
                    top: y,
                    bottom: y + 1,
                };
                FillRect(dc, &divider, GetStockObject(DC_BRUSH));
                r.top += px(8);
            }
            if selected {
                SetDCBrushColor(dc, self.soft);
                RoundRect(
                    dc,
                    r.left + px(1),
                    r.top + px(1),
                    r.right - px(1),
                    r.bottom - px(1),
                    px(16),
                    px(16),
                );
            }
            // USER32 paints the submenu arrow in black or white after this
            // callback, regardless of the application palette.
            if row.id == 3 && !disabled {
                let x = r.right - GetSystemMetricsForDpi(SM_CXMENUCHECK, self.dpi as u32) / 2;
                let y = (r.top + r.bottom) / 2 - 2;
                let radius = px(5);
                SetDCBrushColor(
                    dc,
                    if selected == self.dark {
                        self.line
                    } else {
                        self.muted
                    },
                );
                RoundRect(
                    dc,
                    x - radius,
                    y - radius,
                    x + radius,
                    y + radius,
                    px(8),
                    px(8),
                );
            }
            SetBkMode(dc, TRANSPARENT as i32);
            let glyph = if checked { 0xe73e } else { row.glyph };
            if glyph != 0 {
                let mut icon = RECT {
                    left: r.left + px(12),
                    right: r.left + px(36),
                    ..r
                };
                SelectObject(dc, self.icons);
                SetTextColor(
                    dc,
                    if selected || checked {
                        self.accent
                    } else {
                        self.muted
                    },
                );
                DrawTextW(
                    dc,
                    &glyph,
                    1,
                    &mut icon,
                    DT_SINGLELINE | DT_CENTER | DT_VCENTER,
                );
            }
            SelectObject(dc, self.text);
            SetTextColor(dc, color);
            r.left += px(44);
            r.right -= px(if row.id == 3 { 28 } else { 12 });
            DrawTextW(
                dc,
                row.title.as_ptr(),
                -1,
                &mut r,
                DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX,
            );
            RestoreDC(dc, saved);
        }
    }
}

impl Drop for Menu {
    fn drop(&mut self) {
        unsafe {
            DeleteObject(self.text);
            DeleteObject(self.icons);
            DeleteObject(self.background);
        }
    }
}

// SAFETY: the owner window passes the original lParam for these two messages.
pub(super) unsafe fn handle(msg: u32, param: isize) -> bool {
    ACTIVE.with_borrow(|active| {
        let Some(menu) = active else {
            return false;
        };
        let lookup = |data: usize| menu.items.get(data.wrapping_sub(1));
        match msg {
            WM_MEASUREITEM => {
                let item = unsafe { &mut *(param as *mut MEASUREITEMSTRUCT) };
                if item.CtlType != ODT_MENU {
                    return false;
                }
                let Some(row) = lookup(item.itemData) else {
                    return false;
                };
                item.itemWidth = menu.px(if row.id >= NODE_BASE { 184 } else { 148 }) as u32;
                item.itemHeight = menu.px(if row.id == 6 { 46 } else { 38 }) as u32;
            }
            WM_DRAWITEM => {
                let item = unsafe { &*(param as *const DRAWITEMSTRUCT) };
                if item.CtlType != ODT_MENU {
                    return false;
                }
                let Some(row) = lookup(item.itemData) else {
                    return false;
                };
                menu.draw(row, item);
            }
            _ => return false,
        }
        true
    })
}

pub(super) fn popup(hwnd: HWND, w: &Desktop, enabled: bool, peers: &[Peer], current: usize) -> u32 {
    unsafe {
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt) == 0 {
            return 0;
        }
        let monitor = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let (mut x, mut y) = (0, 0);
        if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y) != 0 {
            x = GetDpiForWindow(hwnd);
        }
        let mut style = Menu::new(w, x.max(96) as i32);
        let menu = style.build(enabled, w.get_login(), peers, current);
        if menu.is_null() {
            return 0;
        }
        SetForegroundWindow(hwnd);
        ACTIVE.set(Some(style));
        let id = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY | TPM_NOANIMATION,
            pt.x,
            pt.y,
            0,
            hwnd,
            null_mut(),
        );
        DestroyMenu(menu);
        ACTIVE.set(None);
        PostMessageW(hwnd, WM_NULL, 0, 0);
        id as u32
    }
}
