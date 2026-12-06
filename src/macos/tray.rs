use std::ffi::CString;

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use crate::ui::app::{MENU_AUTOSTART, MENU_OPEN, MENU_QUIT};
use crate::view::Level;

pub enum TrayEvent {
    Open,
    Menu(u32),
}

static AVAILABLE: AtomicBool = AtomicBool::new(false);
const ICON_SIZE: u32 = 36;

unsafe extern "C" {
    fn pw_menu_init(
        view: *mut libc::c_void,
        pixels: *const u8,
        size: u32,
        checked: bool,
        callback: extern "C" fn(u32),
        open: u32,
        autostart: u32,
        quit: u32,
    ) -> bool;
    fn pw_menu_update(text: *const libc::c_char, pixels: *const u8, size: u32);
    fn pw_menu_autostart(checked: bool);
}

extern "C" fn menu_action(id: u32) {
    crate::post_event(TrayEvent::Menu(id));
}

pub fn init(cc: &eframe::CreationContext<'_>) -> bool {
    let Ok(RawWindowHandle::AppKit(window)) = cc.window_handle().map(|w| w.as_raw()) else {
        return false;
    };
    let icon = crate::icon_draw::draw_icon(ICON_SIZE, crate::status_color(None));
    let ok = unsafe {
        pw_menu_init(
            window.ns_view.as_ptr(),
            icon.as_ptr(),
            ICON_SIZE,
            crate::winutil::autostart_enabled(),
            menu_action,
            MENU_OPEN,
            MENU_AUTOSTART,
            MENU_QUIT,
        )
    };
    AVAILABLE.store(ok, Relaxed);
    if !ok {
        crate::log_error("couldn't create the macOS menu bar item");
    }
    ok
}

pub fn available() -> bool {
    AVAILABLE.load(Relaxed)
}

pub fn update(text: &str, level: Option<Level>) {
    if let Ok(text) = CString::new(text) {
        let icon =
            level.map(|l| crate::icon_draw::draw_icon(ICON_SIZE, crate::status_color(Some(l))));
        let pixels = icon.as_ref().map_or(std::ptr::null(), |v| v.as_ptr());
        unsafe { pw_menu_update(text.as_ptr(), pixels, ICON_SIZE) };
    }
}

pub fn update_autostart() {
    unsafe { pw_menu_autostart(crate::winutil::autostart_enabled()) };
}
