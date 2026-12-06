use std::ffi::{CStr, CString};
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

fn home() -> PathBuf {
    std::env::home_dir().unwrap_or_else(std::env::temp_dir)
}

pub fn default_data_dir() -> PathBuf {
    home().join("Library/Application Support/PingWatch")
}

pub fn cache_dir() -> PathBuf {
    home().join("Library/Caches/PingWatch")
}

pub fn wait_for_pid(pid: u32) {
    let Ok(pid) = i32::try_from(pid) else { return };
    if pid <= 1 {
        return;
    }
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline && unsafe { libc::kill(pid, 0) } == 0 {
        std::thread::sleep(Duration::from_millis(50));
    }
}

pub fn trim_memory() {}

unsafe extern "C" {
    fn pw_ask(text: *const libc::c_char) -> bool;
    fn pw_activate();
    fn pw_hide_after_first_frame();
    fn pw_notify(title: *const libc::c_char, text: *const libc::c_char);
}

pub fn ask(_: isize, text: &str) -> bool {
    CString::new(text).is_ok_and(|s| unsafe { pw_ask(s.as_ptr()) })
}

pub fn activate() {
    unsafe { pw_activate() };
}

pub fn hide_after_first_frame() {
    unsafe { pw_hide_after_first_frame() };
}

pub fn notify(title: &str, text: &str) {
    if let (Ok(title), Ok(text)) = (CString::new(title), CString::new(text)) {
        unsafe { pw_notify(title.as_ptr(), text.as_ptr()) };
    }
}

fn agent() -> PathBuf {
    home().join("Library/LaunchAgents/com.justsad42.pingwatch.plist")
}

pub fn autostart_enabled() -> bool {
    agent().is_file()
}

fn push_argument(xml: &mut String, arg: &str) {
    xml.push_str("    <string>");
    xml.push_str(
        &arg.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;"),
    );
    xml.push_str("</string>\n");
}

pub fn set_autostart(on: bool, data: &Path, custom: bool) -> Result<(), String> {
    let path = agent();
    if !on {
        return match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.to_string()),
        };
    }

    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut xml = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\"><dict>\n\
         <key>Label</key><string>com.justsad42.pingwatch</string>\n\
         <key>RunAtLoad</key><true/>\n\
         <key>LimitLoadToSessionType</key><string>Aqua</string>\n\
         <key>ProgramArguments</key><array>\n",
    );
    push_argument(
        &mut xml,
        exe.to_str().ok_or("The app path is not valid UTF-8.")?,
    );
    push_argument(&mut xml, "--background");
    if custom {
        push_argument(&mut xml, "--data");
        push_argument(
            &mut xml,
            data.to_str().ok_or("The data path is not valid UTF-8.")?,
        );
    }
    xml.push_str("</array></dict></plist>\n");
    let dir = path.parent().expect("launch agent directory");
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let temp = path.with_extension(format!("{}.tmp", std::process::id()));
    std::fs::write(&temp, xml)
        .and_then(|()| std::fs::rename(&temp, &path))
        .map_err(|e| e.to_string())
}

fn route_to(destination: &str) -> Option<String> {
    let result = Command::new("/sbin/route")
        .args(["-n", "get", destination])
        .output()
        .ok()?;
    result
        .status
        .success()
        .then(|| String::from_utf8_lossy(&result.stdout).into_owned())
}

fn route_field<'a>(route: &'a str, field: &str) -> Option<&'a str> {
    route
        .lines()
        .find_map(|l| l.trim().strip_prefix(field).map(str::trim))
}

pub fn default_gateway() -> Option<Ipv4Addr> {
    route_field(&route_to("default")?, "gateway:")?.parse().ok()
}

// Use the tunnel's local address to distinguish Tailscale from other utun interfaces.
pub fn exit_in_the_way() -> Option<bool> {
    let route = route_to("8.8.8.8")?;
    let interface = route_field(&route, "interface:")?;
    if !interface.starts_with("utun") && !interface.starts_with("tailscale") {
        return Some(false);
    }

    let mut first = std::ptr::null_mut();
    if unsafe { libc::getifaddrs(&mut first) } != 0 {
        return None;
    }
    let mut cursor = first;
    let mut tailscale = false;
    unsafe {
        while let Some(row) = cursor.as_ref() {
            cursor = row.ifa_next;
            if row.ifa_addr.is_null()
                || CStr::from_ptr(row.ifa_name).to_bytes() != interface.as_bytes()
            {
                continue;
            }
            if i32::from((*row.ifa_addr).sa_family) == libc::AF_INET {
                let ip = (*row.ifa_addr.cast::<libc::sockaddr_in>())
                    .sin_addr
                    .s_addr
                    .to_ne_bytes();
                tailscale |= ip[0] == 100 && (64..=127).contains(&ip[1]);
            } else if i32::from((*row.ifa_addr).sa_family) == libc::AF_INET6 {
                let ip = (*row.ifa_addr.cast::<libc::sockaddr_in6>())
                    .sin6_addr
                    .s6_addr;
                tailscale |= ip[..6] == [0xfd, 0x7a, 0x11, 0x5c, 0xa1, 0xe0];
            }
        }
        libc::freeifaddrs(first);
    }
    Some(tailscale)
}
