use super::*;
use anyhow::{Result, ensure};
use std::{
    ffi::{CStr, CString, c_char, c_void},
    ptr::null_mut,
};
type Ptr = *mut c_void;
type Str = *const c_char;
fn c(s: &str) -> CString {
    CString::new(s.replace('\0', "")).unwrap()
}

#[link(name = "gtk-3")]
unsafe extern "C" {
    fn gtk_init_check(argc: Ptr, argv: Ptr) -> i32;
    fn gtk_window_new(kind: i32) -> Ptr;
    fn gtk_window_set_title(window: Ptr, title: Str);
    fn gtk_window_set_resizable(window: Ptr, setting: i32);
    fn gtk_image_new_from_pixbuf(image: Ptr) -> Ptr;
    fn gtk_widget_hide(widget: Ptr);
    fn gtk_widget_show(widget: Ptr);
    fn gtk_widget_set_size_request(widget: Ptr, w: i32, h: i32);
    fn gtk_widget_set_sensitive(widget: Ptr, on: i32);
    fn gtk_widget_show_all(widget: Ptr);
    fn gtk_widget_destroy(widget: Ptr);
    fn gtk_fixed_new() -> Ptr;
    fn gtk_fixed_put(layout: Ptr, child: Ptr, x: i32, y: i32);
    fn gtk_container_add(parent: Ptr, child: Ptr);
    fn gtk_entry_new() -> Ptr;
    fn gtk_entry_get_text(entry: Ptr) -> Str;
    fn gtk_entry_set_text(entry: Ptr, s: Str);
    fn gtk_entry_set_width_chars(entry: Ptr, n: i32);
    fn gtk_entry_set_visibility(entry: Ptr, on: i32);
    fn gtk_button_new_with_label(text: Str) -> Ptr;
    fn gtk_button_set_label(widget: Ptr, s: Str);
    fn gtk_label_get_text(label: Ptr) -> Str;
    fn gtk_label_new(text: Str) -> Ptr;
    fn gtk_label_set_text(widget: Ptr, s: Str);
    fn gtk_label_set_xalign(widget: Ptr, x: f32);
    fn gtk_label_set_ellipsize(widget: Ptr, m: i32);
    fn gtk_label_set_line_wrap(widget: Ptr, on: i32);
    fn gtk_combo_box_text_new() -> Ptr;
    fn gtk_combo_box_text_remove_all(widget: Ptr);
    fn gtk_combo_box_text_append_text(widget: Ptr, name: Str);
    fn gtk_combo_box_set_active(widget: Ptr, i: i32);
    fn gtk_combo_box_get_active(widget: Ptr) -> i32;
    fn gtk_events_pending() -> i32;
    fn gtk_main_iteration_do(wait: i32) -> i32;
}
#[link(name = "gobject-2.0")]
unsafe extern "C" {
    fn g_object_unref(obj: Ptr);
    fn g_signal_connect_data(
        object: Ptr,
        signal: Str,
        callback: *const (),
        data: Ptr,
        notify: Ptr,
        flags: u32,
    ) -> u64;
}
extern "C" fn clicked(_: Ptr, id: Ptr) {
    EVENT.set(Some(id as usize));
}
extern "C" fn close(_: Ptr, _: Ptr, _: Ptr) -> i32 {
    EVENT.set(Some(EXIT));
    1
}
fn window() -> Result<Ptr> {
    // GTK owns child objects and copies the strings passed by these calls.
    unsafe {
        ensure!(
            gtk_init_check(null_mut(), null_mut()) != 0,
            "GTK display unavailable"
        );
        let w = gtk_window_new(0);
        gtk_window_set_title(w, c"szut-link".as_ptr());
        g_signal_connect_data(
            w,
            c"delete-event".as_ptr(),
            close as *const (),
            null_mut(),
            null_mut(),
            0,
        );
        Ok(w)
    }
}
#[link(name = "gdk_pixbuf-2.0")]
unsafe extern "C" {
    fn gdk_pixbuf_new(colorspace: i32, alpha: i32, bits: i32, w: i32, h: i32) -> Ptr;
    fn gdk_pixbuf_get_pixels(image: Ptr) -> *mut u8;
    fn gdk_pixbuf_get_rowstride(image: Ptr) -> i32;
}
pub struct Ui {
    panel: Ptr,
    qr: Cell<Ptr>,
    window: Ptr,
    controls: Vec<Ptr>,
}
impl Ui {
    pub fn new() -> Result<Self> {
        let window = window()?;
        unsafe {
            gtk_window_set_resizable(window, 0);
            let panel = gtk_fixed_new();
            gtk_widget_set_size_request(panel, WIDTH, HEIGHT);
            gtk_container_add(window, panel);
            let mut controls = vec![];
            for (i, (kind, text, x, y, w, h)) in ITEMS.iter().enumerate() {
                let text = c(text);
                let widget = match kind {
                    Button => gtk_button_new_with_label(text.as_ptr()),
                    Field => {
                        let e = gtk_entry_new();
                        gtk_entry_set_width_chars(e, 4);
                        e
                    }
                    Combo => gtk_combo_box_text_new(),
                    Label => {
                        let label = gtk_label_new(text.as_ptr());
                        gtk_label_set_xalign(label, 0.);
                        gtk_label_set_ellipsize(label, 3);
                        if i == NOTICE {
                            gtk_label_set_line_wrap(label, 1);
                        }
                        label
                    }
                };
                if matches!(kind, Button | Combo) {
                    let signal = if i == PICK { c"changed" } else { c"clicked" };
                    g_signal_connect_data(
                        widget,
                        signal.as_ptr(),
                        clicked as *const (),
                        i as Ptr,
                        null_mut(),
                        0,
                    );
                }
                gtk_widget_set_size_request(widget, *w, *h);
                gtk_fixed_put(panel, widget, *x, *y);
                controls.push(widget);
            }
            gtk_widget_show_all(window);
            Ok(Self {
                window,
                controls,
                panel,
                qr: Cell::new(null_mut()),
            })
        }
    }
    pub fn hide_code(&self) {
        let image = self.qr.replace(null_mut());
        if !image.is_null() {
            unsafe {
                gtk_widget_destroy(image);
                for &w in &self.controls[PICK..=PROMPT] {
                    gtk_widget_show(w);
                }
            }
        }
    }
    pub fn show_code(&self, side: usize, bits: &[u8]) -> Result<()> {
        self.hide_code();
        let (width, pixels) = raster(side, bits, 294);
        let w = width as i32;
        // SAFETY: the new RGBA pixbuf owns width rows, including row padding.
        unsafe {
            let pix = gdk_pixbuf_new(0, 1, 8, w, w);
            ensure!(!pix.is_null(), "无法创建二维码");
            let dst = gdk_pixbuf_get_pixels(pix);
            let stride = gdk_pixbuf_get_rowstride(pix) as usize;
            for y in 0..width {
                std::ptr::copy_nonoverlapping(
                    pixels.as_ptr().add(y * width).cast::<u8>(),
                    dst.add(y * stride),
                    width * 4,
                );
            }
            let image = gtk_image_new_from_pixbuf(pix);
            g_object_unref(pix);
            for &widget in &self.controls[PICK..=PROMPT] {
                gtk_widget_hide(widget);
            }
            gtk_fixed_put(self.panel, image, (WIDTH - w) / 2, 48 + (294 - w) / 2);
            gtk_widget_show(image);
            self.qr.set(image);
        }
        Ok(())
    }
    pub fn event(&self, idle: bool) -> Option<usize> {
        unsafe {
            while EVENT.get().is_none() && (idle || gtk_events_pending() != 0) {
                gtk_main_iteration_do(idle.into());
            }
        }
        EVENT.take()
    }
    pub fn set(&self, i: usize, s: &str) {
        let t = c(s);
        unsafe {
            match ITEMS[i].0 {
                Field => gtk_entry_set_text(self.controls[i], t.as_ptr()),
                Button => gtk_button_set_label(self.controls[i], t.as_ptr()),
                Label => gtk_label_set_text(self.controls[i], t.as_ptr()),
                Combo => unreachable!(),
            }
        }
    }
    pub fn get(&self, i: usize) -> String {
        assert!(matches!(ITEMS[i].0, Field | Label));
        unsafe {
            CStr::from_ptr(if matches!(ITEMS[i].0, Label) {
                gtk_label_get_text(self.controls[i])
            } else {
                gtk_entry_get_text(self.controls[i])
            })
            .to_string_lossy()
            .into_owned()
        }
    }
    pub fn mask(&self, on: bool) {
        unsafe { gtk_entry_set_visibility(self.controls[INPUT], (!on).into()) }
    }
    pub fn enable(&self, i: usize, on: bool) {
        unsafe { gtk_widget_set_sensitive(self.controls[i], on.into()) }
    }
    pub fn list(&self, names: impl Iterator<Item = String>, selected: usize) {
        let h = self.controls[PICK];
        unsafe {
            gtk_combo_box_text_remove_all(h);
            for name in names {
                gtk_combo_box_text_append_text(h, c(&name).as_ptr());
            }
            gtk_combo_box_set_active(h, selected as _);
        }
        EVENT.take();
    }
    pub fn selected(&self) -> usize {
        unsafe { gtk_combo_box_get_active(self.controls[PICK]) as usize }
    }
}
impl Drop for Ui {
    fn drop(&mut self) {
        unsafe {
            gtk_widget_destroy(self.window);
        }
    }
}
