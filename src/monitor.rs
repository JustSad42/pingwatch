//! The measuring threads. All native Windows APIs, no child processes:
//! - pings and TTL-limited hop probes: ICMP helper API (IcmpSendEcho2), all from one thread
//! - traffic: interface counters (GetIfTable2) once a second
//! - Wi-Fi: WLAN API every 5 s
//! - DNS: a direct query to the system's DNS server every 10 s (bypasses the cache, like node's resolver did)

use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::core::GUID;
use windows::Win32::Foundation::{CloseHandle, GetLastError, SetLastError, ERROR_IO_PENDING, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT, WIN32_ERROR};
use windows::Win32::NetworkManagement::IpHelper::*;
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows::Win32::NetworkManagement::WiFi::*;
use windows::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForMultipleObjects};

use crate::config::*;
use crate::history::round1;
use crate::store::{now_ms, Shared, WifiInfo};

pub fn start(shared: Arc<Shared>) {
    let s = shared.clone();
    std::thread::Builder::new().name("ping".into()).stack_size(256 << 10).spawn(move || ping_loop(s)).ok();
    let s = shared.clone();
    std::thread::Builder::new().name("net".into()).stack_size(256 << 10).spawn(move || net_loop(s)).ok();
    let s = shared;
    std::thread::Builder::new().name("dns".into()).stack_size(256 << 10).spawn(move || dns_loop(s)).ok();
}

// ---------------------------------------------------------------- pings

const REPLY_SIZE: usize = 512;
const PAYLOAD: [u8; 32] = *b"abcdefghijklmnopqrstuvwabcdefghi"; // what ping.exe sends

struct Probe {
    h: usize,
    dest: u32,
    ttl: u8,
    icmp: HANDLE,
    event: HANDLE,
    reply: Box<[u8; REPLY_SIZE]>,
    in_flight: bool,
    /// The ping in flight was sent past an exit node.
    direct: bool,
    sent_at: Instant,
    sent_ms: i64,
    next: Instant,
}

fn ip_u32(s: &str) -> u32 {
    let ip: Ipv4Addr = s.parse().unwrap_or(Ipv4Addr::UNSPECIFIED);
    u32::from_ne_bytes(ip.octets())
}

