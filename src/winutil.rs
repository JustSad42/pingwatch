//! Small Windows helpers: strings, start with Windows, memory trimming, message boxes.

use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows::core::PCWSTR;
use windows::Win32::Foundation::HWND;
use windows::Win32::NetworkManagement::IpHelper::{
    FreeMibTable, GetBestInterface, GetIfEntry2, GetPerAdapterInfo, GetUnicastIpAddressTable, IcmpCloseHandle, IcmpCreateFile, IcmpSendEcho2Ex, ICMP_ECHO_REPLY,
    IP_ADDR_STRING, IP_OPTION_INFORMATION, IP_PER_ADAPTER_INFO_W2KSP1, MIB_IF_ROW2, MIB_UNICASTIPADDRESS_TABLE,
};
use windows::Win32::Networking::WinSock::AF_INET;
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

// ---------------------------------------------------------------- past the exit node

/// The normal connection, while an exit node is on but this program may still use that adapter: a split tunnel
/// app (such as Waypoint) lets traffic from the adapter's own address through.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Direct {
    /// Pings and lookups leave from this address.
    pub source: Ipv4Addr,
    /// The adapter's DNS server: Tailscale's can't be reached from outside the tunnel.
    pub dns: Option<Ipv4Addr>,
}

const RECHECK: Duration = Duration::from_secs(5);
static DIRECT: Mutex<Option<(Instant, Option<Direct>)>> = Mutex::new(None);

/// None when no exit node is on, or when there is no way past it. Looked at again every few seconds.
pub fn direct_path() -> Option<Direct> {
    let mut seen = DIRECT.lock().unwrap_or_else(|e| e.into_inner());
    match *seen {
        Some((at, path)) if at.elapsed() < RECHECK => path,
        _ => {
            let path = find_direct();
            *seen = Some((Instant::now(), path));
            path
        }
    }
}

/// Look again next time: a ping over the direct path just went missing.
pub fn forget_direct() {
    *DIRECT.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Like `via_exit_node`, but false when pings can get past the exit node.
pub fn exit_in_the_way() -> Option<bool> {
    via_exit_node().map(|via| via && direct_path().is_none())
}

fn find_direct() -> Option<Direct> {
    if via_exit_node() != Some(true) {
        return None;
    }
    // The router is on the local network, so the route to it names the physical adapter.
    let router: Ipv4Addr = crate::config::hosts().get(crate::config::ROUTER)?.host.parse().ok()?;
    let mut index = 0u32;
    if unsafe { GetBestInterface(u32::from_ne_bytes(router.octets()), &mut index) } != 0 {
        return None;
    }
    let source = address_of(index)?;
    may_leave(source).then(|| Direct { source, dns: dns_of(index) })
}

fn address_of(index: u32) -> Option<Ipv4Addr> {
    let mut table: *mut MIB_UNICASTIPADDRESS_TABLE = std::ptr::null_mut();
    if unsafe { GetUnicastIpAddressTable(AF_INET, &mut table) }.is_err() || table.is_null() {
        return None;
    }
    unsafe {
        let first = std::ptr::addr_of!((*table).Table).cast::<windows::Win32::NetworkManagement::IpHelper::MIB_UNICASTIPADDRESS_ROW>();
        let rows = std::slice::from_raw_parts(first, (*table).NumEntries as usize);
        let found = rows.iter().find(|r| r.InterfaceIndex == index).map(|r| Ipv4Addr::from(r.Address.Ipv4.sin_addr.S_un.S_addr.to_ne_bytes()));
        FreeMibTable(table as *const _);
        found
    }
}

/// The first IPv4 address in one of Windows' linked lists of address texts.
///
/// # Safety
/// `list` is null or points at a list Windows filled in, still alive.
pub unsafe fn first_ipv4(mut list: *const IP_ADDR_STRING) -> Option<Ipv4Addr> {
    while !list.is_null() {
        let s = unsafe { &(*list).IpAddress.String };
        let len = s.iter().position(|&c| c == 0).unwrap_or(s.len());
        let text: String = s[..len].iter().map(|&c| c as u8 as char).collect();
        if let Ok(ip) = text.trim().parse::<Ipv4Addr>() {
            if !ip.is_unspecified() {
                return Some(ip);
            }
        }
        list = unsafe { (*list).Next };
    }
    None
}

fn dns_of(index: u32) -> Option<Ipv4Addr> {
    let mut len = 0u32;
    unsafe {
        let _ = GetPerAdapterInfo(index, None, &mut len);
        if len == 0 {
            return None;
        }
        let mut buf = vec![0u64; (len as usize).div_ceil(8)];
        let info = buf.as_mut_ptr() as *mut IP_PER_ADAPTER_INFO_W2KSP1;
        if GetPerAdapterInfo(index, Some(info), &mut len) != 0 {
            return None;
        }
        first_ipv4(std::ptr::addr_of!((*info).DnsServerList))
    }
}

const IP_SUCCESS: u32 = 0;
const IP_REQ_TIMED_OUT: u32 = 11010;
const IP_TTL_EXPIRED_TRANSIT: u32 = 11013;

/// A ping that left counts, answered or not. Anything else (Tailscale's block shows as "general failure")
/// means this program can't use that address.
pub fn left_the_pc(replies: u32, status: u32, error: u32) -> bool {
    if replies > 0 {
        matches!(status, IP_SUCCESS | IP_TTL_EXPIRED_TRANSIT | IP_REQ_TIMED_OUT)
    } else {
        error == IP_REQ_TIMED_OUT
    }
}

/// One ping from `source` that expires at the first hop, so the router answers at once.
fn may_leave(source: Ipv4Addr) -> bool {
    let data = [0u8; 32];
    let mut reply = [0u64; 64];
    let options = IP_OPTION_INFORMATION { Ttl: 1, ..Default::default() };
    let to = u32::from_ne_bytes([8, 8, 8, 8]);
    unsafe {
        let Ok(handle) = IcmpCreateFile() else { return false };
        let replies = IcmpSendEcho2Ex(
            handle,
            None,
            None,
            None,
            u32::from_ne_bytes(source.octets()),
            to,
            data.as_ptr() as *const _,
            data.len() as u16,
            Some(&options),
            reply.as_mut_ptr() as *mut _,
            std::mem::size_of_val(&reply) as u32,
            500,
        );
        let error = windows::Win32::Foundation::GetLastError().0;
        let status = (*(reply.as_ptr() as *const ICMP_ECHO_REPLY)).Status;
        let _ = IcmpCloseHandle(handle);
        left_the_pc(replies, status, error)
    }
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
    fn only_a_ping_that_left_counts_as_a_way_past() {
        use super::left_the_pc;
        assert!(left_the_pc(1, 0, 0) && left_the_pc(1, 11013, 0) && left_the_pc(0, 0, 11010));
        // general failure (blocked), access denied, no route
        assert!(!left_the_pc(0, 0, 11050) && !left_the_pc(1, 11050, 0) && !left_the_pc(0, 0, 5) && !left_the_pc(0, 0, 11003));
    }

    #[test]
    #[ignore]
    fn prints_exit_node_state() {
        println!("via exit node: {:?}", super::via_exit_node());
    }
}
