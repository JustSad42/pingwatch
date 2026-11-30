//! Everything the window shows for one time range: a port of server.js `buildData`.

use std::sync::atomic::Ordering::Relaxed;

use crate::config::*;
use crate::store::{dec_ms, is_spike, tenths, Event, Shared, WifiInfo};

#[derive(Clone, Copy, Default, Debug)]
pub struct Bucket {
    pub t: i64,
    pub avg: Option<f64>,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub sent: u32,
    pub lost: u32,
    pub sp: u32,
}

#[derive(Clone, Copy, Default, Debug)]
pub struct Last60 {
    pub sent: u32,
    pub lost: u32,
    pub spikes: u32,
    pub streak: u32,
}

/// How far back the banner looks for spikes (loss and outages use the last 60 seconds).
pub const SPIKE_WINDOW_MS: i64 = 600_000;

/// Spikes in the last SPIKE_WINDOW_MS, counted in seconds that had one.
#[derive(Clone, Copy, Default, Debug)]
pub struct Spikes {
    pub router: u32,
    /// Router spikes within 2 s of a Google or Cloudflare spike.
    pub router_matched: u32,
    pub router_last: Option<i64>,
    /// Google or Cloudflare.
    pub beyond: u32,
    pub beyond_last: Option<i64>,
    /// Seconds beyond the router while this PC was moving a lot of data, and the most it moved (bytes/s).
    pub busy: u32,
    pub busy_max: f64,
}

#[derive(Clone, Default, Debug)]
pub struct HostStats {
    pub current: Option<f64>,
    pub last_at: Option<i64>,
    pub sent: u32,
    pub lost: u32,
    pub loss_pct: f64,
    pub avg: Option<f64>,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub p95: Option<f64>,
    pub jitter: Option<f64>,
    pub spikes: u32,
    pub last60: Last60,
}

/// For a route hop: its median, and per route (google, cloudflare) how many of the route end's bad
/// seconds had this hop slow too (matched, compared).
#[derive(Clone, Default, Debug)]
pub struct HopMatch {
    pub median: f64,
    pub per_path: [Option<(u32, u32)>; 2],
}

#[derive(Clone, Default, Debug)]
pub struct Route {
    pub bad: [usize; 2],
    pub hops: Vec<Option<HopMatch>>,
}

#[derive(Clone, Copy, Default, Debug)]
pub struct NetBucket {
    pub rx: Option<(f64, f64)>,
    pub tx: Option<(f64, f64)>,
    pub e: Option<(f64, f64)>,
}

#[derive(Clone, Default, Debug)]
pub struct NetStats {
    pub available: bool,
    pub adapter: Option<String>,
    pub rx: Option<f64>,
    pub tx: Option<f64>,
    pub peak_rx: f64,
    pub peak_tx: f64,
    pub avg_rx: Option<f64>,
    pub avg_tx: Option<f64>,
    pub bytes_rx: f64,
    pub bytes_tx: f64,
    pub errors: u64,
    pub peak24: f64,
}

#[derive(Clone, Default, Debug)]
pub struct WifiStats {
    pub connected: bool,
    pub info: Option<WifiInfo>,
    pub avg: Option<f64>,
    pub min: Option<f64>,
    pub has_history: bool,
}

#[derive(Clone, Copy, Default, Debug)]
pub struct DnsBucket {
    pub avg: Option<f64>,
    pub max: Option<f64>,
    pub fail: Option<f64>,
}

#[derive(Clone, Default, Debug)]
pub struct DnsStats {
    pub server: Option<String>,
    pub current: Option<f64>,
    pub last_at: Option<i64>,
    pub avg: Option<f64>,
    pub p95: Option<f64>,
    pub max: Option<f64>,
    pub lookups: u32,
    pub fails: u32,
    pub last60_fails: u32,
    pub last60_max: f64,
}

#[derive(Clone, Default, Debug)]
pub struct View {
    pub now: i64,
    pub from: i64,
    pub to: i64,
    pub live: bool,
    pub bucket_ms: i64,
    pub start: i64,
    pub n: usize,
    pub ips: Vec<Option<String>>,
    pub series: Vec<Vec<Bucket>>,
    pub stats: Vec<HostStats>,
    pub route: Route,
    pub net_series: Vec<NetBucket>,
    pub net: NetStats,
    pub wifi_series: Vec<Option<f64>>,
    pub wifi: WifiStats,
    pub dns_series: Vec<DnsBucket>,
    pub dns: DnsStats,
    pub spikes: Spikes,
    pub exit_node: bool,
    pub events: Vec<Event>,
    pub uptime_sec: i64,
}