fn ping_loop(shared: Arc<Shared>) {
    let mut probes: Vec<Probe> = vec![];
    for (h, host) in hosts().iter().enumerate() {
        let (Ok(icmp), Ok(event)) = (unsafe { IcmpCreateFile() }, unsafe { CreateEventW(None, true, false, None) }) else {
            crate::log_error("ping: couldn't create ICMP handle");
            continue;
        };
        // 0 = a host name, resolved by the DNS thread (see resolve_names)
        let dest = if host.ttl > 0 { ip_u32(&host.target) } else { ip_u32(&host.host) };
        probes.push(Probe {
            h,
            dest,
            ttl: host.ttl,
            icmp,
            event,
            reply: Box::new([0; REPLY_SIZE]),
            in_flight: false,
            direct: false,
            sent_at: Instant::now(),
            sent_ms: 0,
            next: Instant::now(),
        });
    }
    let interval = Duration::from_millis(INTERVAL_MS as u64);
    loop {
        if shared.quitting.load(Relaxed) {
            return;
        }
        check_exit_node(&shared);
        let paused = shared.lock().exit_node;
        let now = Instant::now();
        for p in probes.iter_mut() {
            if !p.in_flight && now >= p.next {
                if paused && hosts()[p.h].hop > 0 {
                    p.next = now + interval; // through an exit node a hop ping measures someone else's route
                } else {
                    send(&shared, p);
                }
            }
        }
        let mut handles = vec![];
        let mut which = vec![];
        let mut wait = Duration::from_millis(1000);
        let now = Instant::now();
        for (i, p) in probes.iter().enumerate() {
            if p.in_flight {
                handles.push(p.event);
                which.push(i);
                // safety net: ICMP gives up at 2 s by itself
                wait = wait.min((p.sent_at + Duration::from_millis(TIMEOUT_MS as u64 + 1500)).saturating_duration_since(now));
            } else {
                wait = wait.min(p.next.saturating_duration_since(now));
            }
        }
        if handles.is_empty() {
            std::thread::sleep(wait);
            continue;
        }
        let r = unsafe { WaitForMultipleObjects(&handles, false, wait.as_millis() as u32) };
        let at = Instant::now();
        check_exit_node(&shared); // before recording: a reply over the new path must meet the new baseline
        if r.0 >= WAIT_OBJECT_0.0 && r.0 < WAIT_OBJECT_0.0 + handles.len() as u32 {
            let p = &mut probes[which[(r.0 - WAIT_OBJECT_0.0) as usize]];
            complete(&shared, p, at);
        } else if r == WAIT_TIMEOUT {
            for p in probes.iter_mut() {
                if p.in_flight && at.duration_since(p.sent_at) > Duration::from_millis(TIMEOUT_MS as u64 + 1500) {
                    // never answered: count as lost and start over with a fresh handle
                    p.in_flight = false;
                    if !path_gone(&shared, p.direct) {
                        record(&shared, p, None);
                    }
                    unsafe {
                        let _ = IcmpCloseHandle(p.icmp);
                        if let Ok(h) = IcmpCreateFile() {
                            p.icmp = h;
                        }
                    }
                    p.next = (p.sent_at + interval).max(at);
                }
            }
        } else {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

/// After a lost ping that was sent past the exit node: true when that way has closed, so the loss says
/// nothing about the network and isn't recorded.
fn path_gone(shared: &Shared, direct: bool) -> bool {
    if !direct {
        return false;
    }
    crate::winutil::forget_direct();
    check_exit_node(shared);
    crate::winutil::direct_path().is_none()
}

fn check_exit_node(shared: &Shared) {
    if let Some(on) = crate::winutil::exit_in_the_way() {
        let mut st = shared.lock();
        shared.record_exit(&mut st, now_ms(), on, true);
    }
}

/// Record a probe's result, unless it is a hop ping while an exit node is in use.
fn record(shared: &Shared, p: &Probe, rtt: Option<f64>) {
    let mut st = shared.lock();
    if !(st.exit_node && hosts()[p.h].hop > 0) {
        shared.record_host(&mut st, p.h, p.sent_ms, rtt, true);
    }
}

fn send(shared: &Shared, p: &mut Probe) {
    let opts = IP_OPTION_INFORMATION { Ttl: if p.ttl > 0 { p.ttl } else { 128 }, ..Default::default() };
    unsafe {
        let _ = ResetEvent(p.event);
        SetLastError(WIN32_ERROR(0));
    }
    p.sent_at = Instant::now();
    p.sent_ms = now_ms();
    let dest = if p.dest != 0 { p.dest } else { shared.lock().resolved[p.h].map_or(0, |ip| u32::from_ne_bytes(ip.octets())) };
    if dest == 0 {
        // name doesn't resolve (yet): count as lost, like ping.exe would
        record(shared, p, None);
        p.next = p.sent_at + Duration::from_millis(INTERVAL_MS as u64);
        return;
    }
    let source = crate::winutil::direct_path().map(|d| u32::from_ne_bytes(d.source.octets()));
    p.direct = source.is_some();
    let r = unsafe {
        match source {
            Some(source) => IcmpSendEcho2Ex(
                p.icmp,
                Some(p.event),
                None,
                None,
                source,
                dest,
                PAYLOAD.as_ptr() as *const _,
                PAYLOAD.len() as u16,
                Some(&opts),
                p.reply.as_mut_ptr() as *mut _,
                REPLY_SIZE as u32,
                TIMEOUT_MS,
            ),
            None => IcmpSendEcho2(
                p.icmp,
                Some(p.event),
                None,
                None,
                dest,
                PAYLOAD.as_ptr() as *const _,
                PAYLOAD.len() as u16,
                Some(&opts),
                p.reply.as_mut_ptr() as *mut _,
                REPLY_SIZE as u32,
                TIMEOUT_MS,
            ),
        }
    };
    let err = unsafe { GetLastError() };
    if err == ERROR_IO_PENDING || r != 0 {
        p.in_flight = true; // the event fires when it's done
    } else {
        // couldn't even send (no network): a lost ping, like ping.exe reports it
        if !path_gone(shared, p.direct) {
            record(shared, p, None);
        }
        p.next = p.sent_at + Duration::from_millis(INTERVAL_MS as u64);
    }
}

const IP_TTL_EXPIRED_TRANSIT: u32 = 11013;

fn complete(shared: &Shared, p: &mut Probe, at: Instant) {
    p.in_flight = false;
    unsafe {
        let _ = ResetEvent(p.event);
    }
    let n = unsafe { IcmpParseReplies(p.reply.as_mut_ptr() as *mut _, REPLY_SIZE as u32) };
    let mut rtt = None;
    let mut addr = None;
    if n > 0 {
        let rep = unsafe { std::ptr::read_unaligned(p.reply.as_ptr() as *const ICMP_ECHO_REPLY) };
        if rep.Address != 0 {
            addr = Some(Ipv4Addr::from(rep.Address.to_ne_bytes()).to_string());
        }
        if p.ttl == 0 {
            // like ping.exe: "time<1ms" counts as 0.5
            if rep.Status == 0 {
                rtt = Some(if rep.RoundTripTime == 0 { 0.5 } else { rep.RoundTripTime as f64 });
            }
        } else if rep.Status == 0 || rep.Status == IP_TTL_EXPIRED_TRANSIT {
            // the hop that dropped the expiring ping answered; time it ourselves to 0.1 ms
            rtt = Some(round1(at.duration_since(p.sent_at).as_secs_f64() * 1000.0).max(0.5));
        }
    }
    let mut st = shared.lock();
    if p.ttl > 0 {
        if let Some(a) = addr {
            st.hosts[p.h].ip = Some(a);
        }
    }
    drop(st);
    if rtt.is_some() || !path_gone(shared, p.direct) {
        record(shared, p, rtt);
    }
    p.next = (p.sent_at + Duration::from_millis(INTERVAL_MS as u64)).max(at);
}

// ---------------------------------------------------------------- traffic + Wi-Fi

/// "1 Gbps", "2.5 Gbps", "866.7 Mbps" (like Get-NetAdapter's LinkSpeed).
pub fn link_speed(bps: u64) -> String {
    let (v, unit) = if bps >= 1_000_000_000 {
        (bps as f64 / 1e9, "Gbps")
    } else if bps >= 1_000_000 {
        (bps as f64 / 1e6, "Mbps")
    } else if bps >= 1_000 {
        (bps as f64 / 1e3, "Kbps")
    } else {
        (bps as f64, "bps")
    };
    let s = format!("{:.1}", v);
    format!("{} {unit}", s.trim_end_matches(".0"))
}

/// Total bytes received/sent and errors+drops on the connected physical adapters, and their names.
fn read_counters() -> Option<(u64, u64, u64, String)> {
    let mut table: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
    if unsafe { GetIfTable2(&mut table) }.is_err() || table.is_null() {
        return None;
    }
    let mut rows: Vec<(String, u64, u64, u64, u64)> = vec![];
    unsafe {
        let n = (*table).NumEntries as usize;
        let first = std::ptr::addr_of!((*table).Table) as *const MIB_IF_ROW2;
        for i in 0..n {
            let r = &*first.add(i);
            let flags = r.InterfaceAndOperStatusFlags._bitfield;
            let hardware = flags & 1 != 0;
            let filter = flags & 2 != 0;
            let connector = flags & 4 != 0;
            if !hardware || filter || !connector || r.OperStatus != IfOperStatusUp {
                continue;
            }
            let len = r.Alias.iter().position(|&c| c == 0).unwrap_or(r.Alias.len());
            let name = String::from_utf16_lossy(&r.Alias[..len]);
            let errs = r.InErrors + r.OutErrors + r.InDiscards + r.OutDiscards;
            rows.push((name, r.InOctets, r.OutOctets, errs, r.ReceiveLinkSpeed));
        }
        FreeMibTable(table as *const _);
    }
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    let (mut rx, mut tx, mut e) = (0u64, 0u64, 0u64);
    let mut names = vec![];
    for (name, r, s, err, speed) in rows {
        rx += r;
        tx += s;
        e += err;
        names.push(format!("{name} ({})", link_speed(speed)));
    }
    Some((rx, tx, e, names.join(", ")))
}

fn net_loop(shared: Arc<Shared>) {
    let mut wifi = Wlan::default();
    let start = Instant::now();
    let mut tick: u64 = 0;
    let mut last_wifi = Instant::now() - Duration::from_secs(60);
    let mut last_rotate_check = Instant::now();
    pack_in_background(shared.clone());
    loop {
        if shared.quitting.load(Relaxed) {
            return;
        }
        if let Some((r, s, e, name)) = read_counters() {
            shared.on_net_counters(r, s, e, &name, now_ms());
        }
        if last_wifi.elapsed() >= Duration::from_millis(WIFI_EVERY_MS as u64 - 100) {
            last_wifi = Instant::now();
            let info = wifi.poll();
            let mut st = shared.lock();
            match info {
                Some(i) => {
                    let t = now_ms();
                    let sig = i.signal as f64;
                    st.wifi.info = Some(i);
                    st.wifi.last_at = t;
                    shared.record_wifi(&mut st, t, sig, true);
                }
                None => st.wifi.info = None,
            }
        }
        shared.flush();
        if last_rotate_check.elapsed() >= Duration::from_secs(3600) {
            last_rotate_check = Instant::now();
            let s = shared.clone();
            pack_in_background(s);
        }
        // fixed one-second schedule
        tick += 1;
        let due = start + Duration::from_secs(tick);
        let now = Instant::now();
        if due > now {
            std::thread::sleep(due - now);
        } else if now - due > Duration::from_secs(5) {
            tick = start.elapsed().as_secs(); // woke from sleep: don't race to catch up
        }
    }
}

/// Packing old days takes a while (xz): do it on its own low-priority thread, never in the sampling loop.
fn pack_in_background(shared: Arc<Shared>) {
    std::thread::Builder::new()
        .name("pack".into())
        .spawn(move || {
            use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN};
            unsafe {
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN);
            }
            shared.pack_if_due();
            crate::winutil::trim_memory();
        })
        .ok();
}

#[derive(Default)]
struct Wlan {
    handle: Option<HANDLE>,
    last_open_try: Option<Instant>,
}

fn phy_name(t: i32) -> Option<&'static str> {
    Some(match t {
        4 => "802.11a",
        5 => "802.11b",
        6 => "802.11g",
        7 => "802.11n",
        8 => "802.11ac",
        9 => "802.11ad",
        10 => "802.11ax",
        11 => "802.11be",
        _ => return None,
    })
}

