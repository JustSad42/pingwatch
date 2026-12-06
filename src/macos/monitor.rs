use std::ffi::{CStr, CString};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV6, ToSocketAddrs};
use std::process::Command;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::config::*;
use crate::history::round1;
use crate::monitor_common::link_speed;
use crate::store::{now_ms, Shared, WifiInfo};

pub fn start(shared: Arc<Shared>) {
    // Establish the baseline before starting any route probes.
    check_exit(&shared);
    for h in 0..nh() {
        let shared = shared.clone();
        std::thread::Builder::new()
            .name(format!("ping-{h}"))
            .stack_size(256 << 10)
            .spawn(move || ping_loop(shared, h))
            .ok();
    }
    let net = shared.clone();
    std::thread::Builder::new()
        .name("net".into())
        .stack_size(256 << 10)
        .spawn(move || net_loop(net))
        .ok();
    std::thread::Builder::new()
        .name("dns".into())
        .stack_size(256 << 10)
        .spawn(move || dns_loop(shared))
        .ok();
}

fn check_exit(shared: &Shared) {
    if let Some(on) = super::platform::exit_in_the_way() {
        shared.record_exit(&mut shared.lock(), now_ms(), on, true);
    }
}

fn ping_loop(shared: Arc<Shared>, h: usize) {
    let host = &hosts()[h];
    let interval = Duration::from_millis(INTERVAL_MS as u64);
    let timeout = Duration::from_millis(TIMEOUT_MS.into());
    let ttl = if host.ttl == 0 { 128 } else { host.ttl };
    let literal = if host.ttl == 0 {
        &host.host
    } else {
        &host.target
    }
    .parse()
    .ok();

    while !shared.quitting.load(Relaxed) {
        let started = Instant::now();
        let ms = now_ms();
        let exit = shared.lock().exit_node;
        if !exit || host.hop == 0 {
            let dest = literal.or_else(|| shared.lock().resolved[h]);
            let reply = dest.and_then(|addr| super::icmp::probe(addr, ttl, timeout));
            let mut live = shared.lock();
            if exit == live.exit_node {
                let rtt = reply.filter(|r| host.ttl > 0 || r.reached);
                if host.ttl > 0 {
                    if let Some(ref r) = rtt {
                        live.hosts[h].ip = Some(r.addr.to_string());
                    }
                }
                shared.record_host(&mut live, h, ms, rtt.map(|r| round1(r.ms).max(0.1)), true);
            }
        }
        std::thread::sleep(interval.saturating_sub(started.elapsed()));
    }
}

fn counters() -> Option<(u64, u64, u64, String)> {
    let mut mib = [libc::CTL_NET, libc::PF_ROUTE, 0, 0, libc::NET_RT_IFLIST2, 0];
    let mut len = 0;
    if unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            6,
            std::ptr::null_mut(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    } != 0
    {
        return None;
    }
    let mut bytes = vec![0u8; len];
    if unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            6,
            bytes.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    } != 0
    {
        return None;
    }

    let (mut rx, mut tx, mut errors) = (0, 0, 0);
    let mut names = Vec::new();
    let mut rest = bytes.get(..len)?;
    while let Some(prefix) = rest.get(..4) {
        let length = u16::from_ne_bytes([prefix[0], prefix[1]]) as usize;
        if length < 4 || length > rest.len() {
            return None;
        }
        let (message, next) = rest.split_at(length);
        rest = next;
        if i32::from(prefix[3]) != libc::RTM_IFINFO2
            || message.len() < std::mem::size_of::<libc::if_msghdr2>()
        {
            continue;
        }
        let row = unsafe { message.as_ptr().cast::<libc::if_msghdr2>().read_unaligned() };
        let flags = libc::IFF_UP | libc::IFF_RUNNING;
        let data = row.ifm_data;
        // IFT_ETHER and IFT_IEEE80211, the physical Ethernet and Wi-Fi link types.
        if row.ifm_flags & flags != flags || !matches!(data.ifi_type, 6 | 71) {
            continue;
        }
        let mut name = [0; libc::IF_NAMESIZE];
        if unsafe { libc::if_indextoname(u32::from(row.ifm_index), name.as_mut_ptr()) }.is_null() {
            continue;
        }
        let name = unsafe { CStr::from_ptr(name.as_ptr()) }.to_string_lossy();
        rx += data.ifi_ibytes;
        tx += data.ifi_obytes;
        errors += data.ifi_ierrors
            + data.ifi_oerrors
            + data.ifi_iqdrops
            + row.ifm_snd_drops.max(0) as u64;
        names.push(if data.ifi_baudrate == 0 {
            name.into_owned()
        } else {
            format!("{name} ({})", link_speed(data.ifi_baudrate))
        });
    }
    names.sort_unstable();
    Some((rx, tx, errors, names.join(", ")))
}