/// What range to show: the last `secs` seconds (live), or a fixed window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Live(i64),
    Custom(i64, i64),
}

/// The window for a mode, clamped like server.js's /api/data.
pub fn resolve(mode: Mode, now: i64) -> (i64, i64, bool) {
    match mode {
        Mode::Live(r) => {
            let r = r.clamp(60, keep_ms() / 1000);
            (now - r * 1000, now, true)
        }
        Mode::Custom(qf, qt) => {
            let mut to = now.min(qt);
            let from = (now - keep_ms()).max(qf.min(to - 60000));
            if to - from < 60000 {
                to = now.min(from + 60000);
            }
            (from, to, false)
        }
    }
}

/// Seconds whose slot time (sec * 1000) lies in [from, to], up to the newest written second.
fn secs(shared: &Shared, from: i64, to: i64) -> std::ops::RangeInclusive<i64> {
    let newest = shared.newest.load(Relaxed);
    let a = from.div_euclid(1000) + if from.rem_euclid(1000) == 0 { 0 } else { 1 };
    let b = to.div_euclid(1000).min(newest);
    let a = a.max(b - keep_ms() / 1000);
    a..=b
}

/// k-th smallest (0-based) from a histogram of tenths of a ms.
fn kth(hist: &[u32], k: u64) -> f64 {
    let mut seen = 0u64;
    for (i, &c) in hist.iter().enumerate() {
        seen += c as u64;
        if seen > k {
            return i as f64 / 10.0;
        }
    }
    0.0
}