fn band_of(freq_khz: u32, channel: Option<u32>) -> Option<String> {
    if freq_khz > 0 {
        return Some(if freq_khz < 3_000_000 { "2.4 GHz" } else if freq_khz < 5_925_000 { "5 GHz" } else { "6 GHz" }.into());
    }
    channel.map(|c| if c <= 14 { "2.4 GHz" } else { "5 GHz" }.into())
}

impl Wlan {
    fn open(&mut self) -> Option<HANDLE> {
        if self.handle.is_some() {
            return self.handle;
        }
        if self.last_open_try.is_some_and(|t| t.elapsed() < Duration::from_secs(60)) {
            return None; // Wi-Fi service off (wired PC): try again in a minute
        }
        self.last_open_try = Some(Instant::now());
        let mut ver = 0u32;
        let mut h = HANDLE::default();
        if unsafe { WlanOpenHandle(2, None, &mut ver, &mut h) } == 0 {
            self.handle = Some(h);
        }
        self.handle
    }

    fn poll(&mut self) -> Option<WifiInfo> {
        let h = self.open()?;
        let info = unsafe { Self::query(h) };
        if info.is_none() {
            // the service may have restarted: reopen next time
            unsafe {
                WlanCloseHandle(h, None);
            }
            self.handle = None;
            self.last_open_try = None;
        }
        info.flatten()
    }

