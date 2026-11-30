//! Tray icon with a menu, on a small hidden window of the main thread. Its messages are pumped by our own
//! loop while no window exists (started with --background), and by the window's event loop after that.

use std::sync::{Mutex, OnceLock};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{CreateBitmap, CreateDIBSection, DeleteObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HGDIOBJ};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION,
    NIN_BALLOONUSERCLICK, NIN_SELECT, NOTIFYICONDATAW, NOTIFYICON_VERSION_4,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::winutil::wide;

pub const WM_TRAY: u32 = WM_APP + 1;
/// Posted by the single-instance listener: another launch wants the window shown.
pub const WM_SHOW_APP: u32 = WM_APP + 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayEvent {
    Open,
    Menu(u32),
}

#[derive(Clone)]
pub struct MenuItem {
    pub id: u32,
    pub label: String,
    pub checked: bool,
    pub separator_before: bool,
}

type Handler = Box<dyn Fn(TrayEvent) + Send + Sync>;
static HANDLER: OnceLock<Handler> = OnceLock::new();
static MENU: Mutex<Vec<MenuItem>> = Mutex::new(Vec::new());
static TASKBAR_CREATED: OnceLock<u32> = OnceLock::new();
/// What the icon shows (to re-add it after Explorer restarts): hwnd, tooltip, icon handle.
static ICON_DATA: Mutex<Option<(isize, String, isize)>> = Mutex::new(None);

#[derive(Clone, Copy)]
pub struct Tray {
    hwnd: isize,
}

unsafe impl Send for Tray {}
unsafe impl Sync for Tray {}

fn copy_into(dst: &mut [u16], s: &str) {
    let w: Vec<u16> = s.encode_utf16().take(dst.len() - 1).collect();
    dst[..w.len()].copy_from_slice(&w);
    dst[w.len()] = 0;
}

/// An icon from RGBA pixels.
pub fn make_icon(rgba: &[u8], size: u32) -> HICON {
    unsafe {
        let bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size as i32,
                biHeight: -(size as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let Ok(color) = CreateDIBSection(None, &bi, DIB_RGB_COLORS, &mut bits, None, 0) else {
            return HICON::default();
        };
        let dst = std::slice::from_raw_parts_mut(bits as *mut u8, (size * size * 4) as usize);
        for i in 0..(size * size) as usize {
            let a = rgba[i * 4 + 3] as u32;
            // premultiplied BGRA
            dst[i * 4] = (rgba[i * 4 + 2] as u32 * a / 255) as u8;
            dst[i * 4 + 1] = (rgba[i * 4 + 1] as u32 * a / 255) as u8;
            dst[i * 4 + 2] = (rgba[i * 4] as u32 * a / 255) as u8;
            dst[i * 4 + 3] = a as u8;
        }
        let mask = CreateBitmap(size as i32, size as i32, 1, 1, None);
        let info = ICONINFO { fIcon: true.into(), xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color };
        let icon = CreateIconIndirect(&info).unwrap_or_default();
        let _ = DeleteObject(HGDIOBJ(color.0));
        let _ = DeleteObject(HGDIOBJ(mask.0));
        icon
    }
}

fn base_data(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW { cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32, hWnd: hwnd, uID: 1, ..Default::default() }
}

fn add_icon(hwnd: HWND, tip: &str, icon: HICON) {
    let mut d = base_data(hwnd);
    d.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
    d.uCallbackMessage = WM_TRAY;
    d.hIcon = icon;
    copy_into(&mut d.szTip, tip);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_ADD, &d);
        d.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        let _ = Shell_NotifyIconW(NIM_SETVERSION, &d);
    }
}

fn emit(e: TrayEvent) {
    if let Some(h) = HANDLER.get() {
        h(e);
    }
}

