//! Small Windows helpers: strings, start with Windows, memory trimming, message boxes.

use std::path::{Path, PathBuf};

use windows::core::PCWSTR;
use windows::Win32::Foundation::HWND;
use windows::Win32::NetworkManagement::IpHelper::{GetBestInterface, GetIfEntry2, MIB_IF_ROW2};
use windows::Win32::System::ProcessStatus::EmptyWorkingSet;
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, IDYES, MB_ICONQUESTION, MB_YESNO, MESSAGEBOX_STYLE};
use winreg::enums::{HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE};
use winreg::RegKey;

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Hand unused memory back to Windows (after hiding the window or loading history).
pub fn trim_memory() {
    unsafe {
        let _ = EmptyWorkingSet(GetCurrentProcess());
    }
}

pub fn ask(hwnd: isize, text: &str) -> bool {
    let t = wide(text);
    let c = wide("PingWatch");
    unsafe { MessageBoxW(Some(HWND(hwnd as *mut _)), PCWSTR(t.as_ptr()), PCWSTR(c.as_ptr()), MB_YESNO | MB_ICONQUESTION | MESSAGEBOX_STYLE(0x00010000)) == IDYES }
}

// ---------------------------------------------------------------- Tailscale exit node

/// Does internet traffic leave through the Tailscale adapter (an exit node is in use)?
/// None when there is no route at all (offline), so the last answer should stand.
pub fn via_exit_node() -> Option<bool> {
    let mut index = 0u32;
    if unsafe { GetBestInterface(u32::from_ne_bytes([8, 8, 8, 8]), &mut index) } != 0 {
        return None;
    }
    let mut row = MIB_IF_ROW2 { InterfaceIndex: index, ..Default::default() };
    unsafe { GetIfEntry2(&mut row) }.ok().ok()?;
    Some(String::from_utf16_lossy(&row.Description).starts_with("Tailscale"))
}

// ---------------------------------------------------------------- start with Windows

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_NAME: &str = "PingWatch";

/// The old Node version's startup script.
pub fn legacy_startup_file() -> PathBuf {
    PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join(r"Microsoft\Windows\Start Menu\Programs\Startup\PingWatch.vbs")
}

pub fn autostart_command(data_dir: &Path, custom_data: bool) -> String {
    let exe = std::env::current_exe().unwrap_or_default();
    let mut cmd = format!("\"{}\" --background", exe.display());
    if custom_data {
        cmd += &format!(" --data \"{}\"", data_dir.display());
    }
    cmd
}

/// Is the Run entry there and pointing at this exe?
pub fn autostart_enabled() -> bool {
    let exe = std::env::current_exe().unwrap_or_default();
    RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey_with_flags(RUN_KEY, KEY_READ)
        .and_then(|k| k.get_value::<String, _>(RUN_NAME))
        .map(|v| v.to_lowercase().contains(&exe.to_string_lossy().to_lowercase()))
        .unwrap_or(false)
}

/// Turn start-with-Windows on or off. Turning it on also retires the old Node startup script
/// (moved next to server.js as PingWatch.vbs.old-startup, so it can be put back).
pub fn set_autostart(on: bool, data_dir: &Path, custom_data: bool, legacy_backup_dir: &Path) -> Result<(), String> {
    let (key, _) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(RUN_KEY).map_err(|e| e.to_string())?;
    if on {
        key.set_value(RUN_NAME, &autostart_command(data_dir, custom_data)).map_err(|e| e.to_string())?;
        let legacy = legacy_startup_file();
        if legacy.exists() {
            let dst = legacy_backup_dir.join("PingWatch.vbs.old-startup");
            std::fs::copy(&legacy, &dst).map_err(|e| e.to_string())?;
            std::fs::remove_file(&legacy).map_err(|e| e.to_string())?;
        }
    } else {
        let k = RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(RUN_KEY, KEY_SET_VALUE).map_err(|e| e.to_string())?;
        let _ = k.delete_value(RUN_NAME);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    /// On a real PC: compare with `tailscale status`.
    #[test]
    #[ignore]
    fn prints_exit_node_state() {
        println!("via exit node: {:?}", super::via_exit_node());
    }
}
