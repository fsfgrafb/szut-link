// Loaded only in the short-lived QR child. No browser dependency in the main process.
use super::*;
use libloading::Library;
use std::ffi::c_int;
#[repr(C)]
struct List {
    data: Ptr,
    next: *mut List,
    prev: *mut List,
}
type Callback = extern "C" fn(Ptr, Ptr, Ptr);
struct Browser {
    view: Ptr,
    manager: Ptr,
    load: unsafe extern "C" fn(Ptr, Str),
    run: unsafe extern "C" fn(Ptr, Str, Ptr, Ptr, Ptr),
    cookies: unsafe extern "C" fn(Ptr, Str, Ptr, Callback, Ptr),
    finish: unsafe extern "C" fn(Ptr, Ptr, *mut Ptr) -> *mut List,
    name: unsafe extern "C" fn(Ptr) -> Str,
    value: unsafe extern "C" fn(Ptr) -> Str,
    uri: unsafe extern "C" fn(Ptr) -> Str,
}
extern "C" fn loaded(_: Ptr, state: c_int, data: Ptr) {
    // SAFETY: signal data is the boxed Browser, kept alive for this process.
    unsafe {
        let b = &*(data as *const Browser);
        if state == 3 && CStr::from_ptr((b.uri)(b.view)).to_bytes() == crate::LOGIN_URL.as_bytes() {
            (b.run)(
                b.view,
                c"document.getElementById('wxFrame')?.click()".as_ptr(),
                null_mut(),
                null_mut(),
                null_mut(),
            );
        }
    }
}
extern "C" fn ready(manager: Ptr, result: Ptr, data: Ptr) {
    // Only return the one scoped cookie to the parent via its private pipe.
    unsafe {
        let b = &*(data as *const Browser);
        let mut item = (b.finish)(manager, result, null_mut());
        while !item.is_null() {
            let cookie = (*item).data;
            if CStr::from_ptr((b.name)(cookie)).to_bytes() == crate::TICKET.as_bytes() {
                println!(
                    "{}={}",
                    crate::TICKET,
                    CStr::from_ptr((b.value)(cookie)).to_string_lossy()
                );
                std::process::exit(0)
            }
            item = (*item).next;
        }
        std::process::exit(1)
    }
}
extern "C" fn confirm(_: Ptr, data: Ptr) {
    unsafe {
        let b = &*(data as *const Browser);
        (b.cookies)(
            b.manager,
            c"https://webvpn.szut.edu.cn/".as_ptr(),
            null_mut(),
            ready,
            data,
        );
    }
}
pub fn wechat() -> Result<()> {
    let w = window()?;
    // SAFETY: ABI of WebKitGTK 4.1 (GTK 3, libsoup 3). This helper exits
    // with the window so callbacks and libraries share the process lifetime.
    unsafe {
        let lib = Library::new("libwebkit2gtk-4.1.so.0")?;
        let ctx = lib.get::<unsafe extern "C" fn() -> Ptr>(b"webkit_web_context_new_ephemeral")?();
        let view =
            lib.get::<unsafe extern "C" fn(Ptr) -> Ptr>(b"webkit_web_view_new_with_context")?(ctx);
        let manager = lib
            .get::<unsafe extern "C" fn(Ptr) -> Ptr>(b"webkit_web_context_get_cookie_manager")?(
            ctx,
        );
        let browser = Box::new(Browser {
            view,
            manager,
            load: *lib.get(b"webkit_web_view_load_uri")?,
            run: *lib.get(b"webkit_web_view_run_javascript")?,
            cookies: *lib.get(b"webkit_cookie_manager_get_cookies")?,
            finish: *lib.get(b"webkit_cookie_manager_get_cookies_finish")?,
            name: *lib.get(b"soup_cookie_get_name")?,
            value: *lib.get(b"soup_cookie_get_value")?,
            uri: *lib.get(b"webkit_web_view_get_uri")?,
        });
        let data = Box::into_raw(browser);
        gtk_window_set_default_size(w, 960, 760);
        let layout = lib.get::<unsafe extern "C" fn(i32, i32) -> Ptr>(b"gtk_box_new")?(1, 4);
        gtk_container_add(w, layout);
        let pack =
            lib.get::<unsafe extern "C" fn(Ptr, Ptr, i32, i32, u32)>(b"gtk_box_pack_start")?;
        pack(layout, view, 1, 1, 0);
        let button = gtk_button_new_with_label(c"已扫码登录，验证会话".as_ptr());
        pack(layout, button, 0, 0, 4);
        g_signal_connect_data(
            button,
            c"clicked".as_ptr(),
            confirm as *const (),
            data.cast(),
            null_mut(),
            0,
        );
        g_signal_connect_data(
            view,
            c"load-changed".as_ptr(),
            loaded as *const (),
            data.cast(),
            null_mut(),
            0,
        );
        if std::env::args().nth(1).as_deref() == Some("--smoke-webkit") {
            println!("WebKitGTK initialized");
            std::process::exit(0)
        }
        ((*data).load)(view, c(crate::LOGIN_URL).as_ptr());
        gtk_widget_show_all(w);
        while EVENT.take() != Some(EXIT) {
            gtk_main_iteration_do(1);
        }
        std::process::exit(1)
    }
}