pub fn build(shared: &Shared, from: i64, to: i64, live: bool, now: i64) -> View {
    let g = &shared.grid;
    let range = to - from;
    let bucket_ms = INTERVAL_MS.max(((range as f64 / TARGET_BUCKETS as f64 / 1000.0).ceil() as i64) * 1000);
    let start = from.div_euclid(bucket_ms) * bucket_ms;
    let n = 1.max(((to - start) as f64 / bucket_ms as f64).ceil() as usize);
    let bk = |t: i64| (((t - start) / bucket_ms) as usize).min(n - 1);
    let range_secs = secs(shared, from, to);
    let last60_secs = secs(shared, now - 60000, now);

    let (live_hosts, events, net_live, wifi_live, dns_live, has_net, exit_node): (Vec<_>, Vec<Event>, _, _, _, bool, bool) = {
        let st = shared.lock();
        (
            st.hosts.iter().map(|h| (h.ip.clone(), h.last, h.streak())).collect(),
            st.events.iter().filter(|e| e.end >= from && e.t <= to).cloned().collect(),
            (st.net.adapter.clone(), st.net.last_sample, st.net.last.is_some()),
            (st.wifi.info.clone(), st.wifi.last_at),
            (st.dns.server.clone(), st.dns.last),
            st.has_net,
            st.exit_node,
        )
    };

    let mut v = View { now, from, to, live, bucket_ms, start, n, ..Default::default() };
    v.ips = live_hosts.iter().map(|x| x.0.clone()).collect();
    let mut hist = vec![0u32; 32768];
    let mut bad: [Vec<i64>; 2] = [vec![], vec![]];
    let mut medians: Vec<Option<f64>> = vec![None; nh()];

    for h in 0..nh() {
        let a = g.host(h);
        let mut b = vec![Bucket::default(); n];
        let mut sums = vec![0f64; n];
        for (i, x) in b.iter_mut().enumerate() {
            x.t = start + i as i64 * bucket_ms;
        }
        hist.iter_mut().for_each(|c| *c = 0);
        let (mut sent, mut lost, mut spikes, mut ok) = (0u32, 0u32, 0u32, 0u64);
        let (mut sum, mut mn, mut mx) = (0f64, f64::INFINITY, f64::NEG_INFINITY);
        let (mut jsum, mut jn, mut prev) = (0f64, 0u32, None::<f64>);
        for sec in range_secs.clone() {
            let c = a[g.slot(sec)].load(Relaxed);
            let Some(r) = dec_ms(c) else { continue };
            let k = bk(sec * 1000);
            let x = &mut b[k];
            x.sent += 1;
            sent += 1;
            let Some(r) = r else {
                x.lost += 1;
                lost += 1;
                prev = None;
                if h == GOOGLE || h == CLOUDFLARE {
                    bad[h].push(sec);
                }
                continue;
            };
            sums[k] += r;
            x.min = Some(x.min.map_or(r, |m| m.min(r)));
            x.max = Some(x.max.map_or(r, |m| m.max(r)));
            if is_spike(c) {
                x.sp += 1;
                spikes += 1;
                if h == GOOGLE || h == CLOUDFLARE {
                    bad[h].push(sec);
                }
            }
            hist[tenths(c)] += 1;
            ok += 1;
            sum += r;
            mn = mn.min(r);
            mx = mx.max(r);
            if let Some(p) = prev {
                jsum += (r - p).abs();
                jn += 1;
            }
            prev = Some(r);
        }
        for (i, x) in b.iter_mut().enumerate() {
            if x.sent > x.lost {
                x.avg = Some((sums[i] / (x.sent - x.lost) as f64 * 10.0).round() / 10.0);
            } else {
                x.min = None;
                x.max = None;
            }
        }
        let mut l60 = Last60 { streak: live_hosts[h].2, ..Default::default() };
        for sec in last60_secs.clone() {
            let c = a[g.slot(sec)].load(Relaxed);
            match dec_ms(c) {
                None => {}
                Some(None) => {
                    l60.sent += 1;
                    l60.lost += 1;
                }
                Some(Some(_)) => {
                    l60.sent += 1;
                    if is_spike(c) {
                        l60.spikes += 1;
                    }
                }
            }
        }
        let last = live_hosts[h].1;
        if ok > 0 {
            medians[h] = Some(kth(&hist, ok / 2));
        }
        v.stats.push(HostStats {
            current: last.and_then(|l| l.1),
            last_at: last.map(|l| l.0),
            sent,
            lost,
            loss_pct: if sent > 0 { lost as f64 / sent as f64 * 100.0 } else { 0.0 },
            avg: (ok > 0).then(|| sum / ok as f64),
            min: (ok > 0).then_some(mn),
            max: (ok > 0).then_some(mx),
            p95: (ok > 0).then(|| kth(&hist, ((ok as f64 * 0.95).floor() as u64).min(ok - 1))),
            jitter: (jn > 0).then(|| jsum / jn as f64),
            spikes,
            last60: l60,
        });
        v.series.push(b);
    }

    // which hop the route's trouble starts at
    let newest = shared.newest.load(Relaxed);
    v.route.bad = [bad[0].len(), bad[1].len()];
    for (h, host) in hosts().iter().enumerate() {
        if host.hop == 0 {
            v.route.hops.push(None);
            continue;
        }
        let Some(med) = medians[h] else {
            v.route.hops.push(None);
            continue;
        };
        let a = g.host(h);
        let mut m = HopMatch { median: med, per_path: [None, None] };
        for (pi, p) in ["google", "cloudflare"].iter().enumerate() {
            if !host.on_path(p) {
                continue;
            }
            let (mut hit, mut seen) = (0u32, 0u32);
            for &t in &bad[pi] {
                let (mut any, mut slow) = (false, false);
                for s in (t - 1)..=(t + 1).min(newest) {
                    match dec_ms(a[g.slot(s)].load(Relaxed)) {
                        None => {}
                        Some(r) => {
                            any = true;
                            if r.is_none_or(|r| r >= med + 30.0) {
                                slow = true;
                            }
                        }
                    }
                }
                if any {
                    seen += 1;
                    if slow {
                        hit += 1;
                    }
                }
            }
            m.per_path[pi] = Some((hit, seen));
        }
        v.route.hops.push(Some(m));
    }

    // network usage
    let mut nb_acc = vec![[(0f64, 0u32, f64::NEG_INFINITY); 3]; n];
    let (mut count, mut sum_rx, mut sum_tx, mut peak_rx, mut peak_tx, mut bytes_rx, mut bytes_tx, mut errors) = (0u32, 0f64, 0f64, 0f64, 0f64, 0f64, 0f64, 0f64);
    for sec in range_secs.clone() {
        let Some((rx, tx, e)) = g.net_at(g.slot(sec)) else { continue };
        let acc = &mut nb_acc[bk(sec * 1000)];
        for (j, val) in [rx, tx, e].into_iter().enumerate() {
            acc[j].0 += val;
            acc[j].1 += 1;
            acc[j].2 = acc[j].2.max(val);
        }
        count += 1;
        sum_rx += rx;
        sum_tx += tx;
        peak_rx = peak_rx.max(rx);
        peak_tx = peak_tx.max(tx);
        bytes_rx += rx; // one slot = one second
        bytes_tx += tx;
        errors += e;
    }
    v.net_series = nb_acc
        .iter()
        .map(|a| {
            let f = |x: (f64, u32, f64)| (x.1 > 0).then(|| (x.0 / x.1 as f64, x.2));
            NetBucket { rx: f(a[0]), tx: f(a[1]), e: f(a[2]) }
        })
        .collect();
    let mut peak24 = 0f64;
    for sec in secs(shared, now - 86_400_000, now) {
        if let Some((rx, tx, ..)) = g.net_at(g.slot(sec)) {
            peak24 = peak24.max(rx).max(tx);
        }
    }
    let (adapter, last_net, counting) = net_live;
    let fresh = last_net.filter(|l| now - l.0 < 5000);
    v.net = NetStats {
        available: has_net || counting,
        adapter,
        rx: fresh.map(|l| l.1),
        tx: fresh.map(|l| l.2),
        peak_rx,
        peak_tx,
        avg_rx: (count > 0).then(|| sum_rx / count as f64),
        avg_tx: (count > 0).then(|| sum_tx / count as f64),
        bytes_rx,
        bytes_tx,
        errors: errors.round() as u64,
        peak24,
    };

    // Wi-Fi
    let mut w_acc = vec![(0f64, 0u32); n];
    let (mut wsum, mut wcount, mut wmin) = (0f64, 0u32, f64::INFINITY);
    for sec in range_secs.clone() {
        let c = g.wifi()[g.slot(sec)].load(Relaxed);
        if c == 0 {
            continue;
        }
        let s = (c - 1) as f64;
        let a = &mut w_acc[bk(sec * 1000)];
        a.0 += s;
        a.1 += 1;
        wsum += s;
        wcount += 1;
        wmin = wmin.min(s);
    }
    v.wifi_series = w_acc.iter().map(|a| (a.1 > 0).then(|| a.0 / a.1 as f64)).collect();
    let (info, last_at) = wifi_live;
    v.wifi = WifiStats {
        connected: info.is_some() && now - last_at < 15000,
        info,
        avg: (wcount > 0).then(|| wsum / wcount as f64),
        min: (wcount > 0).then_some(wmin),
        has_history: wcount > 0,
    };

    // DNS
    let mut d_acc = vec![(0f64, 0u32, f64::NEG_INFINITY, 0u32, 0u32); n]; // sum, ok, max, count, fails
    let mut d_ok: Vec<f64> = vec![];
    let mut lookups = 0u32;
    for sec in range_secs.clone() {
        let Some(ms) = dec_ms(g.dns()[g.slot(sec)].load(Relaxed)) else { continue };
        lookups += 1;
        let a = &mut d_acc[bk(sec * 1000)];
        a.3 += 1;
        match ms {
            Some(m) => {
                a.0 += m;
                a.1 += 1;
                a.2 = a.2.max(m);
                d_ok.push(m);
            }
            None => a.4 += 1,
        }
    }
    v.dns_series = d_acc
        .iter()
        .map(|a| DnsBucket {
            avg: (a.1 > 0).then(|| a.0 / a.1 as f64),
            max: (a.1 > 0).then_some(a.2),
            fail: (a.3 > 0).then(|| a.4 as f64 / a.3 as f64),
        })
        .collect();
    d_ok.sort_by(|a, b| a.total_cmp(b));
    let (mut l60_fails, mut l60_max) = (0u32, 0f64);
    for sec in last60_secs {
        match dec_ms(g.dns()[g.slot(sec)].load(Relaxed)) {
            None => {}
            Some(None) => l60_fails += 1,
            Some(Some(m)) => l60_max = l60_max.max(m),
        }
    }
    let (server, last_dns) = dns_live;
    let pct = |s: &[f64], p: f64| (!s.is_empty()).then(|| s[((s.len() as f64 * p).floor() as usize).min(s.len() - 1)]);
    v.dns = DnsStats {
        server,
        current: last_dns.and_then(|l| l.1),
        last_at: last_dns.map(|l| l.0),
        avg: (!d_ok.is_empty()).then(|| d_ok.iter().sum::<f64>() / d_ok.len() as f64),
        p95: pct(&d_ok, 0.95),
        max: d_ok.last().copied(),
        lookups,
        fails: lookups - d_ok.len() as u32,
        last60_fails: l60_fails,
        last60_max: l60_max,
    };

    v.spikes = recent_spikes(shared, now, v.net.peak24);
    v.exit_node = exit_node;

    let skip = events.len().saturating_sub(150);
    v.events = events.into_iter().skip(skip).rev().collect();
    v.uptime_sec = (now - shared.started_at) / 1000;
    v
}

