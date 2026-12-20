use super::*;

pub(in crate::gui) fn exercise(w: &Desktop) {
    let peers: Vec<_> = (1..=40)
        .map(|i| Peer {
            label: format!("节点 {i}").into(),
            latency: 1,
        })
        .collect();
    // A synthetic monitor well outside the desktop, no cursor or focus changes.
    let work = RECT {
        left: -26000,
        right: -25000,
        top: -26000,
        bottom: -25300,
    };
    for dpi in [96, 120, 144] {
        let pt = POINT {
            x: work.right - 2,
            y: work.bottom - 2,
        };
        let mut menu = Menu::new(w, true, &peers, 0, dpi, pt, work).unwrap();
        menu.animate = true;
        let menu = Rc::new(menu);
        ACTIVE.set(Some(menu.clone()));
        assert!(menu.nodes.rect.right <= menu.main.rect.left);
        assert!(menu.nodes.rect.top >= work.top);
        assert!(menu.nodes.rect.bottom <= work.bottom);
        menu.toggle(false, true);
        menu.fade(100);
        assert_eq!(menu.main.alpha.get(), 100);
        menu.fade(200);
        assert_eq!(menu.main.alpha.get(), 255);
        for _ in 0..3 {
            menu.key(VK_DOWN);
        }
        assert_eq!(menu.main.selected.get(), SWITCH);
        menu.key(VK_RIGHT);
        menu.fade(255);
        assert_eq!(menu.nodes.selected.get(), 0);
        assert!(menu.nodes.open.get());
        if dpi == 120
            && let Some(out) = std::env::var_os("SZUT_SMOKE_PREVIEW")
        {
            let original = w.get_dark();
            for dark in [false, true] {
                w.invoke_apply_theme(dark);
                let preview = Menu::new(w, true, &peers[..3], 0, dpi, pt, work).unwrap();
                preview.main.select(SWITCH);
                preview.nodes.select(1);
                for sub in [false, true] {
                    let path = std::path::Path::new(&out).join(format!("menu-{dark}-{sub}.png"));
                    render(&preview, sub, &path);
                }
            }
            w.invoke_apply_theme(original);
        }
        menu.key(VK_END);
        assert_eq!(menu.nodes.selected.get(), 39);
        assert_eq!(menu.nodes.offset.get() + menu.nodes.capacity, 40);
        menu.key(VK_ESCAPE);
        menu.fade(130);
        assert!(!menu.nodes.open.get());
        assert_eq!(menu.nodes.alpha.get(), 125);
        menu.key(VK_RIGHT);
        menu.fade(255);
        menu.key(VK_DOWN);
        menu.key(VK_RETURN);
        menu.fade(255);
        assert_eq!(ACTION.swap(0, Ordering::AcqRel), NODE_BASE + 1);
        assert!(ACTIVE.with_borrow(Option::is_none));

        let mut click = Menu::new(w, false, &peers[..2], 0, dpi, pt, work).unwrap();
        click.animate = false;
        let click = Rc::new(click);
        ACTIVE.set(Some(click.clone()));
        click.toggle(false, true);
        let switch = POINT {
            x: click.main.rect.right - 2,
            y: click.main.rect.top + click.top(false, SWITCH) + 4,
        };
        click.point_at(WM_MOUSEMOVE, switch);
        assert!(!click.nodes.open.get());
        unsafe {
            SendMessageW(click.main.hwnd, WM_TIMER, 2, 0);
        }
        assert!(click.nodes.open.get());
        click.point_at(
            WM_LBUTTONUP,
            POINT {
                x: click.nodes.rect.left + 1,
                y: click.nodes.rect.top + click.top(true, 0) + 1,
            },
        );
        assert_eq!(ACTION.swap(0, Ordering::AcqRel), NODE_BASE);
        assert!(ACTIVE.with_borrow(Option::is_none));
    }
}

fn render(menu: &Menu, sub: bool, path: &std::path::Path) {
    let p = menu.panel(sub);
    let width = p.rect.right - p.rect.left;
    let height = p.rect.bottom - p.rect.top;
    unsafe {
        let dc = CreateCompatibleDC(null_mut());
        let bmp = CreateBitmap(width, height, 1, 32, null_mut());
        let saved = SelectObject(dc, bmp);
        let region = CreateRectRgn(0, 0, 0, 0);
        assert_ne!(GetWindowRgn(p.hwnd, region), 0);
        menu.paint(sub, dc);
        let mut image = tiny_skia::Pixmap::new(width as u32, height as u32).unwrap();
        for y in 0..height {
            for x in 0..width {
                if PtInRegion(region, x, y) != 0 {
                    let [r, g, b, _] = GetPixel(dc, x, y).to_le_bytes();
                    image.pixels_mut()[(y * width + x) as usize] =
                        tiny_skia::PremultipliedColorU8::from_rgba(r, g, b, 255).unwrap();
                }
            }
        }
        SelectObject(dc, saved);
        DeleteObject(bmp);
        DeleteObject(region);
        DeleteDC(dc);
        image.save_png(path).unwrap();
    }
}
