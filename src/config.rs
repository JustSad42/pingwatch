//! What PingWatch monitors. Built at start from the settings and the discovered route; the ids and
//! history lines match server.js (google, cloudflare, router, hop2, hop3, cf3, ... hop8, cf8).

use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicI64, Ordering::Relaxed};
use std::sync::OnceLock;

use crate::settings::{Route, RouteHop, Settings};

#[derive(Clone, Debug, PartialEq)]
pub struct Host {
    pub id: String,
    pub label: String,
    /// Address (or host name for extra hosts).
    pub host: String,
    /// Local baseline (the router).
    pub local: bool,
    /// Position on the ISP route (0 = not a route hop).
    pub hop: u8,
    /// Hops that only answer expiring pings: ping `target` with this TTL (0 = normal ping).
    pub ttl: u8,
    pub target: String,
    /// Which route(s) the hop is on: "google", "cloudflare".
    pub paths: Vec<String>,
    pub note: String,
    /// Added by the user.
    pub extra: bool,
}

impl Host {
    pub fn on_path(&self, p: &str) -> bool {
        self.paths.iter().any(|x| x == p)
    }
}

fn main_host(id: &str, label: &str, host: &str) -> Host {
    Host { id: id.into(), label: label.into(), host: host.into(), local: false, hop: 0, ttl: 0, target: String::new(), paths: vec![], note: String::new(), extra: false }
}

pub const GOOGLE: usize = 0;
pub const CLOUDFLARE: usize = 1;
pub const ROUTER: usize = 2;
pub const GOOGLE_IP: &str = "8.8.8.8";
pub const CLOUDFLARE_IP: &str = "1.1.1.1";

/// ISP-side addresses: private ranges and carrier-grade NAT (100.64.0.0/10).
pub fn is_isp_internal(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    ip.is_private() || (o[0] == 100 && (64..128).contains(&o[1]))
}

/// A plain-language note for a route hop.
fn hop_note(h: &RouteHop, all: &[RouteHop]) -> String {
    let ip: Option<Ipv4Addr> = h.addr.parse().ok();
    let first = all.iter().map(|x| x.ttl).min() == Some(h.ttl);
    let internal = ip.is_some_and(is_isp_internal);
    let next_public = all.iter().any(|x| x.ttl == h.ttl + 1 && (x.path == h.path || x.path == "both" || h.path == "both") && x.addr.parse().ok().is_some_and(|a: Ipv4Addr| !is_isp_internal(a)));
    if first {
        "ISP gateway".into()
    } else if internal && next_public {
        "ISP edge (last ISP device)".into()
    } else if internal {
        "ISP network".into()
    } else {
        "Outside the ISP".into()
    }
}

/// Id and label for a route hop: shared hops are "hopN", single-route ones "hopN · Google" / "cfN · Cloudflare".
pub fn hop_id(h: &RouteHop) -> (String, String) {
    match h.path.as_str() {
        "cloudflare" => (format!("cf{}", h.ttl), format!("Hop {} · Cloudflare", h.ttl)),
        "google" => (format!("hop{}", h.ttl), format!("Hop {} · Google", h.ttl)),
        _ => (format!("hop{}", h.ttl), format!("Hop {}", h.ttl)),
    }
}

