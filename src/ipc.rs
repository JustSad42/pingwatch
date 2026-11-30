//! Single instance. The first process owns a named pipe; later launches send "show" to it and exit.

use std::time::Duration;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, ERROR_NO_DATA, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, GENERIC_WRITE, HANDLE};
use windows::Win32::Storage::FileSystem::{CreateFileW, ReadFile, WriteFile, FILE_FLAGS_AND_ATTRIBUTES, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_SHARE_NONE, OPEN_EXISTING, PIPE_ACCESS_INBOUND};
use windows::Win32::System::Pipes::{ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, WaitNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT};
use windows::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, ASFW_ANY};

use crate::winutil::wide;

pub struct Listener(HANDLE);
unsafe impl Send for Listener {}

impl Listener {
    fn handle(&self) -> HANDLE {
        self.0
    }
}

fn address(channel: &str) -> Vec<u16> {
    wide(&format!(r"\\.\pipe\PingWatchRS-{channel}"))
}

/// Tell a running instance something. Returns false if none is running.
pub fn send(channel: &str, msg: &str) -> bool {
    let name = address(channel);
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY); // so it may bring its window to the front
    }
    for _ in 0..20 {
        let h = unsafe { CreateFileW(PCWSTR(name.as_ptr()), GENERIC_WRITE.0, FILE_SHARE_NONE, None, OPEN_EXISTING, FILE_FLAGS_AND_ATTRIBUTES(0), None) };
        match h {
            Ok(h) => {
                let mut written = 0u32;
                let ok = unsafe { WriteFile(h, Some(msg.as_bytes()), Some(&mut written), None) }.is_ok();
                unsafe {
                    let _ = CloseHandle(h);
                }
                return ok;
            }
            Err(e) if e.code() == ERROR_PIPE_BUSY.to_hresult() => unsafe {
                let _ = WaitNamedPipeW(PCWSTR(name.as_ptr()), 2000);
            },
            Err(_) => return false,
        }
    }
    false
}

fn create(channel: &str) -> Option<HANDLE> {
    let name = address(channel);
    let h = unsafe {
        CreateNamedPipeW(
            PCWSTR(name.as_ptr()),
            PIPE_ACCESS_INBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            0,
            4096,
            0,
            None,
        )
    };
    (!h.is_invalid()).then_some(h)
}

/// Become the running instance, or hand `msg` to the one that already is (then returns None).
pub fn claim(channel: &str, msg: &str) -> Option<Listener> {
    for _ in 0..50 {
        if send(channel, msg) {
            return None;
        }
        if let Some(h) = create(channel) {
            return Some(Listener(h));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    None
}

/// Receive messages from later launches, on a background thread.
pub fn serve(listener: Listener, on_msg: impl Fn(String) + Send + 'static) {
    std::thread::Builder::new()
        .name("ipc".into())
        .stack_size(64 << 10)
        .spawn(move || {
            let h = listener.handle();
            loop {
                let connected = match unsafe { ConnectNamedPipe(h, None) } {
                    Ok(()) => true,
                    Err(e) => e.code() == ERROR_PIPE_CONNECTED.to_hresult() || e.code() == ERROR_NO_DATA.to_hresult(),
                };
                if connected {
                    let mut data = vec![];
                    let mut buf = [0u8; 1024];
                    loop {
                        let mut n = 0u32;
                        if unsafe { ReadFile(h, Some(&mut buf), Some(&mut n), None) }.is_err() || n == 0 {
                            break;
                        }
                        data.extend_from_slice(&buf[..n as usize]);
                    }
                    on_msg(String::from_utf8_lossy(&data).into_owned());
                } else {
                    std::thread::sleep(Duration::from_millis(50));
                }
                unsafe {
                    let _ = DisconnectNamedPipe(h);
                }
            }
        })
        .ok();
}
