//! Finds the ISP route by itself, like `tracert -d`: once a day (and on request) it traces the way to Google
//! and Cloudflare, works out which devices answer normal pings and which only answer expiring ones, and
//! saves the route to data\route.json. When the route changed, the change is logged, shown as an event
//! and a notification, and monitoring restarts on the new route.

use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[cfg(target_os = "windows")]
use windows::Win32::NetworkManagement::IpHelper::{IcmpCloseHandle, IcmpCreateFile, IcmpSendEcho, IcmpSendEcho2Ex, ICMP_ECHO_REPLY, IP_OPTION_INFORMATION};

use crate::config::{hop_id, is_isp_internal, CLOUDFLARE_IP, GOOGLE_IP};
use crate::settings::{Route, RouteHop, RouteLog};
use crate::store::{now_ms, Event, EventKind, Shared};

const MAX_TTL: u8 = 20;
const CHECK_EVERY_MS: i64 = 24 * 3600 * 1000;

/// What the window shows about the route check.
#[derive(Clone, Default)]
pub struct Status {
    pub running: bool,
    pub message: String,
}

pub static STATUS: Mutex<Status> = Mutex::new(Status { running: false, message: String::new() });
static BUSY: AtomicBool = AtomicBool::new(false);

#[cfg(target_os = "windows")]
const IP_SUCCESS: u32 = 0;
#[cfg(target_os = "windows")]
const IP_TTL_EXPIRED_TRANSIT: u32 = 11013;

/// One echo with this TTL. Returns (who answered, reached the destination).
#[cfg(target_os = "windows")]
fn echo(dest: Ipv4Addr, ttl: u8, timeout_ms: u32) -> Option<(Ipv4Addr, bool)> {
    unsafe {
        let h = IcmpCreateFile().ok()?;
        let data = [0x61u8; 32];
        let opts = IP_OPTION_INFORMATION { Ttl: ttl, ..Default::default() };
        let mut reply = [0u8; 256];
        let to = u32::from_ne_bytes(dest.octets());
        let (out, size) = (reply.as_mut_ptr() as *mut _, reply.len() as u32);
        let n = match crate::winutil::direct_path() {
            Some(d) => IcmpSendEcho2Ex(h, None, None, None, u32::from_ne_bytes(d.source.octets()), to, data.as_ptr() as *const _, data.len() as u16, Some(&opts), out, size, timeout_ms),
            None => IcmpSendEcho(h, to, data.as_ptr() as *const _, data.len() as u16, Some(&opts), out, size, timeout_ms),
        };
        let _ = IcmpCloseHandle(h);
        if n == 0 {
            return None;
        }
        let r = std::ptr::read_unaligned(reply.as_ptr() as *const ICMP_ECHO_REPLY);
        match r.Status {
            IP_SUCCESS => Some((Ipv4Addr::from(r.Address.to_ne_bytes()), true)),
            IP_TTL_EXPIRED_TRANSIT => Some((Ipv4Addr::from(r.Address.to_ne_bytes()), false)),
            _ => None,
        }
    }
}

#[cfg(target_os = "macos")]
fn echo(dest: Ipv4Addr, ttl: u8, timeout_ms: u32) -> Option<(Ipv4Addr, bool)> {
    crate::macos::icmp::probe(dest, ttl, Duration::from_millis(timeout_ms.into())).map(|r| (r.addr, r.reached))
}

/// Who answers at each TTL (index 0 = TTL 1), up to the destination. None = no answer ("*").
pub fn trace(dest: Ipv4Addr) -> Vec<Option<Ipv4Addr>> {
    let mut out = vec![];
    for ttl in 1..=MAX_TTL {
        let mut got = None;
        for _ in 0..2 {
            if let Some(x) = echo(dest, ttl, 1000) {
                got = Some(x);
                break;
            }
        }
        out.push(got.map(|g| g.0));
        if got.is_some_and(|g| g.1) {
            break;
        }
    }
    out
}

/// Does this device answer normal pings?
pub fn answers(addr: Ipv4Addr) -> bool {
    (0..3).any(|_| echo(addr, 128, 1000).is_some_and(|x| x.1))
}

/// The hops worth watching on one path: TTL 2 up to the first device outside the ISP.
fn path_hops(trace: &[Option<Ipv4Addr>], dest: Ipv4Addr) -> Vec<(u8, Option<Ipv4Addr>)> {
    let mut v = vec![];
    for (i, a) in trace.iter().enumerate().skip(1) {
        let ttl = i as u8 + 1;
        if *a == Some(dest) {
            break;
        }
        v.push((ttl, *a));
        if a.is_some_and(|ip| !is_isp_internal(ip)) {
            break;
        }
    }
    v
}