unsafe extern "C" {
    fn pw_wifi(
        rssi: *mut i32,
        channel: *mut i32,
        band: *mut i32,
        phy: *mut i32,
        tx: *mut f64,
        ssid: *mut libc::c_char,
        ssid_len: usize,
    ) -> bool;
}

fn wifi_info() -> Option<WifiInfo> {
    let (mut rssi, mut channel, mut band, mut phy, mut tx) = (0, 0, 0, 0, 0.0);
    let mut ssid = [0; 128];
    if !unsafe {
        pw_wifi(
            &mut rssi,
            &mut channel,
            &mut band,
            &mut phy,
            &mut tx,
            ssid.as_mut_ptr(),
            ssid.len(),
        )
    } {
        return None;
    }
    Some(WifiInfo {
        ssid: unsafe { CStr::from_ptr(ssid.as_ptr()) }
            .to_string_lossy()
            .into_owned(),
        signal: ((rssi + 100) * 2).clamp(0, 100) as u32,
        channel: (channel > 0).then_some(channel as u32),
        band: match band {
            1 => Some("2.4 GHz"),
            2 => Some("5 GHz"),
            3 => Some("6 GHz"),
            _ => None,
        }
        .map(String::from),
        radio: match phy {
            4 => Some("802.11n"),
            5 => Some("802.11ac"),
            6 => Some("802.11ax"),
            _ => None,
        }
        .map(String::from),
        rx_rate: None,
        tx_rate: (tx > 0.0).then_some(tx),
    })
}

fn net_loop(shared: Arc<Shared>) {
    let mut next_wifi = Instant::now();
    let mut next_pack = Instant::now();
    while !shared.quitting.load(Relaxed) {
        let started = Instant::now();
        check_exit(&shared);
        if let Some((rx, tx, errors, names)) = counters() {
            shared.on_net_counters(rx, tx, errors, &names, now_ms());
        }
        if started >= next_wifi {
            next_wifi = started + Duration::from_millis(WIFI_EVERY_MS as u64);
            let info = wifi_info();
            let mut live = shared.lock();
            if let Some(ref i) = info {
                let t = now_ms();
                live.wifi.last_at = t;
                shared.record_wifi(&mut live, t, f64::from(i.signal), true);
            }
            live.wifi.info = info;
        }
        shared.flush();
        if started >= next_pack {
            next_pack = started + Duration::from_secs(3600);
            let shared = shared.clone();
            std::thread::Builder::new()
                .name("pack".into())
                .spawn(move || shared.pack_if_due())
                .ok();
        }
        std::thread::sleep(Duration::from_secs(1).saturating_sub(started.elapsed()));
    }
}

fn dns_server() -> Option<SocketAddr> {
    let output = Command::new("/usr/sbin/scutil")
        .arg("--dns")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|l| {
            let (key, value) = l.trim().split_once(':')?;
            key.starts_with("nameserver[").then_some(value.trim())
        })
        .find_map(|text| {
            if let Ok(ip) = text.parse::<IpAddr>() {
                return Some(SocketAddr::new(ip, 53));
            }
            let (addr, interface) = text.split_once('%')?;
            let interface = CString::new(interface).ok()?;
            let scope = unsafe { libc::if_nametoindex(interface.as_ptr()) };
            let addr = addr.parse().ok()?;
            (scope != 0).then(|| SocketAddrV6::new(addr, 53, 0, scope).into())
        })
}

fn resolve_names(shared: &Shared) {
    for (h, host) in hosts().iter().enumerate() {
        if host.ttl > 0 || host.host.parse::<Ipv4Addr>().is_ok() {
            continue;
        }
        let ip = (host.host.as_str(), 0)
            .to_socket_addrs()
            .ok()
            .and_then(|mut addrs| {
                addrs.find_map(|addr| match addr {
                    SocketAddr::V4(v4) => Some(*v4.ip()),
                    SocketAddr::V6(_) => None,
                })
            });
        let mut live = shared.lock();
        live.resolved[h] = ip;
        live.hosts[h].ip = ip.map(|addr| addr.to_string());
    }
}

fn dns_loop(shared: Arc<Shared>) {
    let mut next_resolve = Instant::now();
    while !shared.quitting.load(Relaxed) {
        let started = Instant::now();
        if started >= next_resolve {
            next_resolve = started + Duration::from_secs(300);
            let shared = shared.clone();
            std::thread::Builder::new()
                .name("resolve".into())
                .spawn(move || resolve_names(&shared))
                .ok();
        }
        let t = now_ms();
        let server = dns_server();
        let ms = server.and_then(|addr| {
            let from = if addr.is_ipv4() { "0.0.0.0" } else { "::" }
                .parse()
                .unwrap();
            crate::dns::lookup(addr, from).map(round1)
        });
        {
            let mut live = shared.lock();
            live.dns.server = server.map(|addr| addr.ip().to_string());
            shared.record_dns(&mut live, t, ms, true);
        }
        std::thread::sleep(
            Duration::from_millis(DNS_EVERY_MS as u64).saturating_sub(started.elapsed()),
        );
    }
}