fn recent_spikes(shared: &Shared, now: i64, peak24: f64) -> Spikes {
    let g = &shared.grid;
    let newest = shared.newest.load(Relaxed);
    let spiked = |h: usize, s: i64| s <= newest && is_spike(g.host(h)[g.slot(s)].load(Relaxed));
    let beyond = |s: i64| spiked(GOOGLE, s) || spiked(CLOUDFLARE, s);
    let mut r = Spikes::default();
    for s in secs(shared, now - SPIKE_WINDOW_MS, now) {
        if spiked(ROUTER, s) {
            r.router += 1;
            r.router_last = Some(s * 1000);
            if (s - 2..=s + 2).any(beyond) {
                r.router_matched += 1;
            }
        }
        if beyond(s) {
            r.beyond += 1;
            r.beyond_last = Some(s * 1000);
            let rate = (s - 1..=s + 1).filter(|&x| x <= newest).filter_map(|x| g.net_at(g.slot(x))).fold(0f64, |m, (rx, tx, _)| m.max(rx).max(tx));
            if to_mbps(rate) > 5.0 && peak24 > 0.0 && rate >= 0.5 * peak24 {
                r.busy += 1;
                r.busy_max = r.busy_max.max(rate);
            }
        }
    }
    r
}

// ---------------------------------------------------------------- status & diagnosis (from index.html)

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Level {
    Good,
    Warning,
    Serious,
    Critical,
}