/// Turn two traces into a route. Hops that didn't answer this time keep their previous entry.
/// None when the traces are unusable (offline: not even the router answered, or nothing past it).
pub fn derive(g: &[Option<Ipv4Addr>], c: &[Option<Ipv4Addr>], prev: &[RouteHop], probe: &dyn Fn(Ipv4Addr) -> bool) -> Option<Vec<RouteHop>> {
    let gd: Ipv4Addr = GOOGLE_IP.parse().unwrap();
    let cd: Ipv4Addr = CLOUDFLARE_IP.parse().unwrap();
    if g.first().copied().flatten().is_none() && c.first().copied().flatten().is_none() {
        return None;
    }
    let gh = path_hops(g, gd);
    let ch = path_hops(c, cd);
    if gh.iter().all(|x| x.1.is_none()) && ch.iter().all(|x| x.1.is_none()) {
        return None;
    }
    let max_ttl = gh.iter().chain(&ch).map(|x| x.0).max().unwrap_or(0);
    let mut out: Vec<RouteHop> = vec![];
    let prev_for = |ttl: u8, path: &str| prev.iter().filter(|h| h.ttl == ttl && (h.path == path || h.path == "both")).cloned().collect::<Vec<_>>();
    let mut push = |h: RouteHop, out: &mut Vec<RouteHop>| {
        if !out.iter().any(|x| x.ttl == h.ttl && x.path == h.path) {
            out.push(h);
        }
    };
    for ttl in 2..=max_ttl {
        let ga = gh.iter().find(|x| x.0 == ttl).map(|x| x.1);
        let ca = ch.iter().find(|x| x.0 == ttl).map(|x| x.1);
        let mk = |path: &str, addr: Ipv4Addr| {
            let s = addr.to_string();
            let direct = prev.iter().find(|p| p.addr == s).map_or_else(|| probe(addr), |p| p.direct);
            RouteHop { ttl, path: path.into(), addr: s, direct }
        };
        match (ga, ca) {
            (Some(Some(a)), Some(Some(b))) if a == b => push(mk("both", a), &mut out),
            _ => {
                for (path, x) in [("google", ga), ("cloudflare", ca)] {
                    match x {
                        Some(Some(a)) => push(mk(path, a), &mut out),
                        // no answer this time: keep what was there
                        Some(None) => {
                            for h in prev_for(ttl, path) {
                                push(RouteHop { path: if h.path == "both" { path.to_string() } else { h.path.clone() }, ..h }, &mut out);
                            }
                        }
                        None => {}
                    }
                }
            }
        }
    }
    // a shared hop split into identical halves (one side kept from before): merge back
    let mut merged: Vec<RouteHop> = vec![];
    for h in out {
        if let Some(o) = merged.iter_mut().find(|o| o.ttl == h.ttl && o.addr == h.addr && o.path != h.path) {
            o.path = "both".into();
        } else {
            merged.push(h);
        }
    }
    merged.sort_by_key(|h| (h.ttl, match h.path.as_str() { "both" => 0, "google" => 1, _ => 2 }));
    Some(merged)
}

/// "Hop 4 is now 10.0.4.9 (was 10.0.4.1); Hop 9 added". None when nothing that matters changed.
pub fn describe_change(old: &[RouteHop], new: &[RouteHop]) -> Option<String> {
    let key = |h: &RouteHop| hop_id(h).0;
    let mut parts = vec![];
    for n in new {
        let (id, label) = hop_id(n);
        match old.iter().find(|o| key(o) == id) {
            None => parts.push(format!("{label} added ({})", n.addr)),
            Some(o) if o.addr != n.addr => parts.push(format!("{label} is now {} (was {})", n.addr, o.addr)),
            Some(o) if o.path != n.path => parts.push(format!("{label} now on {} route", if n.path == "both" { "both".to_string() } else { format!("the {}", n.path) })),
            Some(o) if o.direct != n.direct => parts.push(format!("{label} {} normal pings", if n.direct { "now answers" } else { "no longer answers" })),
            _ => {}
        }
    }
    for o in old {
        if !new.iter().any(|n| key(n) == key(o)) {
            parts.push(format!("{} removed ({})", hop_id(o).1, o.addr));
        }
    }
    (!parts.is_empty()).then(|| parts.join("; "))
}

fn set_status(running: bool, msg: &str) {
    if let Ok(mut s) = STATUS.lock() {
        s.running = running;
        s.message = msg.to_string();
    }
    crate::repaint();
}

/// Check the route now (in the background). Applies and restarts monitoring if it changed.
pub fn check_now(shared: Arc<Shared>) {
    if BUSY.swap(true, Relaxed) {
        return;
    }
    std::thread::Builder::new()
        .name("route".into())
        .spawn(move || {
            set_status(true, "Checking the route…");
            let msg = run_check(&shared);
            set_status(false, &msg);
            BUSY.store(false, Relaxed);
        })
        .ok();
}

