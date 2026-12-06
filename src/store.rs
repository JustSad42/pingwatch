//! Everything PingWatch has measured.
//!
//! History on disk, in server.js's line format: `data\history.csv` (today and yesterday) plus one xz file
//! per older day in `data\history\` (see pack.rs).
//!
//! For fast range queries the samples are also kept in a one-slot-per-second ring (`Grid`) in a
//! memory-mapped cache file under %LOCALAPPDATA%\PingWatch. Windows pages it in and out as needed, so
//! PingWatch never holds months of samples in RAM. The cache is reused across restarts while the packed
//! days are unchanged; only today and yesterday are re-read from history.csv. Anything doubtful (other
//! retention, other packed files, other cache version) rebuilds it from the history files.
//!
//! Grid values are atomics: monitor threads write, the window reads without waiting on them.

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU16, AtomicU32, AtomicU64, AtomicU8, Ordering::Relaxed};
use std::sync::Mutex;

use crate::config::{host_index, hosts, keep_ms, nh, MAX_RATE};
use crate::history::{self, Line};
use crate::pack;

pub fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// Seconds in the ring: the kept history plus an hour of slack.
pub fn ring_for(keep_ms: i64) -> usize {
    (keep_ms / 1000 + 3600) as usize
}

// ---------------------------------------------------------------- sample encoding

/// Ping slot: 0 = no sample, 1 = lost, otherwise 2 + rtt in tenths of a ms. Bit 15 = spike.
pub const NONE: u16 = 0;
pub const LOST: u16 = 1;
const SPIKE: u16 = 0x8000;

pub fn enc_ms(v: Option<f64>) -> u16 {
    match v {
        None => LOST,
        Some(r) => (2.0 + (r * 10.0).round().clamp(0.0, 32000.0)) as u16,
    }
}

pub fn enc_ping(rtt: Option<f64>, spike: bool) -> u16 {
    enc_ms(rtt) | if spike && rtt.is_some() { SPIKE } else { 0 }
}

/// Some(None) = lost, Some(Some(ms)) = reply, None = no sample.
#[inline]
pub fn dec_ms(c: u16) -> Option<Option<f64>> {
    match c & !SPIKE {
        NONE => None,
        LOST => Some(None),
        v => Some(Some((v - 2) as f64 / 10.0)),
    }
}

#[inline]
pub fn is_spike(c: u16) -> bool {
    c & SPIKE != 0
}

/// Tenths of a ms for a reply code (for histograms).
#[inline]
pub fn tenths(c: u16) -> usize {
    ((c & !SPIKE) - 2) as usize
}

// ---------------------------------------------------------------- the ring

/// Host columns in the cache. Hosts keep their column across restarts; new ones take a free one.
pub const MAX_COLS: usize = 24;
const MAGIC: &[u8; 8] = b"PWGRID02";
const HEADER: usize = 4096;
const COL_IDS: usize = 256;
const COL_ID_LEN: usize = 32;

pub struct Grid {
    _map: memmap2::MmapMut,
    base: *mut u8,
    ring: usize,
    /// Host index -> column.
    cols: Vec<usize>,
    /// The cache held valid data from an earlier run.
    pub reused: bool,
}

unsafe impl Send for Grid {}
unsafe impl Sync for Grid {}

fn offsets(ring: usize) -> [usize; 6] {
    let rb = HEADER + MAX_COLS * ring * 2;
    let tb = rb + ring * 4;
    let err = tb + ring * 4;
    let dns = err + ring * 2;
    let wifi = dns + ring * 2;
    let total = wifi + ring;
    [rb, tb, err, dns, wifi, total]
}

fn read_u64(h: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(h[at..at + 8].try_into().unwrap())
}

fn col_id(h: &[u8], c: usize) -> String {
    let s = &h[COL_IDS + c * COL_ID_LEN..COL_IDS + (c + 1) * COL_ID_LEN];
    String::from_utf8_lossy(&s[..s.iter().position(|&b| b == 0).unwrap_or(COL_ID_LEN)]).into_owned()
}