/// Everything to ping, in display order: Google, Cloudflare, router, extra hosts, then route hops in path order.
pub fn build(settings: &Settings, route: &Route) -> Vec<Host> {
    let mut v = vec![
        main_host("google", "Google", GOOGLE_IP),
        main_host("cloudflare", "Cloudflare", CLOUDFLARE_IP),
        Host { local: true, ..main_host("router", "Router", &settings.router) },
    ];
    for e in &settings.extra {
        if e.id.is_empty() || e.address.trim().is_empty() || v.iter().any(|h| h.id == e.id) {
            continue;
        }
        v.push(Host { extra: true, ..main_host(&e.id, &e.label, e.address.trim()) });
    }
    let mut hops = route.hops.clone();
    hops.sort_by_key(|h| (h.ttl, match h.path.as_str() { "both" => 0, "google" => 1, _ => 2 }));
    for h in &hops {
        let (id, label) = hop_id(h);
        if v.iter().any(|x| x.id == id) {
            continue;
        }
        let paths = match h.path.as_str() {
            "google" => vec!["google".to_string()],
            "cloudflare" => vec!["cloudflare".to_string()],
            _ => vec!["google".to_string(), "cloudflare".to_string()],
        };
        let target = if h.path == "cloudflare" { CLOUDFLARE_IP } else { GOOGLE_IP };
        v.push(Host {
            id,
            label,
            host: h.addr.clone(),
            local: false,
            hop: h.ttl,
            ttl: if h.direct { 0 } else { h.ttl },
            target: if h.direct { String::new() } else { target.into() },
            paths,
            note: hop_note(h, &hops),
            extra: false,
        });
    }
    v
}

static HOSTS: OnceLock<Vec<Host>> = OnceLock::new();
static KEEP_DAYS_: AtomicI64 = AtomicI64::new(90);

/// Set the host list and retention for this run (once, at start).
pub fn init(hosts: Vec<Host>, keep_days: i64) {
    let _ = HOSTS.set(hosts);
    KEEP_DAYS_.store(keep_days, Relaxed);
}

pub fn hosts() -> &'static [Host] {
    HOSTS.get_or_init(|| {
        #[cfg(test)]
        let route = Route::example();
        #[cfg(not(test))]
        let route = Route::default();
        build(&Settings::default(), &route)
    })
}

pub fn nh() -> usize {
    hosts().len()
}

pub fn host_index(id: &str) -> Option<usize> {
    hosts().iter().position(|h| h.id == id)
}

pub fn keep_days() -> i64 {
    KEEP_DAYS_.load(Relaxed)
}

pub fn keep_ms() -> i64 {
    keep_days() * 24 * 3600 * 1000
}

pub const INTERVAL_MS: i64 = 1000;
pub const TIMEOUT_MS: u32 = 2000;
pub const WIFI_EVERY_MS: i64 = 5000;
pub const DNS_EVERY_MS: i64 = 10000;
pub const DNS_TEST_HOST: &str = "google.com";
pub const TARGET_BUCKETS: i64 = 360;
/// Anything above 10 Gbps is a counter reset, not real traffic (bytes/s).
pub const MAX_RATE: f64 = 10e9 / 8.0;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_route_gives_hosts_in_order() {
        let v = build(&Settings::default(), &Route::example());
        let ids: Vec<&str> = v.iter().map(|h| h.id.as_str()).collect();
        assert_eq!(ids, ["google", "cloudflare", "router", "hop2", "hop3", "cf3", "hop4", "hop5", "hop6", "hop7", "hop8", "cf8"]);
        let h3 = &v[4];
        assert_eq!((h3.label.as_str(), h3.ttl, h3.target.as_str(), h3.host.as_str()), ("Hop 3 · Google", 3, "8.8.8.8", "10.0.3.1"));
        let cf3 = &v[5];
        assert_eq!((cf3.ttl, cf3.target.as_str()), (3, "1.1.1.1"));
        assert_eq!((v[3].ttl, v[3].note.as_str()), (0, "ISP gateway"));
        assert_eq!(v[9].note, "ISP edge (last ISP device)");
        assert_eq!((v[10].ttl, v[10].label.as_str(), v[10].note.as_str()), (0, "Hop 8 · Google", "Outside the ISP"));
        assert!(v[6].on_path("google") && v[6].on_path("cloudflare"));
    }

    #[test]
    fn extra_hosts_come_after_the_router() {
        let mut s = Settings::default();
        s.extra.push(crate::settings::ExtraHost { id: "x-nas".into(), label: "NAS".into(), address: "192.168.100.20".into() });
        let v = build(&s, &Route::example());
        assert_eq!((v[3].id.as_str(), v[3].extra, v[3].hop), ("x-nas", true, 0));
    }
}