const VIA_EXIT: &str = "Not checked: a Tailscale exit node is on, so this would trace its route. Will try again later.";

fn run_check(shared: &Shared) -> String {
    if crate::winutil::exit_in_the_way() == Some(true) {
        return VIA_EXIT.into();
    }
    let data = shared.data_dir.clone();
    let mut route = Route::load(&data);
    let g = trace(GOOGLE_IP.parse().unwrap());
    let c = trace(CLOUDFLARE_IP.parse().unwrap());
    if crate::winutil::exit_in_the_way() == Some(true) {
        return VIA_EXIT.into(); // switched on while tracing
    }
    let Some(hops) = derive(&g, &c, &route.hops, &|a| answers(a)) else {
        return "Couldn't trace the route (no connection?). Will try again later.".into();
    };
    let now = now_ms();
    route.checked_at = now;
    let first = route.hops.is_empty();
    let change = describe_change(&route.hops, &hops);
    if let Some(text) = &change {
        route.hops = hops;
        route.log.push(RouteLog { t: now, text: text.clone() });
        let skip = route.log.len().saturating_sub(50);
        route.log.drain(..skip);
    }
    if let Err(e) = route.save(&data) {
        crate::log_error(&format!("save route: {e}"));
        return format!("Couldn't save the route: {e}");
    }
    match change {
        None => "Route checked: unchanged.".into(),
        Some(text) => {
            {
                let mut st = shared.lock();
                let n = crate::config::nh();
                Shared::push_event(&mut st, Event { id: 0, kind: EventKind::Route, host: n, t: now, end: now, count: 1, peak: 0.0, base: 0.0, text: text.clone() });
            }
            crate::notify(if first { "ISP route found" } else { "Your ISP route changed" }, &text);
            // monitoring follows the new route after a quick restart
            std::thread::sleep(Duration::from_secs(2));
            crate::restart();
        }
    }
}

/// Check once a day (first check a minute after start if the last one is over a day old).
pub fn schedule(shared: Arc<Shared>) {
    std::thread::Builder::new()
        .name("route-timer".into())
        .stack_size(128 << 10)
        .spawn(move || {
            std::thread::sleep(Duration::from_secs(60));
            loop {
                if shared.quitting.load(Relaxed) {
                    return;
                }
                let last = Route::load(&shared.data_dir).checked_at;
                if now_ms() - last >= CHECK_EVERY_MS {
                    check_now(shared.clone());
                }
                std::thread::sleep(Duration::from_secs(3600));
            }
        })
        .ok();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> Option<Ipv4Addr> {
        Some(s.parse().unwrap())
    }

    // what `tracert -d` would give
    fn traces() -> (Vec<Option<Ipv4Addr>>, Vec<Option<Ipv4Addr>>) {
        let g = vec![ip("192.168.100.1"), ip("100.64.0.1"), ip("10.0.3.1"), ip("10.0.4.1"), ip("10.0.5.1"), ip("10.0.6.1"), ip("10.0.7.1"), ip("203.0.113.8"), ip("142.250.1.1"), ip("8.8.8.8")];
        let c = vec![ip("192.168.100.1"), ip("100.64.0.1"), ip("10.0.3.2"), ip("10.0.4.1"), ip("10.0.5.1"), ip("10.0.6.1"), ip("10.0.7.1"), ip("198.51.100.8"), ip("1.1.1.1")];
        (g, c)
    }

    fn direct(a: Ipv4Addr) -> bool {
        a == "100.64.0.1".parse::<Ipv4Addr>().unwrap() || !is_isp_internal(a)
    }

    #[test]
    fn finds_the_known_route() {
        let (g, c) = traces();
        let r = derive(&g, &c, &[], &direct).unwrap();
        assert_eq!(r, Route::example().hops);
        assert_eq!(describe_change(&Route::example().hops, &r), None);
    }

    #[test]
    fn reports_and_tolerates_changes() {
        let (mut g, mut c) = traces();
        g[3] = ip("10.0.4.9");
        c[3] = ip("10.0.4.9");
        g[5] = None; // hop 6 silent this time on Google's route
        let r = derive(&g, &c, &Route::example().hops, &direct).unwrap();
        let h6: Vec<&RouteHop> = r.iter().filter(|h| h.ttl == 6).collect();
        assert_eq!(h6.len(), 1, "kept from before and merged back: {r:?}");
        assert_eq!(h6[0].path, "both");
        let text = describe_change(&Route::example().hops, &r).unwrap();
        assert_eq!(text, "Hop 4 is now 10.0.4.9 (was 10.0.4.1)");
    }

    #[test]
    fn offline_gives_nothing() {
        let none = vec![None; 20];
        assert_eq!(derive(&none, &none, &Route::example().hops, &direct), None);
    }
}