impl Grid {
    /// Open the cache for these host ids, reusing it when it was built for the same retention and packed files
    /// (`packed_sig`), otherwise starting empty.
    pub fn open(path: &Path, ring: usize, ids: &[String], packed_sig: u64) -> std::io::Result<Grid> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        let total = offsets(ring)[5];
        let mut f = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path)?;
        let mut head = vec![0u8; HEADER];
        let len = f.metadata()?.len();
        let reused = len == total as u64 && f.read_exact(&mut head).is_ok() && &head[..8] == MAGIC && read_u64(&head, 8) == ring as u64 && read_u64(&head, 16) == packed_sig;
        if !reused {
            f.set_len(0)?;
            make_sparse(&f);
            f.set_len(total as u64)?;
            head = vec![0u8; HEADER];
        }
        // columns: keep each host's own, give new hosts a free (or no longer used) one and empty it
        let existing: Vec<String> = (0..MAX_COLS).map(|c| col_id(&head, c)).collect();
        let mut cols = vec![usize::MAX; ids.len()];
        for (h, id) in ids.iter().enumerate() {
            if let Some(c) = existing.iter().position(|x| x == id) {
                cols[h] = c;
            }
        }
        let mut fresh = vec![];
        for h in 0..ids.len() {
            if cols[h] != usize::MAX {
                continue;
            }
            let free = (0..MAX_COLS).find(|c| existing[*c].is_empty() && !cols.contains(c)).or_else(|| (0..MAX_COLS).find(|c| !ids.contains(&existing[*c]) && !cols.contains(c)));
            let Some(c) = free else {
                return Err(std::io::Error::other("too many hosts for the cache"));
            };
            cols[h] = c;
            fresh.push(c);
        }
        for &c in &fresh {
            if reused {
                zero_range(&f, (HEADER + c * ring * 2) as u64, (ring * 2) as u64)?;
            }
        }
        let mut map = unsafe { memmap2::MmapMut::map_mut(&f)? };
        let base = map.as_mut_ptr();
        map[..8].copy_from_slice(MAGIC);
        map[8..16].copy_from_slice(&(ring as u64).to_le_bytes());
        for c in 0..MAX_COLS {
            let id = cols.iter().position(|&x| x == c).map(|h| ids[h].clone()).unwrap_or_else(|| if reused { existing[c].clone() } else { String::new() });
            let slot = &mut map[COL_IDS + c * COL_ID_LEN..COL_IDS + (c + 1) * COL_ID_LEN];
            slot.fill(0);
            let b = id.as_bytes();
            slot[..b.len().min(COL_ID_LEN)].copy_from_slice(&b[..b.len().min(COL_ID_LEN)]);
        }
        Ok(Grid { _map: map, base, ring, cols, reused })
    }

    /// An in-memory ring (tests).
    #[cfg(test)]
    pub fn anon(ring: usize, n: usize) -> Grid {
        let mut map = memmap2::MmapMut::map_anon(offsets(ring)[5]).unwrap();
        let base = map.as_mut_ptr();
        Grid { _map: map, base, ring, cols: (0..n).collect(), reused: false }
    }

    pub fn ring(&self) -> usize {
        self.ring
    }

    #[inline]
    pub fn slot(&self, sec: i64) -> usize {
        sec.rem_euclid(self.ring as i64) as usize
    }

    fn arr<T>(&self, off: usize) -> &[T] {
        unsafe { std::slice::from_raw_parts(self.base.add(off) as *const T, self.ring) }
    }
    fn head_u64(&self, at: usize) -> &AtomicU64 {
        unsafe { &*(self.base.add(at) as *const AtomicU64) }
    }
    pub fn packed_sig(&self) -> u64 {
        self.head_u64(16).load(Relaxed)
    }
    pub fn set_packed_sig(&self, sig: u64) {
        self.head_u64(16).store(sig, Relaxed);
    }
    pub fn host(&self, h: usize) -> &[AtomicU16] {
        self.arr(HEADER + self.cols[h] * self.ring * 2)
    }
    /// Bytes received in that second (also the rate in bytes/s).
    pub fn rb(&self) -> &[AtomicU32] {
        self.arr(offsets(self.ring)[0])
    }
    pub fn tb(&self) -> &[AtomicU32] {
        self.arr(offsets(self.ring)[1])
    }
    /// 0 = no sample, else errors + 1.
    pub fn err(&self) -> &[AtomicU16] {
        self.arr(offsets(self.ring)[2])
    }
    /// Same encoding as pings: 0 none, 1 failed, else 2 + tenths of a ms.
    pub fn dns(&self) -> &[AtomicU16] {
        self.arr(offsets(self.ring)[3])
    }
    /// 0 = none, else signal % + 1.
    pub fn wifi(&self) -> &[AtomicU8] {
        self.arr(offsets(self.ring)[4])
    }

    /// Network sample at a slot: (rx bytes/s, tx bytes/s, errors) or None.
    #[inline]
    pub fn net_at(&self, i: usize) -> Option<(f64, f64, f64)> {
        let e = self.err()[i].load(Relaxed);
        if e == 0 {
            return None;
        }
        Some((self.rb()[i].load(Relaxed) as f64, self.tb()[i].load(Relaxed) as f64, (e - 1) as f64))
    }

    fn clear(&self, i: usize) {
        let z16 = |a: &[AtomicU16]| {
            if a[i].load(Relaxed) != 0 {
                a[i].store(0, Relaxed)
            }
        };
        for h in 0..self.cols.len() {
            z16(self.host(h));
        }
        z16(self.err());
        z16(self.dns());
        if self.wifi()[i].load(Relaxed) != 0 {
            self.wifi()[i].store(0, Relaxed);
        }
    }
}

/// Mark the cache file sparse so the unused part takes no disk space.
#[cfg(target_os = "windows")]
fn make_sparse(f: &File) {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Ioctl::FSCTL_SET_SPARSE;
    use windows::Win32::System::IO::DeviceIoControl;
    let mut ret = 0u32;
    unsafe {
        let _ = DeviceIoControl(HANDLE(f.as_raw_handle()), FSCTL_SET_SPARSE, None, 0, None, 0, Some(&mut ret), None);
    }
}