    /// Some(None) = service fine but not connected; None = API error.
    unsafe fn query(h: HANDLE) -> Option<Option<WifiInfo>> {
        let mut list: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
        if WlanEnumInterfaces(h, None, &mut list) != 0 || list.is_null() {
            return None;
        }
        let n = (*list).dwNumberOfItems as usize;
        let first = std::ptr::addr_of!((*list).InterfaceInfo) as *const WLAN_INTERFACE_INFO;
        let mut guid: Option<GUID> = None;
        for i in 0..n {
            let ii = &*first.add(i);
            if ii.isState == wlan_interface_state_connected {
                guid = Some(ii.InterfaceGuid);
                break;
            }
        }
        WlanFreeMemory(list as *const _);
        let Some(guid) = guid else { return Some(None) };

        let mut size = 0u32;
        let mut data: *mut core::ffi::c_void = std::ptr::null_mut();
        if WlanQueryInterface(h, &guid, wlan_intf_opcode_current_connection, None, &mut size, &mut data, None) != 0 || data.is_null() {
            return Some(None);
        }
        let ca = &*(data as *const WLAN_CONNECTION_ATTRIBUTES);
        let aa = ca.wlanAssociationAttributes;
        WlanFreeMemory(data as *const _);
        let ssid_len = (aa.dot11Ssid.uSSIDLength as usize).min(32);
        let ssid = String::from_utf8_lossy(&aa.dot11Ssid.ucSSID[..ssid_len]).into_owned();

        let mut channel = None;
        let mut data: *mut core::ffi::c_void = std::ptr::null_mut();
        if WlanQueryInterface(h, &guid, wlan_intf_opcode_channel_number, None, &mut size, &mut data, None) == 0 && !data.is_null() {
            channel = Some(*(data as *const u32));
            WlanFreeMemory(data as *const _);
        }

        let mut freq = 0u32;
        let mut bss: *mut WLAN_BSS_LIST = std::ptr::null_mut();
        if WlanGetNetworkBssList(h, &guid, Some(&aa.dot11Ssid), aa.dot11BssType, false, None, &mut bss) == 0 && !bss.is_null() {
            let n = (*bss).dwNumberOfItems as usize;
            let first = std::ptr::addr_of!((*bss).wlanBssEntries) as *const WLAN_BSS_ENTRY;
            for i in 0..n {
                let e = &*first.add(i);
                if e.dot11Bssid == aa.dot11Bssid {
                    freq = e.ulChCenterFrequency;
                }
            }
            WlanFreeMemory(bss as *const _);
        }
        let rate = |kbps: u32| (kbps > 0).then(|| kbps as f64 / 1000.0);
        Some(Some(WifiInfo {
            ssid,
            signal: aa.wlanSignalQuality.min(100),
            channel,
            band: band_of(freq, channel),
            radio: phy_name(aa.dot11PhyType.0).map(String::from),
            rx_rate: rate(aa.ulRxRate),
            tx_rate: rate(aa.ulTxRate),
        }))
    }
}