fn show_menu(hwnd: HWND) {
    let items = MENU.lock().map(|m| m.clone()).unwrap_or_default();
    if items.is_empty() {
        return;
    }
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        for it in &items {
            if it.separator_before {
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            }
            let label = wide(&it.label);
            let flags = MF_STRING | if it.checked { MF_CHECKED } else { MF_UNCHECKED };
            let _ = AppendMenuW(menu, flags, it.id as usize, PCWSTR(label.as_ptr()));
        }
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN, pt.x, pt.y, Some(0), hwnd, None);
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        if cmd.0 != 0 {
            emit(TrayEvent::Menu(cmd.0 as u32));
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_TRAY {
        let event = (lp.0 & 0xFFFF) as u32;
        match event {
            x if x == WM_LBUTTONUP || x == NIN_SELECT || x == WM_LBUTTONDBLCLK || x == NIN_BALLOONUSERCLICK => emit(TrayEvent::Open),
            x if x == WM_CONTEXTMENU || x == WM_RBUTTONUP => show_menu(hwnd),
            _ => {}
        }
        return LRESULT(0);
    }
    if msg == WM_SHOW_APP {
        emit(TrayEvent::Open);
        return LRESULT(0);
    }
    if Some(&msg) == TASKBAR_CREATED.get() {
        if let Ok(g) = ICON_DATA.lock() {
            if let Some((h, tip, icon)) = g.as_ref() {
                add_icon(HWND(*h as *mut _), tip, HICON(*icon as *mut _));
            }
        }
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

impl Tray {
    /// Create the hidden window and the tray icon. Call on the main thread.
    pub fn new(tooltip: &str, icon: HICON, on_event: impl Fn(TrayEvent) + Send + Sync + 'static) -> Option<Tray> {
        let _ = HANDLER.set(Box::new(on_event));
        unsafe {
            let module = GetModuleHandleW(None).ok()?;
            let class = wide("PingWatchTrayWindow");
            let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: module.into(), lpszClassName: PCWSTR(class.as_ptr()), ..Default::default() };
            RegisterClassW(&wc);
            let title = wide("PingWatch tray");
            let hwnd = CreateWindowExW(WINDOW_EX_STYLE(0), PCWSTR(class.as_ptr()), PCWSTR(title.as_ptr()), WS_OVERLAPPED, 0, 0, 0, 0, None, None, Some(module.into()), None).ok()?;
            let tb = wide("TaskbarCreated");
            let _ = TASKBAR_CREATED.set(RegisterWindowMessageW(PCWSTR(tb.as_ptr())));
            add_icon(hwnd, tooltip, icon);
            if let Ok(mut g) = ICON_DATA.lock() {
                *g = Some((hwnd.0 as isize, tooltip.to_string(), icon.0 as isize));
            }
            Some(Tray { hwnd: hwnd.0 as isize })
        }
    }

    fn h(&self) -> HWND {
        HWND(self.hwnd as *mut _)
    }

    pub fn hwnd(&self) -> isize {
        self.hwnd
    }

    /// Change the tooltip and/or icon (any thread).
    pub fn update(&self, tip: &str, icon: Option<HICON>) {
        let mut d = base_data(self.h());
        d.uFlags = NIF_TIP | NIF_SHOWTIP;
        copy_into(&mut d.szTip, tip);
        if let Some(i) = icon {
            d.uFlags |= NIF_ICON;
            d.hIcon = i;
        }
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &d);
        }
        if let Ok(mut g) = ICON_DATA.lock() {
            if let Some(x) = g.as_mut() {
                x.1 = tip.to_string();
                if let Some(i) = icon {
                    x.2 = i.0 as isize;
                }
            }
        }
    }

    /// A Windows notification from the tray icon.
    pub fn notify(&self, title: &str, text: &str) {
        let mut d = base_data(self.h());
        d.uFlags = NIF_INFO;
        copy_into(&mut d.szInfoTitle, title);
        copy_into(&mut d.szInfo, text);
        d.dwInfoFlags = NIIF_INFO;
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &d);
        }
    }

    pub fn set_menu(&self, items: Vec<MenuItem>) {
        if let Ok(mut m) = MENU.lock() {
            *m = items;
        }
    }

    pub fn remove_icon(&self) {
        let d = base_data(self.h());
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &d);
        }
        if let Ok(mut g) = ICON_DATA.lock() {
            *g = None;
        }
    }

    /// Ask the main thread to show the window (from any thread).
    pub fn post_show(&self) {
        unsafe {
            let _ = PostMessageW(Some(self.h()), WM_SHOW_APP, WPARAM(0), LPARAM(0));
        }
    }
}

/// Pump messages until PostQuitMessage (used before the window exists).
pub fn run_message_loop() {
    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