/// Empty a byte range of the (sparse) cache file, giving the disk space back. Only before mapping it.
#[cfg(target_os = "windows")]
fn zero_range(f: &File, from: u64, len: u64) -> std::io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Ioctl::{FILE_ZERO_DATA_INFORMATION, FSCTL_SET_ZERO_DATA};
    use windows::Win32::System::IO::DeviceIoControl;
    let info = FILE_ZERO_DATA_INFORMATION { FileOffset: from as i64, BeyondFinalZero: (from + len) as i64 };
    let mut ret = 0u32;
    unsafe {
        let _ = DeviceIoControl(
            HANDLE(f.as_raw_handle()),
            FSCTL_SET_ZERO_DATA,
            Some(&info as *const _ as *const _),
            std::mem::size_of::<FILE_ZERO_DATA_INFORMATION>() as u32,
            None,
            0,
            Some(&mut ret),
            None,
        );
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn make_sparse(_: &File) {} // Extending a file with set_len already creates a sparse range.

#[cfg(target_os = "macos")]
fn zero_range(f: &File, mut from: u64, mut len: u64) -> std::io::Result<()> {
    use std::os::unix::fs::FileExt;

    let zeros = [0; 64 * 1024];
    while len > 0 {
        let n = len.min(zeros.len() as u64);
        f.write_all_at(&zeros[..n as usize], from)?;
        len -= n;
        from += n;
    }
    Ok(())
}

// ---------------------------------------------------------------- live state

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventKind {
    Spike,
    Loss,
    Dns,
    /// The ISP route changed (host = nh()).
    Route,
    /// A Tailscale exit node came into or went out of use (host = nh()).
    Exit,
}

/// A run of spikes or lost pings on one host, or a failed DNS lookup. `host` is nh() for DNS and route.
#[derive(Clone, Debug)]
pub struct Event {
    pub id: u64,
    pub kind: EventKind,
    pub host: usize,
    pub t: i64,
    pub end: i64,
    pub count: u32,
    pub peak: f64,
    pub base: f64,
    pub text: String,
}

impl Event {
    fn new(kind: EventKind, host: usize, t: i64) -> Event {
        Event { id: 0, kind, host, t, end: t, count: 1, peak: 0.0, base: 0.0, text: String::new() }
    }
}

#[derive(Default)]
pub struct HostLive {
    recent: VecDeque<f64>,
    loss_run: Option<Event>,
    spike_run: Option<Event>,
    pub ip: Option<String>,
    pub last: Option<(i64, Option<f64>)>,
    last_t: i64,
}

impl HostLive {
    /// Consecutive lost pings right now.
    pub fn streak(&self) -> u32 {
        self.loss_run.as_ref().map_or(0, |e| e.count)
    }
}

#[derive(Clone, Debug, Default)]
pub struct WifiInfo {
    pub ssid: String,
    pub signal: u32,
    pub channel: Option<u32>,
    pub band: Option<String>,
    pub radio: Option<String>,
    pub rx_rate: Option<f64>,
    pub tx_rate: Option<f64>,
}

#[derive(Default)]
pub struct NetLive {
    /// Previous counters: rx bytes, tx bytes, errors, time.
    pub last: Option<(u64, u64, u64, i64)>,
    pub adapter: Option<String>,
    /// Last recorded sample: time, rx, tx.
    pub last_sample: Option<(i64, f64, f64)>,
    last_t: i64,
}

#[derive(Default)]
pub struct WifiLive {
    pub info: Option<WifiInfo>,
    pub last_at: i64,
    last_t: i64,
}

#[derive(Default)]
pub struct DnsLive {
    pub server: Option<String>,
    pub last: Option<(i64, Option<f64>)>,
    last_t: i64,
}

/// Appends to history.csv. While the file is being packed, lines wait in `pending`.
struct Writer {
    file: Option<BufWriter<File>>,
    pending: Option<Vec<String>>,
}

impl Writer {
    fn line(&mut self, s: String) {
        if let Some(p) = &mut self.pending {
            p.push(s);
        } else if let Some(f) = &mut self.file {
            let _ = f.write_all(s.as_bytes());
            let _ = f.write_all(b"\n");
        }
    }
}

pub struct State {
    pub hosts: Vec<HostLive>,
    /// Internet traffic goes through a Tailscale exit node.
    pub exit_node: bool,
    /// Resolved addresses for hosts given by name (extra hosts).
    pub resolved: Vec<Option<std::net::Ipv4Addr>>,
    pub events: VecDeque<Event>,
    next_event: u64,
    pub net: NetLive,
    pub wifi: WifiLive,
    pub dns: DnsLive,
    writer: Writer,
    /// Oldest time in history.csv.
    oldest_t: i64,
    pub has_net: bool,
}

pub struct Shared {
    pub grid: Grid,
    /// Newest second written to the grid. Readers stop here (later slots may still hold old values).
    pub newest: AtomicI64,
    pub st: Mutex<State>,
    pub ready: AtomicBool,
    pub quitting: AtomicBool,
    pub started_at: i64,
    pub data_dir: PathBuf,
}

fn median(v: &VecDeque<f64>) -> f64 {
    let mut s: Vec<f64> = v.iter().copied().collect();
    s.sort_by(|a, b| a.total_cmp(b));
    let m = s.len() / 2;
    if s.len() % 2 == 1 {
        s[m]
    } else {
        (s[m - 1] + s[m]) / 2.0
    }
}

impl Shared {
    pub fn new(data_dir: PathBuf, grid: Grid) -> Shared {
        let n = nh();
        Shared {
            grid,
            // a new grid is all empty, so nothing up to now needs clearing (load handles a reused one)
            newest: AtomicI64::new(now_ms().div_euclid(1000)),
            st: Mutex::new(State {
                hosts: (0..n).map(|_| HostLive::default()).collect(),
                exit_node: false,
                resolved: vec![None; n],
                events: VecDeque::new(),
                next_event: 1,
                net: NetLive::default(),
                wifi: WifiLive::default(),
                dns: DnsLive::default(),
                writer: Writer { file: None, pending: None },
                oldest_t: i64::MAX,
                has_net: false,
            }),
            ready: AtomicBool::new(false),
            quitting: AtomicBool::new(false),
            started_at: now_ms(),
            data_dir,
        }
    }

    pub fn history_path(&self) -> PathBuf {
        self.data_dir.join("history.csv")
    }

    pub fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.st.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Before writing second `sec`: empty the slots between the last written second and it, so readers
    /// never see a stale value in a gap (PC asleep, app closed).
    fn advance(&self, sec: i64) {
        let newest = self.newest.load(Relaxed);
        if sec <= newest {
            return;
        }
        self.clear_secs(newest + 1, sec);
        self.newest.store(sec, Relaxed);
    }

    fn clear_secs(&self, from: i64, to: i64) {
        let from = from.max(to - self.grid.ring() as i64 + 1);
        for s in from..=to {
            self.grid.clear(self.grid.slot(s));
        }
    }

    pub fn push_event(st: &mut State, mut e: Event) -> u64 {
        e.id = st.next_event;
        st.next_event += 1;
        let id = e.id;
        st.events.push_back(e);
        if st.events.len() > 5000 {
            st.events.drain(..500);
        }
        id
    }

    fn update_event(st: &mut State, e: &Event) {
        if e.id == 0 {
            return;
        }
        if let Ok(i) = st.events.binary_search_by_key(&e.id, |x| x.id) {
            st.events[i] = e.clone();
        }
    }

    // ------------------------------------------------------------ recording (ports of server.js)

    /// A ping result. Spikes: at least 2x the recent median and 40 ms above it.
    pub fn record_host(&self, st: &mut State, h: usize, t: i64, rtt: Option<f64>, save: bool) {
        if t <= st.hosts[h].last_t {
            return;
        }
        let is_hop = hosts()[h].hop > 0;
        let mut spike = false;
        let mut new_events: Vec<Event> = vec![];
        let mut updates: Vec<Event> = vec![];
        {
            let s = &mut st.hosts[h];
            s.last_t = t;
            if let Some(r) = rtt {
                if s.recent.len() >= 10 {
                    let base = median(&s.recent);
                    spike = r >= (base * 2.0).max(base + 40.0);
                    if spike {
                        if let Some(ev) = &mut s.spike_run {
                            ev.end = t;
                            ev.count += 1;
                            ev.peak = ev.peak.max(r);
                            updates.push(ev.clone());
                        } else {
                            let ev = Event { peak: r, base: base.round(), ..Event::new(EventKind::Spike, h, t) };
                            s.spike_run = Some(ev.clone());
                            if !is_hop {
                                new_events.push(ev);
                            }
                        }
                    }
                }
                if !spike {
                    s.spike_run = None;
                }
                s.recent.push_back(r);
                if s.recent.len() > 60 {
                    s.recent.pop_front();
                }
                s.loss_run = None;
            } else {
                s.spike_run = None;
                if let Some(ev) = &mut s.loss_run {
                    ev.end = t;
                    ev.count += 1;
                    updates.push(ev.clone());
                } else {
                    let ev = Event::new(EventKind::Loss, h, t);
                    s.loss_run = Some(ev.clone());
                    if !is_hop {
                        new_events.push(ev);
                    }
                }
            }
            s.last = Some((t, rtt));
        }
        for e in &updates {
            Self::update_event(st, e);
        }
        for e in new_events {
            let kind = e.kind;
            let id = Self::push_event(st, e);
            let s = &mut st.hosts[h];
            let run = if kind == EventKind::Spike { &mut s.spike_run } else { &mut s.loss_run };
            if let Some(r) = run {
                r.id = id;
            }
        }
        let sec = t.div_euclid(1000);
        self.advance(sec);
        self.grid.host(h)[self.grid.slot(sec)].store(enc_ping(rtt, spike), Relaxed);
        if save {
            st.writer.line(history::host_line(t, &hosts()[h].id, rtt));
        }
    }

    /// An exit node came into or went out of use: the path changed, so every host beyond the router
    /// learns a new normal (no spikes until it has 10 pings of it).
    pub fn record_exit(&self, st: &mut State, t: i64, on: bool, save: bool) {
        if st.exit_node == on {
            return;
        }
        st.exit_node = on;
        for (h, s) in st.hosts.iter_mut().enumerate() {
            if !hosts()[h].local {
                s.recent.clear();
                s.spike_run = None;
            }
        }
        let text = if on {
            "Traffic now goes through a Tailscale exit node. Spikes are judged against the new normal; hop pings and the route check pause."
        } else {
            "Pings no longer go through a Tailscale exit node. Hop pings and the route check resumed."
        };
        Self::push_event(st, Event { text: text.into(), ..Event::new(EventKind::Exit, nh(), t) });
        if save {
            st.writer.line(history::host_line(t, history::EXIT_ID, Some(if on { 1.0 } else { 0.0 })));
        }
    }

    pub fn record_net(&self, st: &mut State, t: i64, rx: f64, tx: f64, rb: f64, tb: f64, e: f64, save: bool) {
        if !(rx <= MAX_RATE && tx <= MAX_RATE) || t <= st.net.last_t {
            return;
        }
        st.net.last_t = t;
        st.has_net = true;
        st.net.last_sample = Some((t, rx, tx));
        let sec = t.div_euclid(1000);
        self.advance(sec);
        let i = self.grid.slot(sec);
        let g = &self.grid;
        // very old lines have only the rates
        let (rb, tb) = if rb == 0.0 && tb == 0.0 { (rx, tx) } else { (rb, tb) };
        let u = |v: f64| v.clamp(0.0, u32::MAX as f64) as u32;
        let prev = g.err()[i].load(Relaxed);
        if prev != 0 {
            // two samples in one second: add them up
            g.rb()[i].store(g.rb()[i].load(Relaxed).saturating_add(u(rb)), Relaxed);
            g.tb()[i].store(g.tb()[i].load(Relaxed).saturating_add(u(tb)), Relaxed);
            g.err()[i].store(prev.saturating_add(e.clamp(0.0, 60000.0) as u16), Relaxed);
        } else {
            g.rb()[i].store(u(rb), Relaxed);
            g.tb()[i].store(u(tb), Relaxed);
            g.err()[i].store(1 + e.clamp(0.0, 60000.0) as u16, Relaxed);
        }
        if save {
            st.writer.line(history::net_line(t, rx, tx, rb, tb, e));
        }
    }

    pub fn record_wifi(&self, st: &mut State, t: i64, sig: f64, save: bool) {
        if !sig.is_finite() || t <= st.wifi.last_t {
            return;
        }
        st.wifi.last_t = t;
        let sec = t.div_euclid(1000);
        self.advance(sec);
        self.grid.wifi()[self.grid.slot(sec)].store(1 + sig.clamp(0.0, 100.0) as u8, Relaxed);
        if save {
            st.writer.line(history::wifi_line(t, sig));
        }
    }

    pub fn record_dns(&self, st: &mut State, t: i64, ms: Option<f64>, save: bool) {
        if t <= st.dns.last_t {
            return;
        }
        st.dns.last_t = t;
        st.dns.last = Some((t, ms));
        let sec = t.div_euclid(1000);
        self.advance(sec);
        self.grid.dns()[self.grid.slot(sec)].store(enc_ms(ms), Relaxed);
        if save {
            st.writer.line(history::dns_line(t, ms));
            if ms.is_none() {
                Self::push_event(st, Event::new(EventKind::Dns, nh(), t));
            }
        }
    }

    /// Network counters (bytes in/out and errors, summed over the connected adapters). Port of onNetLine.
    pub fn on_net_counters(&self, r: u64, s: u64, e: u64, name: &str, now: i64) {
        let mut st = self.lock();
        if Some(name) != st.net.adapter.as_deref() {
            st.net.last = None;
        }
        if !name.is_empty() {
            st.net.adapter = Some(name.to_string());
        }
        if let Some((lr, ls, le, lt)) = st.net.last {
            if r >= lr && s >= ls {
                let dt = (now - lt) as f64 / 1000.0;
                if dt > 0.3 {
                    let (rb, tb) = ((r - lr) as f64, (s - ls) as f64);
                    self.record_net(&mut st, now, rb / dt, tb / dt, rb, tb, e.saturating_sub(le) as f64, true);
                }
            }
        }
        st.net.last = Some((r, s, e, now));
    }

    /// history.csv is being packed right now (new lines wait in memory).
    pub fn is_packing(&self) -> bool {
        self.lock().writer.pending.is_some()
    }

    pub fn flush(&self) {
        let mut st = self.lock();
        if let Some(f) = &mut st.writer.file {
            let _ = f.flush();
        }
    }

    // ------------------------------------------------------------ history files

    /// Fill the grid (reusing the cache when it already holds the packed days), then open history.csv for appending.
    pub fn load(&self) {
        let data = self.data_dir.clone();
        let _ = std::fs::create_dir_all(&data);
        let now = now_ms();
        let cutoff = now - keep_ms();
        let through = pack::packed_through(&data);
        let mut st = self.lock();
        if self.grid.reused {
            // packed days are already in the cache: drop what came from history.csv and read it again
            self.clear_secs(through.div_euclid(1000), now.div_euclid(1000));
            let mut evs = self.scan_events(cutoff.max(0), through);
            evs.sort_by_key(|e| e.t);
            for e in evs.drain(..) {
                Self::push_event(&mut st, e);
            }
        } else {
            for (d, p) in pack::days(&data) {
                if pack::day_start(d.succ_opt().unwrap_or(d)) <= cutoff {
                    continue;
                }
                pack::read_day(&p, |s| {
                    if let Some(line) = history::parse_line(s) {
                        if history::line_time(&line) >= cutoff {
                            self.apply(&mut st, &line);
                        }
                    }
                });
            }
        }
        let mut oldest = i64::MAX;
        if let Ok(f) = File::open(self.history_path()) {
            let mut r = BufReader::with_capacity(1 << 16, f);
            let mut buf = Vec::with_capacity(128);
            loop {
                buf.clear();
                match r.read_until(b'\n', &mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                let Ok(s) = std::str::from_utf8(&buf) else { continue };
                let Some(line) = history::parse_line(s) else { continue };
                let t = history::line_time(&line);
                oldest = oldest.min(t);
                if t >= cutoff {
                    self.apply(&mut st, &line);
                }
            }
        }
        // runs from history are not "ongoing"
        for h in st.hosts.iter_mut() {
            h.spike_run = None;
            h.loss_run = None;
        }
        let mut evs: Vec<Event> = st.events.drain(..).collect();
        evs.sort_by_key(|e| e.t);
        let skip = evs.len().saturating_sub(5000);
        st.events = evs.into_iter().skip(skip).collect();
        let mut id = 1;
        for e in st.events.iter_mut() {
            e.id = id;
            id += 1;
        }
        st.next_event = id;
        st.oldest_t = oldest;
        self.newest.fetch_max(now.div_euclid(1000), Relaxed);
        self.grid.set_packed_sig(pack::signature(&data));
        match OpenOptions::new().create(true).append(true).open(self.history_path()) {
            Ok(f) => st.writer.file = Some(BufWriter::with_capacity(1 << 14, f)),
            Err(e) => crate::log_error(&format!("open history: {e}")),
        }
    }

    fn apply(&self, st: &mut State, line: &Line) {
        match *line {
            Line::Host { t, id: history::EXIT_ID, rtt } => self.record_exit(st, t, rtt == Some(1.0), false),
            Line::Host { t, id, rtt } => {
                if let Some(h) = host_index(id) {
                    self.record_host(st, h, t, rtt, false);
                }
            }
            Line::Net { t, rx, tx, rb, tb, e } => self.record_net(st, t, rx, tx, rb, tb, e, false),
            Line::Wifi { t, sig } => self.record_wifi(st, t, sig, false),
            Line::Dns { t, ms } => self.record_dns(st, t, ms, false),
        }
    }

    /// Spike and loss events for [from, to) worked out from the grid (for days not read from text this start).
    fn scan_events(&self, from: i64, to: i64) -> Vec<Event> {
        let mut out = vec![];
        if to <= from {
            return out;
        }
        let newest = self.newest.load(Relaxed);
        let (a, b) = (from.div_euclid(1000), (to.div_euclid(1000) - 1).min(newest));
        for (h, host) in hosts().iter().enumerate() {
            if host.hop > 0 {
                continue;
            }
            let arr = self.grid.host(h);
            let mut recent: VecDeque<f64> = VecDeque::new();
            let (mut loss, mut spike): (Option<Event>, Option<Event>) = (None, None);
            for sec in a..=b {
                let c = arr[self.grid.slot(sec)].load(Relaxed);
                let t = sec * 1000;
                match dec_ms(c) {
                    None => {}
                    Some(None) => {
                        if let Some(s) = spike.take() {
                            out.push(s);
                        }
                        match &mut loss {
                            Some(e) => {
                                e.end = t;
                                e.count += 1;
                            }
                            None => loss = Some(Event::new(EventKind::Loss, h, t)),
                        }
                    }
                    Some(Some(r)) => {
                        if let Some(l) = loss.take() {
                            out.push(l);
                        }
                        if is_spike(c) {
                            match &mut spike {
                                Some(e) => {
                                    e.end = t;
                                    e.count += 1;
                                    e.peak = e.peak.max(r);
                                }
                                None => {
                                    let base = if recent.is_empty() { r } else { median(&recent) };
                                    spike = Some(Event { peak: r, base: base.round(), ..Event::new(EventKind::Spike, h, t) });
                                }
                            }
                        } else if let Some(s) = spike.take() {
                            out.push(s);
                        }
                        recent.push_back(r);
                        if recent.len() > 60 {
                            recent.pop_front();
                        }
                    }
                }
            }
            out.extend(loss);
            out.extend(spike);
        }
        out
    }

    /// Move days before yesterday out of history.csv into data\history\*.csv.xz and drop days past the
    /// kept range. New lines wait in memory meanwhile, so nothing is lost.
    pub fn pack_if_due(&self) {
        let data = self.data_dir.clone();
        let now = now_ms();
        let cutoff = now - keep_ms();
        let today = pack::day_of(now);
        let boundary = pack::day_start(today.pred_opt().unwrap_or(today));
        let old_files = pack::days(&data).first().is_some_and(|(d, _)| pack::day_start(d.succ_opt().unwrap_or(*d)) <= cutoff);
        {
            let mut st = self.lock();
            if (st.oldest_t >= boundary && !old_files) || st.writer.pending.is_some() {
                return;
            }
            if let Some(mut f) = st.writer.file.take() {
                let _ = f.flush();
            }
            st.writer.pending = Some(vec![]);
        }
        let path = self.history_path();
        let tmp = path.with_extension("csv.tmp");
        let result = (|| -> std::io::Result<pack::PackResult> {
            let src = BufReader::with_capacity(1 << 16, File::open(&path)?);
            let dst = File::create(&tmp)?;
            pack::split(src, dst, &data, boundary, cutoff)
        })();
        let mut st = self.lock();
        let pending = st.writer.pending.take().unwrap_or_default();
        let swapped = match result {
            Ok(r) => {
                let appended = (|| -> std::io::Result<()> {
                    let mut f = OpenOptions::new().append(true).open(&tmp)?;
                    for l in &pending {
                        writeln!(f, "{l}")?;
                    }
                    f.flush()
                })();
                if appended.is_ok() && (std::fs::rename(&tmp, &path).is_ok() || (std::fs::copy(&tmp, &path).is_ok() && std::fs::remove_file(&tmp).is_ok())) {
                    st.oldest_t = r.oldest_kept;
                    true
                } else {
                    false
                }
            }
            Err(e) => {
                crate::log_error(&format!("pack history: {e}"));
                false
            }
        };
        let _ = std::fs::remove_file(&tmp);
        pack::prune(&data, cutoff);
        // the cache already holds everything just packed
        self.grid.set_packed_sig(pack::signature(&data));
        match OpenOptions::new().create(true).append(true).open(&path) {
            Ok(f) => st.writer.file = Some(BufWriter::with_capacity(1 << 14, f)),
            Err(e) => crate::log_error(&format!("reopen history: {e}")),
        }
        if !swapped {
            for l in pending {
                st.writer.line(l);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ping_codes() {
        assert_eq!(dec_ms(enc_ping(Some(38.0), false)), Some(Some(38.0)));
        assert_eq!(dec_ms(enc_ping(Some(4.7), true)), Some(Some(4.7)));
        assert!(is_spike(enc_ping(Some(4.7), true)));
        assert_eq!(dec_ms(enc_ping(Some(0.5), false)), Some(Some(0.5)));
        assert_eq!(dec_ms(enc_ping(None, true)), Some(None));
        assert!(!is_spike(enc_ping(None, true)));
        assert_eq!(dec_ms(NONE), None);
        assert_eq!(dec_ms(enc_ping(Some(2000.0), false)), Some(Some(2000.0)));
    }

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pingwatch-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn test_grid() -> Grid {
        Grid::anon(400_000, nh())
    }

    #[test]
    fn load_reads_history_and_appends_same_format() {
        let dir = temp_dir("load");
        let now = now_ms();
        let t0 = (now / 1000 - 600) * 1000 + 123;
        let mut csv = String::new();
        csv += &format!("{},google,30\n", now - keep_ms() - 5000);
        for i in 0..20 {
            let r = if i == 15 { "".to_string() } else if i == 18 { "200".to_string() } else { "30".to_string() };
            csv += &format!("{},google,{}\n", t0 + i * 1000, r);
        }
        csv += &format!("{},net,1000,2000,1000,2000,0\n", t0);
        csv += &format!("{},dns,12.5\n", t0 + 1);
        csv += &format!("{},wifi,70\n", t0 + 2);
        csv += &format!("{},hop3,4.7\n", t0 + 3);
        std::fs::write(dir.join("history.csv"), &csv).unwrap();

        let s = Shared::new(dir.clone(), test_grid());
        s.load();
        let g = s.grid.host(0);
        let sl = |sec: i64| s.grid.slot(sec);
        let sec0 = t0 / 1000;
        assert_eq!(dec_ms(g[sl(sec0)].load(Relaxed)), Some(Some(30.0)));
        assert_eq!(dec_ms(g[sl(sec0 + 15)].load(Relaxed)), Some(None));
        assert!(is_spike(g[sl(sec0 + 18)].load(Relaxed)), "200 ms after 30 ms pings is a spike");
        assert_eq!(dec_ms(s.grid.host(host_index("hop3").unwrap())[sl(sec0)].load(Relaxed)), Some(Some(4.7)));
        assert_eq!(dec_ms(s.grid.dns()[sl(sec0)].load(Relaxed)), Some(Some(12.5)));
        assert_eq!(s.grid.wifi()[sl(sec0)].load(Relaxed), 71);
        assert_eq!(s.grid.net_at(sl(sec0)).map(|n| n.0), Some(1000.0));
        {
            let st = s.lock();
            assert_eq!(st.events.len(), 2, "one loss and one spike event");
            assert_eq!(st.oldest_t, now - keep_ms() - 5000);
        }

        let t1 = now;
        {
            let mut st = s.lock();
            s.record_host(&mut st, 0, t1, Some(31.0), true);
            s.record_host(&mut st, host_index("hop3").unwrap(), t1, None, true);
            s.record_net(&mut st, t1, 10.4, 20.6, 10.0, 21.0, 0.0, true);
            s.record_dns(&mut st, t1, Some(9.3), true);
            s.record_wifi(&mut st, t1, 64.0, true);
        }
        s.flush();
        let text = std::fs::read_to_string(dir.join("history.csv")).unwrap();
        let tail: Vec<&str> = text.lines().rev().take(5).collect();
        assert_eq!(
            tail,
            vec![format!("{t1},wifi,64"), format!("{t1},dns,9.3"), format!("{t1},net,10,21,10,21,0"), format!("{t1},hop3,"), format!("{t1},google,31")]
        );
        assert!(text.starts_with(&csv), "existing lines are left as they were");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn packing_moves_old_days_and_cache_is_reused() {
        let dir = temp_dir("pack");
        let cache = dir.join("cache.bin");
        let now = now_ms();
        let today = pack::day_of(now);
        let three_days_ago = pack::day_start(today.pred_opt().unwrap().pred_opt().unwrap().pred_opt().unwrap()) + 3_600_000;
        let csv = format!("{three_days_ago},google,30\n{},google,31\n{},router,\n", now - 5000, now - 4000);
        std::fs::write(dir.join("history.csv"), &csv).unwrap();
        let ids: Vec<String> = hosts().iter().map(|h| h.id.clone()).collect();
        let ring = ring_for(keep_ms());
        {
            let g = Grid::open(&cache, ring, &ids, pack::signature(&dir)).unwrap();
            assert!(!g.reused);
            let s = Shared::new(dir.clone(), g);
            s.load();
            s.pack_if_due();
            {
                let mut st = s.lock();
                s.record_host(&mut st, 0, now, Some(32.0), true);
            }
            s.flush();
            let text = std::fs::read_to_string(dir.join("history.csv")).unwrap();
            assert_eq!(text, format!("{},google,31\n{},router,\n{now},google,32\n", now - 5000, now - 4000));
            assert_eq!(pack::days(&dir).len(), 1);
        }
        // next start: the cache matches the packed files, so the packed day comes from the cache
        let g = Grid::open(&cache, ring, &ids, pack::signature(&dir)).unwrap();
        assert!(g.reused);
        let s = Shared::new(dir.clone(), g);
        s.load();
        let sec = three_days_ago / 1000;
        assert_eq!(dec_ms(s.grid.host(0)[s.grid.slot(sec)].load(Relaxed)), Some(Some(30.0)));
        assert_eq!(dec_ms(s.grid.host(0)[s.grid.slot(now / 1000)].load(Relaxed)), Some(Some(32.0)));
        drop(s);
        // a new host gets an empty column; the others keep theirs
        let mut ids2 = ids.clone();
        ids2.push("x-new".into());
        let g = Grid::open(&cache, ring, &ids2, pack::signature(&dir)).unwrap();
        assert!(g.reused);
        assert_eq!(g.host(0)[g.slot(sec)].load(Relaxed), enc_ping(Some(30.0), false));
        assert_eq!(g.host(ids2.len() - 1)[g.slot(sec)].load(Relaxed), 0);
        drop(g);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn gaps_never_show_old_values() {
        let s = Shared::new(std::env::temp_dir(), Grid::anon(1000, nh()));
        let sec = now_ms() / 1000 + 10;
        {
            let mut st = s.lock();
            s.record_host(&mut st, 0, sec * 1000, Some(10.0), false);
            // later the same slot comes round again
            s.record_host(&mut st, 0, (sec + 1000 + 5) * 1000, Some(20.0), false);
        }
        assert_eq!(dec_ms(s.grid.host(0)[s.grid.slot(sec)].load(Relaxed)), None);
        assert_eq!(dec_ms(s.grid.host(0)[s.grid.slot(sec + 5)].load(Relaxed)), Some(Some(20.0)));
    }

    #[test]
    fn events_from_the_grid_match_live_ones() {
        let s = Shared::new(std::env::temp_dir(), Grid::anon(5000, nh()));
        let t0 = (now_ms() / 1000 - 100) * 1000;
        {
            let mut st = s.lock();
            for i in 0..30 {
                let r = match i {
                    20 | 21 => None,
                    25 => Some(300.0),
                    _ => Some(30.0),
                };
                s.record_host(&mut st, 0, t0 + i * 1000, r, false);
            }
        }
        let evs = s.scan_events(t0, t0 + 30_000);
        let loss = evs.iter().find(|e| e.kind == EventKind::Loss).unwrap();
        assert_eq!((loss.t, loss.count), (t0 + 20_000, 2));
        let spike = evs.iter().find(|e| e.kind == EventKind::Spike).unwrap();
        assert_eq!((spike.t, spike.peak, spike.base), (t0 + 25_000, 300.0, 30.0));
    }
}