// ---------------------------------------------------------------- DNS

fn dns_server() -> Option<Ipv4Addr> {
    unsafe {
        let mut len = 0u32;
        let _ = GetNetworkParams(None, &mut len);
        if len == 0 {
            return None;
        }
        let mut buf = vec![0u64; (len as usize).div_ceil(8)];
        let p = buf.as_mut_ptr() as *mut FIXED_INFO_W2KSP1;
        if GetNetworkParams(Some(p), &mut len).is_err() {
            return None;
        }
        crate::winutil::first_ipv4(std::ptr::addr_of!((*p).DnsServerList))
    }
}

/// An "A" query for `name`, as bytes.
pub fn dns_query(id: u16, name: &str) -> Vec<u8> {
    let mut q = vec![];
    q.extend_from_slice(&id.to_be_bytes());
    q.extend_from_slice(&[0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0]); // recursion desired, 1 question
    for part in name.split('.') {
        q.push(part.len() as u8);
        q.extend_from_slice(part.as_bytes());
    }
    q.extend_from_slice(&[0, 0, 1, 0, 1]); // type A, class IN
    q
}

/// Did the server answer? "No such name" and "no A record" count as answers (as in node's resolver).
pub fn dns_answered(id: u16, reply: &[u8]) -> Option<bool> {
    if reply.len() < 12 || u16::from_be_bytes([reply[0], reply[1]]) != id || reply[2] & 0x80 == 0 {
        return None; // not the reply to our question
    }
    let rcode = reply[3] & 0x0f;
    Some(rcode == 0 || rcode == 3)
}