pub struct Status {
    pub label: &'static str,
    pub icon: &'static str,
    pub level: Level,
}

pub fn host_status(st: &HostStats) -> Status {
    let l = st.last60;
    let s = |label, icon, level| Status { label, icon, level };
    if l.streak >= 3 {
        s("Offline", "✕", Level::Critical)
    } else if l.sent > 0 && l.lost as f64 / l.sent as f64 >= 0.05 {
        s("Packet loss", "✕", Level::Critical)
    } else if l.lost > 0 {
        s("Some loss", "!", Level::Serious)
    } else if l.spikes > 0 {
        s("Spiking", "▲", Level::Warning)
    } else if st.current.is_some_and(|c| c > 150.0) {
        s("High ping", "▲", Level::Warning)
    } else {
        s("Good", "●", Level::Good)
    }
}

pub struct Diagnosis {
    pub level: Level,
    pub icon: &'static str,
    pub title: String,
    pub msg: String,
}

pub fn to_mbps(bps: f64) -> f64 {
    bps * 8.0 / 1e6
}

pub fn fmt_ms(v: Option<f64>) -> String {
    match v {
        None => "–".into(),
        Some(v) if v < 1.0 => "<1".into(),
        Some(v) if v < 10.0 => {
            let s = format!("{v:.1}");
            s.trim_end_matches(".0").to_string()
        }
        Some(v) => format!("{}", v.round() as i64),
    }
}

pub fn fmt_mbps(v: Option<f64>) -> String {
    match v {
        None => "–".into(),
        Some(v) if v >= 100.0 => format!("{}", v.round() as i64),
        Some(v) if v >= 1.0 => format!("{v:.1}"),
        Some(v) if v >= 0.01 => format!("{v:.2}"),
        Some(v) if v > 0.0 => "<0.01".into(),
        _ => "0".into(),
    }
}

/// Uses the router as a baseline to say where a problem most likely is: outages and loss over the last
/// 60 seconds, spikes over the last 10 minutes.
pub fn diagnose(v: &View) -> Diagnosis {
    let mut d = diagnose_path(v);
    if v.exit_node {
        d.msg += " Using a Tailscale exit node, so Google and Cloudflare also include the tunnel and the exit server.";
    }
    d
}

fn diagnose_path(v: &View) -> Diagnosis {
    let r = v.stats[ROUTER].last60;
    let inet = [v.stats[GOOGLE].last60, v.stats[CLOUDFLARE].last60];
    let (nn, d, w) = (&v.net, &v.dns, &v.wifi);
    let weak = match &w.info {
        Some(i) if w.connected && i.signal < 50 => format!(" Your Wi-Fi signal is weak ({}%).", i.signal),
        _ => String::new(),
    };
    let dg = |level, icon, title: &str, msg: String| Diagnosis { level, icon, title: title.into(), msg };
    let plural = |n: u32| if n > 1 { "s" } else { "" };
    if r.sent == 0 {
        return dg(Level::Serious, "…", "Waiting", "Collecting the first pings.".into());
    }
    if r.streak >= 3 {
        return dg(Level::Critical, "✕", "Can't reach your router", format!("The problem is between this PC and the router: check the cable or Wi-Fi, and the network adapter.{weak}"));
    }
    if r.lost > 0 {
        return dg(
            Level::Serious,
            "!",
            "Local network problem",
            format!("Your router dropped {} ping{} too, so the issue is inside your home network (cable, Wi-Fi or router), not your ISP.{weak}", r.lost, plural(r.lost)),
        );
    }
    if inet.iter().all(|l| l.streak >= 3) {
        return dg(Level::Critical, "✕", "Internet is down", "Your router answers but nothing beyond it does. Likely an ISP outage or a modem problem.".into());
    }
    if inet.iter().any(|l| l.lost > 0) {
        return dg(Level::Serious, "!", "Packet loss beyond your router", "Your home network is fine (the router isn't dropping anything), so the loss is at your ISP or further out.".into());
    }
    if d.last60_fails > 0 {
        return dg(
            Level::Serious,
            "!",
            "DNS lookups failing",
            format!("{} DNS lookup{} failed in the last minute. Websites may fail to load even though ping works.", d.last60_fails, plural(d.last60_fails)),
        );
    }
    let sp = &v.spikes;
    let seen = |n: u32, last: Option<i64>| {
        let min = last.map_or(0, |t| (v.now - t) / 60000);
        let when = if min < 1 { "just now".to_string() } else { format!("{min} min ago") };
        format!(" {n} spike{} in the last 10 min, latest {when}.", plural(n))
    };
    // the router only gets the blame when it spiked on its own or together with the internet
    if sp.router > 0 && (sp.beyond == 0 || sp.router_matched > 0) {
        return dg(Level::Warning, "▲", "Router ping is spiking", format!("Latency jumps start inside your home network: local congestion or Wi-Fi interference.{weak}{}", seen(sp.router, sp.router_last)));
    }
    if sp.beyond > 0 {
        let count = seen(sp.beyond, sp.beyond_last);
        return if sp.busy * 2 > sp.beyond {
            dg(
                Level::Warning,
                "▲",
                "Spikes while your connection is busy",
                format!("Ping jumped while this PC was using up to {} Mbps. That points to bufferbloat: heavy downloads or uploads are filling the line.{count}", fmt_mbps(Some(to_mbps(sp.busy_max)))),
            )
        } else {
            dg(Level::Warning, "▲", "Ping spikes beyond your router", format!("Your home network is steady, so the spikes come from your ISP or the route to the server.{count}"))
        };
    }
    if d.last60_max > 300.0 {
        return dg(Level::Warning, "▲", "Slow DNS", format!("A DNS lookup took {} ms. Pages may be slow to start loading.", fmt_ms(Some(d.last60_max))));
    }
    if nn.errors > 0 && nn.available {
        return dg(
            Level::Warning,
            "▲",
            "Adapter errors seen",
            format!("Your network adapter logged {} errors or drops in this range. On a wired link that can mean a bad cable or port.", nn.errors),
        );
    }
    dg(Level::Good, "✓", "All good", "Router, internet and DNS are all healthy.".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{now_ms, Grid};

    #[test]
    fn stats_match_server_js() {
        let s = Shared::new(std::env::temp_dir(), Grid::anon(200_000, nh()));
        let now = (now_ms() / 1000) * 1000;
        let t0 = now - 100_000;
        {
            let mut st = s.lock();
            // 10, 20, lost, 30, 40 ... on Google
            let vals = [Some(10.0), Some(20.0), None, Some(30.0), Some(40.0)];
            for (i, r) in vals.iter().enumerate() {
                s.record_host(&mut st, GOOGLE, t0 + i as i64 * 1000, *r, false);
            }
        }
        let v = build(&s, now - 300_000, now, true, now);
        let g = &v.stats[GOOGLE];
        assert_eq!((g.sent, g.lost), (5, 1));
        assert_eq!(g.avg, Some(25.0));
        assert_eq!((g.min, g.max), (Some(10.0), Some(40.0)));
        // jitter resets after a lost ping: |20-10| and |40-30|
        assert_eq!(g.jitter, Some(10.0));
        // sorted [10,20,30,40]: index floor(4*0.95)=3
        assert_eq!(g.p95, Some(40.0));
        assert_eq!(v.bucket_ms, 1000);
        assert_eq!(v.n, 300);
        let total: u32 = v.series[GOOGLE].iter().map(|b| b.sent).sum();
        assert_eq!(total, 5);
        assert_eq!(v.route.bad[0], 1);
    }

    #[test]
    fn spikes_stay_for_ten_minutes_and_exit_switches_are_not_spikes() {
        let s = Shared::new(std::env::temp_dir(), Grid::anon(200_000, nh()));
        let now = (now_ms() / 1000) * 1000;
        let t0 = now - 400_000; // the spike is about 6 minutes old
        {
            let mut st = s.lock();
            for i in 0..400i64 {
                let t = t0 + i * 1000;
                s.record_host(&mut st, ROUTER, t, Some(0.5), false);
                let google = if i == 30 { 300.0 } else if i >= 200 { 90.0 } else { 36.0 };
                if i == 200 {
                    s.record_exit(&mut st, t, true, false);
                }
                s.record_host(&mut st, GOOGLE, t, Some(google), false);
            }
        }
        let v = build(&s, now - 60_000, now, true, now);
        assert_eq!((v.spikes.beyond, v.spikes.router), (1, 0), "only the real spike: the +54 ms step is the new normal");
        let d = diagnose(&v);
        assert_eq!(d.title, "Ping spikes beyond your router");
        assert!(d.msg.contains("1 spike in the last 10 min, latest 6 min ago") && d.msg.contains("exit node"), "{}", d.msg);
        {
            let mut st = s.lock();
            s.record_host(&mut st, GOOGLE, now, Some(250.0), false);
        }
        assert_eq!(build(&s, now - 60_000, now, true, now).spikes.beyond, 2, "spikes are still caught through the exit node");
    }

    #[test]
    fn a_lone_router_spike_does_not_hide_spikes_beyond_it() {
        let mut v = View { stats: vec![HostStats::default(); nh()], ..Default::default() };
        v.stats[ROUTER].last60.sent = 60;
        v.spikes = Spikes { router: 1, beyond: 5, ..Default::default() };
        assert_eq!(diagnose(&v).title, "Ping spikes beyond your router");
        v.spikes.router_matched = 1;
        assert_eq!(diagnose(&v).title, "Router ping is spiking");
        v.spikes = Spikes { router: 1, ..Default::default() };
        assert_eq!(diagnose(&v).title, "Router ping is spiking");
    }

    #[test]
    fn ranges() {
        let now = 1_800_000_000_000;
        assert_eq!(resolve(Mode::Live(900), now), (now - 900_000, now, true));
        assert_eq!(resolve(Mode::Live(5), now), (now - 60_000, now, true));
        assert_eq!(resolve(Mode::Custom(now - 10_000, now - 5_000), now), (now - 65_000, now - 5_000, false));
    }

    #[test]
    fn formats() {
        assert_eq!(fmt_ms(Some(0.5)), "<1");
        assert_eq!(fmt_ms(Some(4.0)), "4");
        assert_eq!(fmt_ms(Some(4.65)), "4.7");
        assert_eq!(fmt_ms(Some(38.4)), "38");
        assert_eq!(fmt_mbps(Some(0.004)), "<0.01");
        assert_eq!(fmt_mbps(Some(123.4)), "123");
    }
}