fn lookup(server: Ipv4Addr, from: Ipv4Addr) -> Option<f64> {
    let sock = UdpSocket::bind((from, 0)).ok()?;
    sock.connect(SocketAddr::from((server, 53))).ok()?;
    let id = (now_ms() as u16) ^ 0x5a5a;
    let q = dns_query(id, DNS_TEST_HOST);
    let t0 = Instant::now();
    let deadline = t0 + Duration::from_millis(3000);
    sock.send(&q).ok()?;
    let mut buf = [0u8; 1500];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return None;
        }
        sock.set_read_timeout(Some(left)).ok()?;
        let n = sock.recv(&mut buf).ok()?;
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        match dns_answered(id, &buf[..n]) {
            Some(true) => return Some(ms),
            Some(false) => return None,
            None => continue,
        }
    }
}

fn dns_loop(shared: Arc<Shared>) {
    let start = Instant::now();
    let mut tick: u64 = 0;
    loop {
        if shared.quitting.load(Relaxed) {
            return;
        }
        if tick % 30 == 0 {
            resolve_names(&shared); // every 5 minutes
        }
        let t = now_ms();
        // past an exit node: the adapter's own server, asked from the adapter's address
        let (server, from) = match crate::winutil::direct_path() {
            Some(crate::winutil::Direct { source, dns: Some(dns) }) => (Some(dns), source),
            _ => (dns_server(), Ipv4Addr::UNSPECIFIED),
        };
        let ms = server.and_then(|s| lookup(s, from)).map(round1);
        {
            let mut st = shared.lock();
            st.dns.server = server.map(|s| s.to_string());
            shared.record_dns(&mut st, t, ms, true);
        }
        tick += 1;
        let due = start + Duration::from_millis(DNS_EVERY_MS as u64 * tick);
        let now = Instant::now();
        if due > now {
            std::thread::sleep(due - now);
        } else {
            tick = (start.elapsed().as_millis() / DNS_EVERY_MS as u128) as u64;
        }
    }
}

/// Look up extra hosts given by name (not an IP address).
fn resolve_names(shared: &Shared) {
    use std::net::ToSocketAddrs;
    for (h, host) in hosts().iter().enumerate() {
        if host.ttl > 0 || host.host.parse::<Ipv4Addr>().is_ok() {
            continue;
        }
        let ip = (host.host.as_str(), 0).to_socket_addrs().ok().and_then(|mut a| a.find_map(|x| match x {
            SocketAddr::V4(v) => Some(*v.ip()),
            _ => None,
        }));
        let mut st = shared.lock();
        st.resolved[h] = ip;
        st.hosts[h].ip = ip.map(|i| i.to_string());
    }
}

#[allow(dead_code)]
fn close(h: HANDLE) {
    unsafe {
        let _ = CloseHandle(h);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speeds() {
        assert_eq!(link_speed(1_000_000_000), "1 Gbps");
        assert_eq!(link_speed(2_500_000_000), "2.5 Gbps");
        assert_eq!(link_speed(866_700_000), "866.7 Mbps");
        assert_eq!(link_speed(100_000_000), "100 Mbps");
    }

    #[test]
    fn dns_packets() {
        let q = dns_query(0x1234, "google.com");
        assert_eq!(&q[..4], &[0x12, 0x34, 0x01, 0x00]);
        assert_eq!(&q[12..], b"\x06google\x03com\x00\x00\x01\x00\x01");
        let mut r = q.clone();
        r[2] |= 0x80;
        assert_eq!(dns_answered(0x1234, &r), Some(true));
        r[3] = 3; // no such name: still an answer
        assert_eq!(dns_answered(0x1234, &r), Some(true));
        r[3] = 2; // server failure
        assert_eq!(dns_answered(0x1234, &r), Some(false));
        assert_eq!(dns_answered(0x9999, &r), None);
    }
}
