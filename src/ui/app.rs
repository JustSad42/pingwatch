//! The PingWatch window: the same dashboard the old localhost page showed.

use std::collections::BTreeSet;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{Local, NaiveDateTime, TimeZone};
use egui::text::LayoutJob;
use egui::{Align, Color32, CornerRadius, Layout, Margin, Pos2, RichText, Stroke, TextFormat, Ui, Vec2, ViewportCommand};

use super::chart::{self, fmt_day, fmt_time, hover_idx, Cfg, Interact, LineDef, Val};
use super::{bfid, bold, card, chip, fid, level_color, muted, pal, pill, seg, series, swatch, Pal};
use crate::config::*;
use crate::settings::{ExtraHost, Route, Settings, KEEP_CHOICES, MAX_EXTRA};
#[cfg(target_os = "windows")]
use crate::updater::{self, State};
use crate::store::{now_ms, EventKind, Shared};
use crate::tray::TrayEvent;
use crate::view::{self, diagnose, fmt_mbps, fmt_ms, host_status, to_mbps, Mode, View};

pub const MENU_OPEN: u32 = 1;
pub const MENU_AUTOSTART: u32 = 2;
pub const MENU_QUIT: u32 = 3;

const RANGES: [(&str, i64); 6] = [("5m", 300), ("15m", 900), ("1h", 3600), ("6h", 21600), ("24h", 86400), ("7d", 604800)];
const ROUTE_NAME: [(&str, &str); 2] = [("google", "Google"), ("cloudflare", "Cloudflare")];

fn route_name(p: &str) -> &'static str {
    ROUTE_NAME.iter().find(|x| x.0 == p).map_or("", |x| x.1)
}

fn fmt_bytes(b: f64) -> String {
    let u = ["B", "KB", "MB", "GB", "TB"];
    let (mut b, mut i) = (b, 0);
    while b >= 1000.0 && i < u.len() - 1 {
        b /= 1000.0;
        i += 1;
    }
    if b >= 100.0 || i == 0 {
        format!("{} {}", b.round() as i64, u[i])
    } else {
        format!("{:.1} {}", b, u[i])
    }
}

fn fmt_dur(ms: i64) -> String {
    let s = (ms as f64 / 1000.0).round() as i64;
    if s < 60 {
        format!("{s}s")
    } else if s < 3600 {
        format!("{}m {}s", s / 60, s % 60)
    } else {
        format!("{}h {}m", s / 3600, s % 3600 / 60)
    }
}

fn thousands(n: u32) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn signal_word(s: u32) -> &'static str {
    if s >= 80 {
        "Excellent"
    } else if s >= 60 {
        "Good"
    } else if s >= 40 {
        "Fair"
    } else {
        "Weak"
    }
}

fn to_local_input(t: i64) -> String {
    Local.timestamp_millis_opt(t).single().map(|d| d.format("%Y-%m-%d %H:%M").to_string()).unwrap_or_default()
}

fn parse_local_input(s: &str) -> Option<i64> {
    let s = s.trim().replace('T', " ");
    let d = NaiveDateTime::parse_from_str(&s, "%Y-%m-%d %H:%M").ok()?;
    Local.from_local_datetime(&d).earliest().map(|d| d.timestamp_millis())
}

/// Text made of differently styled parts, wrapped to the available width.
fn rich(ui: &mut Ui, parts: &[(String, TextFormat)]) {
    let mut job = LayoutJob::default();
    for (t, f) in parts {
        job.append(t, 0.0, f.clone());
    }
    job.wrap.max_width = ui.available_width();
    ui.add(egui::Label::new(job).wrap());
}

fn tf(size: f32, color: Color32) -> TextFormat {
    TextFormat { font_id: fid(size), color, ..Default::default() }
}

fn tfb(size: f32, color: Color32) -> TextFormat {
    TextFormat { font_id: bfid(size), color, ..Default::default() }
}

#[derive(Clone, Copy)]
enum Cell {
    Ping,
    Loss,
    Route,
    Net,
    Dns,
    Wifi,
    Events,
}

/// The Settings window's edits, until saved.
struct Draft {
    s: Settings,
    original: Settings,
    new_label: String,
    new_addr: String,
    error: Option<String>,
}

impl Draft {
    fn new(data: &std::path::Path) -> Draft {
        let s = Settings::load(data);
        Draft { original: s.clone(), s, new_label: String::new(), new_addr: String::new(), error: None }
    }
}

fn valid_ip(s: &str) -> bool {
    s.trim().parse::<std::net::Ipv4Addr>().is_ok()
}

/// An IPv4 address or a plausible host name.
fn valid_address(s: &str) -> bool {
    let s = s.trim();
    valid_ip(s) || (!s.is_empty() && s.len() <= 253 && s.contains('.') && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-'))
}

fn ago(t: i64) -> String {
    let s = (now_ms() - t) / 1000;
    if s < 90 {
        "just now".into()
    } else if s < 5400 {
        format!("{} min ago", s / 60)
    } else if s < 36 * 3600 {
        format!("{} h ago", s / 3600)
    } else {
        format!("{} days ago", s / 86400)
    }
}

struct RouteItem {
    key: &'static str,
    h: usize,
    cid: &'static str,
    label: String,
    route: &'static str,
    end: bool,
}

pub struct App {
    shared: Arc<Shared>,
    view: Option<Arc<View>>,
    tx: Sender<(u64, Arc<View>)>,
    rx: Receiver<(u64, Arc<View>)>,
    req_id: u64,
    busy: bool,
    last_fetch: Option<Instant>,
    mode: Mode,
    saved_range: i64,
    /// Main hosts shown (None = all).
    shown: Option<BTreeSet<usize>>,
    route_path: String,
    route_hidden: BTreeSet<String>,
    last_n: String,
    last_days: bool,
    from_in: String,
    to_in: String,
    it: Interact,
    tip_size: Vec2,
    autostart: bool,
    visible: bool,
    told_tray: bool,
    background_at_start: bool,
    title: String,
    hwnd: isize,
    error: Option<String>,
    /// Chart height multiplier: taller windows get taller charts.
    hs: f32,
    /// UI zoom (Ctrl + plus/minus), remembered between runs.
    zoom: f32,
    /// How much wider than the window the page came out last frame (0 or less: it fits).
    overflow: f32,
    /// Charts side by side this frame.
    wide: bool,
    /// The Settings window, while open.
    draft: Option<Draft>,
    /// route.json as last read, and the route-check message it was read for.
    route_info: Route,
    route_msg: String,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, shared: Arc<Shared>, hwnd: isize) -> App {
        super::setup(&cc.egui_ctx);
        let get = |k: &str| cc.storage.and_then(|s| s.get_string(k));
        let saved_range = get("range").and_then(|s| s.parse().ok()).unwrap_or(900);
        let shown = get("hosts").and_then(|s| {
            let set: BTreeSet<usize> = s.split(',').filter_map(|x| host_index(x.trim())).filter(|&h| crate::config::hosts()[h].hop == 0).collect();
            (!set.is_empty()).then_some(set)
        });
        let route_path = get("routePath").filter(|s| ["google", "cloudflare", "both"].contains(&s.as_str())).unwrap_or_else(|| "google".into());
        let route_hidden = get("routeHidden").map(|s| s.split(',').filter(|x| !x.is_empty()).map(String::from).collect()).unwrap_or_default();
        let zoom = get("zoom").and_then(|s| s.parse::<f32>().ok()).filter(|z| (0.5..=3.0).contains(z)).unwrap_or(1.0);
        cc.egui_ctx.set_zoom_factor(zoom);
        let (tx, rx) = channel();
        let mut app = App {
            shared,
            view: None,
            tx,
            rx,
            req_id: 0,
            busy: false,
            last_fetch: None,
            mode: Mode::Live(saved_range),
            saved_range,
            shown,
            route_path,
            route_hidden,
            last_n: "3".into(),
            last_days: false,
            from_in: String::new(),
            to_in: String::new(),
            it: Interact::default(),
            tip_size: Vec2::new(240.0, 120.0),
            autostart: crate::winutil::autostart_enabled(),
            visible: true,
            told_tray: false,
            background_at_start: false,
            title: String::new(),
            hwnd,
            error: None,
            hs: 1.0,
            zoom,
            overflow: 0.0,
            wide: false,
            draft: None,
            route_info: Route::default(),
            route_msg: String::from("-"),
        };
        app.sync_last_n();
        crate::WINDOW_VISIBLE.store(true, std::sync::atomic::Ordering::Relaxed);
        app
    }

    pub fn start_in_background(&mut self) {
        self.background_at_start = true;
    }

    // ------------------------------------------------------------ data

    fn refresh(&mut self, ctx: &egui::Context) {
        if !self.shared.ready.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        self.req_id += 1;
        self.busy = true;
        self.last_fetch = Some(Instant::now());
        let (id, mode, shared, tx, ctx) = (self.req_id, self.mode, self.shared.clone(), self.tx.clone(), ctx.clone());
        let _ = std::thread::Builder::new().name("view".into()).stack_size(512 << 10).spawn(move || {
            let now = now_ms();
            let (from, to, live) = view::resolve(mode, now);
            let v = view::build(&shared, from, to, live, now);
            let _ = tx.send((id, Arc::new(v)));
            ctx.request_repaint();
        });
    }

    /// Every second for short live ranges, slower for long ones, every 5 s for a fixed window.
    fn refresh_every(&self) -> Duration {
        Duration::from_millis(match self.mode {
            Mode::Custom(..) => 5000,
            Mode::Live(r) if r <= 3600 => 1000,
            Mode::Live(r) if r <= 21600 => 3000,
            Mode::Live(_) => 10000,
        })
    }

    fn set_live(&mut self, ctx: &egui::Context, range: i64) {
        self.mode = Mode::Live(range);
        self.saved_range = range;
        self.sync_last_n();
        self.refresh(ctx);
    }

    fn set_custom(&mut self, ctx: &egui::Context, from: i64, to: i64) {
        self.mode = Mode::Custom(from, to);
        self.from_in = to_local_input(from);
        self.to_in = to_local_input(to);
        self.it.hover_t = None;
        self.refresh(ctx);
    }

    fn sync_last_n(&mut self) {
        if let Mode::Live(r) = self.mode {
            if !RANGES.iter().any(|x| x.1 == r) {
                self.last_days = r % 86400 == 0;
                self.last_n = (r / if self.last_days { 86400 } else { 3600 }).to_string();
            }
        }
    }

    fn apply_last_n(&mut self, ctx: &egui::Context) {
        let unit = if self.last_days { 86400 } else { 3600 };
        let max_n = keep_ms() / 1000 / unit;
        let n = self.last_n.trim().parse::<f64>().map(|x| x.round() as i64).unwrap_or(1).clamp(1, max_n);
        self.last_n = n.to_string();
        self.set_live(ctx, n * unit);
    }

    // ------------------------------------------------------------ window & tray

    pub fn show_window(&mut self, ctx: &egui::Context) {
        self.visible = true;
        crate::WINDOW_VISIBLE.store(true, std::sync::atomic::Ordering::Relaxed);
        ctx.send_viewport_cmd(ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(ViewportCommand::Focus);
        #[cfg(target_os = "windows")]
        if self.hwnd != 0 {
            unsafe {
                use windows::Win32::UI::WindowsAndMessaging::{SetForegroundWindow, ShowWindow, SW_RESTORE};
                let h = windows::Win32::Foundation::HWND(self.hwnd as *mut _);
                let _ = ShowWindow(h, SW_RESTORE);
                let _ = SetForegroundWindow(h);
            }
        }
        #[cfg(target_os = "macos")]
        crate::winutil::activate();
        self.refresh(ctx);
    }

    fn hide_window(&mut self, ctx: &egui::Context) {
        self.visible = false;
        crate::WINDOW_VISIBLE.store(false, std::sync::atomic::Ordering::Relaxed);
        self.it = Interact::default();
        ctx.send_viewport_cmd(ViewportCommand::Visible(false));
        if !self.told_tray {
            self.told_tray = true;
            #[cfg(target_os = "windows")]
            crate::notify("PingWatch is still monitoring", "It keeps running in the tray. Right-click the tray icon to stop it.");
            #[cfg(target_os = "macos")]
            crate::notify("PingWatch is still monitoring", "Use the PingWatch menu bar icon to reopen the window or stop monitoring.");
        }
        // give the window a moment to go, then hand its memory back
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_secs(2));
            crate::winutil::trim_memory();
        });
    }

    fn toggle_autostart(&mut self, on: bool) {
        if let Err(e) = crate::set_autostart(on) {
            self.error = Some(format!("Couldn't change {}: {e}", crate::AUTOSTART_LABEL));
        }
        self.autostart = crate::winutil::autostart_enabled();
    }

    fn handle_inbox(&mut self, ctx: &egui::Context) {
        for e in crate::take_inbox() {
            match e {
                TrayEvent::Open | TrayEvent::Menu(MENU_OPEN) => self.show_window(ctx),
                TrayEvent::Menu(MENU_AUTOSTART) => self.toggle_autostart(!crate::winutil::autostart_enabled()),
                TrayEvent::Menu(MENU_QUIT) => crate::quit(),
                #[cfg(target_os = "windows")]
                _ => {}
                #[cfg(target_os = "macos")]
                TrayEvent::Menu(_) => {}
            }
        }
    }

    // ------------------------------------------------------------ helpers

    fn main_hosts(&self) -> Vec<usize> {
        (0..nh()).filter(|&h| crate::config::hosts()[h].hop == 0).collect()
    }

    fn vis_hosts(&self) -> Vec<usize> {
        let all = self.main_hosts();
        let v: Vec<usize> = all.iter().copied().filter(|h| self.shown.as_ref().is_none_or(|s| s.contains(h))).collect();
        if v.is_empty() {
            all
        } else {
            v
        }
    }

    fn all_shown(&self) -> bool {
        self.vis_hosts().len() == self.main_hosts().len()
    }

    fn set_shown(&mut self, ids: Vec<usize>) {
        let n = self.main_hosts().len();
        self.shown = if ids.is_empty() || ids.len() == n { None } else { Some(ids.into_iter().collect()) };
    }

    fn route_paths(&self) -> Vec<&'static str> {
        match self.route_path.as_str() {
            "both" => vec!["google", "cloudflare"],
            "cloudflare" => vec!["cloudflare"],
            _ => vec!["google"],
        }
    }

    fn route_items(&self) -> Vec<RouteItem> {
        let ps = self.route_paths();
        let mut out: Vec<RouteItem> = hosts()
            .iter()
            .enumerate()
            .filter(|(_, h)| h.hop > 0 && h.paths.iter().any(|p| ps.contains(&p.as_str())))
            .map(|(i, h)| RouteItem { key: h.id.as_str(), h: i, cid: h.id.as_str(), label: h.label.to_string(), route: if h.paths.len() > 1 { "shared" } else { h.paths[0].as_str() }, end: false })
            .collect();
        for p in ps {
            let (h, cid) = if p == "google" { (GOOGLE, "gend") } else { (CLOUDFLARE, "cloudflare") };
            out.push(RouteItem { key: p, h, cid, label: format!("{} (end)", route_name(p)), route: p, end: true });
        }
        out
    }

    /// Where a route's problem starts: the first device slow during most of the route end's bad
    /// seconds, with every device after it slow too.
    fn route_verdict(&self, v: &View, p: &str) -> (Option<usize>, Option<usize>, usize) {
        let pi = if p == "google" { 0 } else { 1 };
        let hops: Vec<usize> = (0..nh()).filter(|&h| crate::config::hosts()[h].hop > 0 && crate::config::hosts()[h].on_path(p)).collect();
        let rate = |h: usize| v.route.hops[h].as_ref().and_then(|m| m.per_path[pi]).filter(|x| x.1 >= 3).map(|x| x.0 as f64 / x.1 as f64);
        let (mut first, mut later_ok) = (None, true);
        for k in (0..hops.len()).rev() {
            let Some(r) = rate(hops[k]) else { continue };
            if r >= 0.5 && later_ok {
                first = Some(k);
            } else {
                later_ok = false;
            }
        }
        (first.map(|k| hops[k]), first.and_then(|k| k.checked_sub(1)).map(|k| hops[k]), v.route.bad[pi])
    }

    fn save_prefs(&self, storage: &mut dyn eframe::Storage) {
        storage.set_string("range", self.saved_range.to_string());
        storage.set_string("zoom", format!("{:.2}", self.zoom));
        storage.set_string("hosts", self.shown.as_ref().map(|s| s.iter().map(|&h| crate::config::hosts()[h].id.as_str()).collect::<Vec<_>>().join(",")).unwrap_or_default());
        storage.set_string("routePath", self.route_path.clone());
        storage.set_string("routeHidden", self.route_hidden.iter().cloned().collect::<Vec<_>>().join(","));
    }

    // ------------------------------------------------------------ page

    fn header(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        let p = pal(ui);
        // row 1: name and status on the left, start-up and stop on the right
        let narrow = ui.available_width() < 860.0;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 14.0;
            ui.label(bold("PingWatch", 20.0));
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let ready = self.shared.ready.load(std::sync::atomic::Ordering::Relaxed);
                let (dot, text) = match (&self.view, ready) {
                    (_, false) => (p.muted, "Loading history…".to_string()),
                    (None, _) => (p.muted, "Connecting…".to_string()),
                    (Some(v), _) if v.live => (p.good, "Monitoring · live".to_string()),
                    (Some(v), _) => (p.muted, format!("Showing {} {} → {} · still monitoring", fmt_day(v.from), fmt_time(v.from, false), fmt_time(v.to, false))),
                };
                let (r, _) = ui.allocate_exact_size(Vec2::splat(8.0), egui::Sense::hover());
                ui.painter().circle_filled(r.center(), 4.0, dot);
                ui.label(RichText::new(text).size(13.0).color(p.text2));
            });
            if !narrow {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| self.header_buttons(ui, ctx, true));
            }
        });
        if narrow {
            ui.horizontal_wrapped(|ui| self.header_buttons(ui, ctx, false));
        }
        // row 2: time range ("Last N" drops to its own line when narrow: a box doesn't wrap by itself)
        let layout = if ui.available_width() < 640.0 { Layout::top_down(Align::Min) } else { Layout::left_to_right(Align::Center).with_main_wrap(true) };
        ui.allocate_ui_with_layout(Vec2::new(ui.available_width(), 0.0), layout, |ui| {
            ui.spacing_mut().item_spacing.x = 14.0;
            let key = match self.mode {
                Mode::Live(r) => RANGES.iter().position(|x| x.1 == r),
                Mode::Custom(..) => Some(RANGES.len()),
            };
            let mut items: Vec<(&str, bool)> = RANGES.iter().enumerate().map(|(i, x)| (x.0, key == Some(i))).collect();
            items.push(("Custom", key == Some(RANGES.len())));
            if let Some(i) = seg(ui, &items) {
                if i < RANGES.len() {
                    self.set_live(ctx, RANGES[i].1);
                } else if let Some(v) = &self.view {
                    let (f, t) = (v.from, v.to);
                    self.set_custom(ctx, f, t);
                } else {
                    let now = now_ms();
                    self.set_custom(ctx, now - 3_600_000, now);
                }
            }
            // "Last N hours/days"
            let last_on = matches!(self.mode, Mode::Live(r) if !RANGES.iter().any(|x| x.1 == r));
            egui::Frame::new()
                .fill(if last_on { p.pill } else { p.s1 })
                .stroke(Stroke::new(1.0, if last_on { p.muted } else { p.border }))
                .corner_radius(8)
                .inner_margin(Margin { left: 10, right: 3, top: 3, bottom: 3 })
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Last").size(13.0).color(if last_on { p.text } else { p.text2 }));
                        let r = ui.add(egui::TextEdit::singleline(&mut self.last_n).desired_width(44.0).horizontal_align(Align::Center));
                        if r.changed() {
                            self.last_n.retain(|c| c.is_ascii_digit());
                        }
                        let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                        egui::ComboBox::from_id_salt("lastUnit")
                            .selected_text(if self.last_days { "days" } else { "hours" })
                            .width(70.0)
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut self.last_days, false, "hours");
                                ui.selectable_value(&mut self.last_days, true, "days");
                            });
                        let go = ui.add(egui::Button::new(bold("Show", 13.0).color(Color32::WHITE)).fill(series(&p, "google")).stroke(Stroke::NONE).corner_radius(6));
                        if go.clicked() || enter {
                            self.apply_last_n(ctx);
                        }
                    });
                })
                .response
                .on_hover_text("Show the last N hours or days");
        });
        if let Some(e) = self.error.clone() {
            ui.horizontal(|ui| {
                ui.label(RichText::new(e).color(p.critical).size(13.0));
                if ui.small_button("OK").clicked() {
                    self.error = None;
                }
            });
        }
    }

    /// Zoom, Settings, update, autostart and stop. `rtl`: laid out from the right edge, so added in reverse.
    fn header_buttons(&mut self, ui: &mut Ui, ctx: &egui::Context, rtl: bool) {
        let p = pal(ui);
        let mut order = ["smaller", "percent", "bigger", "settings", "update", "autostart", "stop"];
        if rtl {
            order.reverse();
        }
        let z = ctx.zoom_factor();
        for item in order {
            match item {
                "smaller" => {
                    if ui.button(RichText::new("−").size(14.0)).on_hover_text("Smaller (Ctrl + minus)").clicked() {
                        ctx.set_zoom_factor(((z * 10.0).round() - 1.0).max(5.0) / 10.0);
                    }
                }
                "percent" => {
                    if ui.add(egui::Button::new(RichText::new(format!("{}%", (z * 100.0).round() as i32)).size(12.0).color(p.text2)).frame(false)).on_hover_text("Text and chart size · click to reset (Ctrl + 0)").clicked() {
                        ctx.set_zoom_factor(1.0);
                    }
                }
                "bigger" => {
                    if ui.button(RichText::new("+").size(14.0)).on_hover_text("Bigger (Ctrl + plus)").clicked() {
                        ctx.set_zoom_factor(((z * 10.0).round() + 1.0).min(30.0) / 10.0);
                    }
                    if !rtl {
                        ui.add_space(8.0);
                    }
                }
                "settings" => {
                    if ui.button(RichText::new("Settings").size(13.0)).on_hover_text("Hosts to ping, history length, ISP route").clicked() && self.draft.is_none() {
                        self.draft = Some(Draft::new(&self.shared.data_dir));
                    }
                    if rtl {
                        ui.add_space(8.0);
                    }
                }
                "update" => {
                    #[cfg(target_os = "windows")]
                    if let State::Ready { version, .. } = updater::state() {
                        let b = egui::Button::new(bold(format!("Update to {version}"), 13.0).color(Color32::WHITE)).fill(series(&p, "google")).stroke(Stroke::NONE);
                        if ui.add(b).on_hover_text("Install the downloaded update and restart (a few seconds)").clicked() {
                            updater::install(&self.shared);
                        }
                    }
                }
                "autostart" => {
                    let mut on = self.autostart;
                    if ui.checkbox(&mut on, RichText::new(crate::AUTOSTART_LABEL).size(13.0).color(p.text2)).changed() {
                        self.toggle_autostart(on);
                    }
                }
                _ => {
                    if ui.button(RichText::new("Stop monitoring").size(13.0)).on_hover_text("Stop the background monitor").clicked()
                        && crate::winutil::ask(self.hwnd, "Stop PingWatch? Monitoring will stop until you start it again.")
                    {
                        crate::quit();
                    }
                }
            }
        }
    }

    fn custom_row(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        if !matches!(self.mode, Mode::Custom(..)) {
            return;
        }
        let p = pal(ui);
        egui::Frame::new().fill(p.s1).stroke(Stroke::new(1.0, p.border)).corner_radius(10).inner_margin(Margin::symmetric(14, 10)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                ui.label(RichText::new("From").size(13.0).color(p.text2));
                ui.add(egui::TextEdit::singleline(&mut self.from_in).desired_width(130.0).hint_text("YYYY-MM-DD HH:MM"));
                ui.label(RichText::new("to").size(13.0).color(p.text2));
                ui.add(egui::TextEdit::singleline(&mut self.to_in).desired_width(130.0).hint_text("YYYY-MM-DD HH:MM"));
                if ui.add(egui::Button::new(bold("Apply", 13.0).color(Color32::WHITE)).fill(series(&p, "google")).stroke(Stroke::NONE)).clicked() {
                    match (parse_local_input(&self.from_in), parse_local_input(&self.to_in)) {
                        (Some(f), Some(t)) if t > f => self.set_custom(ctx, f, t),
                        _ => self.error = Some("Pick a start time that is before the end time (YYYY-MM-DD HH:MM).".into()),
                    }
                }
                if ui.button(RichText::new("Back to live").size(13.0)).clicked() {
                    let r = self.saved_range;
                    self.set_live(ctx, r);
                }
                muted(ui, format!("Tip: drag across any chart to zoom into that time. History covers the last {} days.", keep_days()), 12.0);
            });
        });
    }

    fn diag(&self, ui: &mut Ui, v: &View) {
        let p = pal(ui);
        let d = diagnose(v);
        let c = level_color(&p, d.level);
        let r = egui::Frame::new()
            .fill(p.s1)
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(10)
            .inner_margin(Margin { left: 17, right: 14, top: 11, bottom: 11 })
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 12.0;
                    let (r, _) = ui.allocate_exact_size(Vec2::splat(22.0), egui::Sense::hover());
                    ui.painter().rect_filled(r, 6.0, c);
                    ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, d.icon, bfid(12.0), Color32::from_rgb(0x11, 0x11, 0x11));
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 3.0;
                        rich(ui, &[(d.title.clone(), tfb(14.0, p.text)), (format!(" — {}", d.msg), tf(14.0, p.text2))]);
                        muted(ui, "loss: last 60 s · spikes: last 10 min", 12.0);
                    });
                });
            })
            .response
            .rect;
        let bar = egui::Rect::from_min_size(r.min, Vec2::new(4.0, r.height()));
        ui.painter().rect_filled(bar, CornerRadius { nw: 10, sw: 10, ne: 0, se: 0 }, c);
    }

    fn hostbar(&mut self, ui: &mut Ui) {
        let p = pal(ui);
        let all = self.all_shown();
        let vis = self.vis_hosts();
        let mut clicked: Option<(Option<usize>, bool)> = None;
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Show:").size(13.0).color(p.text2));
            if chip(ui, all, None, "All", None).clicked() {
                clicked = Some((None, false));
            }
            for h in self.main_hosts() {
                let on = !all && vis.contains(&h);
                let r = chip(ui, on, Some(series(&p, crate::config::hosts()[h].id.as_str())), crate::config::hosts()[h].label.as_str(), None).on_hover_text(format!("Click: show only {} · Ctrl+click: add/remove", crate::config::hosts()[h].label.as_str()));
                if r.clicked() {
                    let m = ui.input(|i| i.modifiers);
                    clicked = Some((Some(h), m.ctrl || m.shift || m.command));
                }
            }
            muted(ui, "Click to show one host · Ctrl+click to combine", 12.0);
        });
        if let Some((h, add)) = clicked {
            match h {
                None => self.shown = None,
                Some(h) => {
                    let cur: Vec<usize> = if self.all_shown() { vec![] } else { self.vis_hosts() };
                    if add {
                        let next = if cur.contains(&h) { cur.into_iter().filter(|&x| x != h).collect() } else { [cur, vec![h]].concat() };
                        self.set_shown(next);
                    } else if cur.len() == 1 && cur[0] == h {
                        self.shown = None;
                    } else {
                        self.set_shown(vec![h]);
                    }
                }
            }
        }
    }

    /// Lay out boxes in a responsive grid (like CSS auto-fit with a minimum width).
    fn grid<T>(ui: &mut Ui, items: &[T], min_w: f32, mut f: impl FnMut(&mut Ui, &T)) {
        let gap = 16.0;
        let w = ui.available_width();
        let cols = (((w + gap) / (min_w + gap)).floor() as usize).clamp(1, items.len().max(1));
        let cw = (w - gap * (cols as f32 - 1.0)) / cols as f32;
        for row in items.chunks(cols) {
            // a short last row shares the full width instead of leaving a hole
            let cw = if row.len() < cols { (w - gap * (row.len() as f32 - 1.0)) / row.len() as f32 } else { cw };
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for it in row {
                    ui.allocate_ui_with_layout(Vec2::new(cw, 0.0), Layout::top_down(Align::Min), |ui| {
                        ui.set_width(cw);
                        f(ui, it);
                    });
                }
            });
            ui.add_space(gap - ui.spacing().item_spacing.y);
        }
    }

    fn cards(&self, ui: &mut Ui, v: &View) {
        let hosts = self.vis_hosts();
        Self::grid(ui, &hosts, 330.0, |ui, &h| {
            let p = pal(ui);
            let host = &crate::config::hosts()[h];
            let st = &v.stats[h];
            card(ui, |ui| {
                ui.spacing_mut().item_spacing = Vec2::new(10.0, 2.0);
                ui.horizontal(|ui| {
                    swatch(ui, series(&p, &host.id));
                    ui.vertical(|ui| {
                        ui.horizontal(|ui| {
                            ui.label(bold(host.label.as_str(), 15.0));
                            if host.local {
                                egui::Frame::new().stroke(Stroke::new(1.0, p.border)).corner_radius(9).inner_margin(Margin::symmetric(7, 0)).show(ui, |ui| {
                                    ui.label(RichText::new("local baseline").size(11.0).color(p.muted));
                                });
                            }
                        });
                        let ip = match &v.ips[h] {
                            Some(ip) if *ip != host.host => format!("{} · {ip}", host.host),
                            _ => host.host.to_string(),
                        };
                        muted(ui, ip, 12.0);
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let s = host_status(st);
                        pill(ui, s.icon, level_color(&p, s.level), s.label);
                    });
                });
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let (txt, color) = match st.current {
                        None if st.last_at.is_some() => ("Lost".to_string(), p.critical),
                        c => (fmt_ms(c), p.text),
                    };
                    ui.label(bold(txt, 42.0).color(color));
                    ui.label(RichText::new("ms").size(16.0).color(p.text2));
                    ui.with_layout(Layout::right_to_left(Align::Max), |ui| {
                        ui.vertical(|ui| {
                            ui.with_layout(Layout::top_down(Align::Max), |ui| {
                                muted(ui, format!("{} pings", thousands(st.sent)), 12.0);
                                muted(ui, format!("{} lost", thousands(st.lost)), 12.0);
                            });
                        });
                    });
                });
                ui.add_space(8.0);
                let (r, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), egui::Sense::hover());
                ui.painter().rect_filled(r, 0.0, p.border);
                ui.add_space(8.0);
                let loss = if st.loss_pct == 0.0 {
                    "0%".to_string()
                } else if st.loss_pct < 0.1 {
                    "<0.1%".into()
                } else {
                    format!("{:.1}%", st.loss_pct)
                };
                let vals = [
                    ("AVG", fmt_ms(st.avg)),
                    ("MIN", fmt_ms(st.min)),
                    ("MAX", fmt_ms(st.max)),
                    ("P95", fmt_ms(st.p95)),
                    ("JITTER", fmt_ms(st.jitter)),
                    ("LOSS", loss),
                    ("SPIKES", st.spikes.to_string()),
                ];
                let per_row = if ui.available_width() < 340.0 { 4 } else { 7 };
                for row in vals.chunks(per_row) {
                    ui.columns(per_row, |cols| {
                        for (c, (k, val)) in cols.iter_mut().zip(row) {
                            c.spacing_mut().item_spacing.y = 1.0;
                            c.label(RichText::new(*k).size(10.5).color(p.muted));
                            c.label(bold(val.as_str(), 15.0));
                        }
                    });
                }
            });
        });
    }

    fn tiles(&self, ui: &mut Ui, v: &View) {
        // (key colour, title, value, unit, sub parts)
        type Tile = (Option<&'static str>, String, String, String, Vec<(String, bool)>);
        let n = &v.net;
        let d = &v.dns;
        let w = &v.wifi;
        let mut t: Vec<Tile> = vec![];
        if n.available {
            t.push((
                Some("down"),
                "Download now".into(),
                fmt_mbps(n.rx.map(to_mbps)),
                "Mbps".into(),
                vec![(format!("avg {} · peak {} Mbps", fmt_mbps(n.avg_rx.map(to_mbps)), fmt_mbps(Some(to_mbps(n.peak_rx)))), false)],
            ));
            t.push((
                Some("up"),
                "Upload now".into(),
                fmt_mbps(n.tx.map(to_mbps)),
                "Mbps".into(),
                vec![(format!("avg {} · peak {} Mbps", fmt_mbps(n.avg_tx.map(to_mbps)), fmt_mbps(Some(to_mbps(n.peak_tx)))), false)],
            ));
            t.push((
                None,
                "Data used in range".into(),
                fmt_bytes(n.bytes_rx + n.bytes_tx),
                String::new(),
                vec![(format!("↓ {} · ↑ {}", fmt_bytes(n.bytes_rx), fmt_bytes(n.bytes_tx)), false)],
            ));
            let sub = if n.errors > 0 { vec![(format!("✕ {} errors/drops", n.errors), true), (" in range".to_string(), false)] } else { vec![("✓ No errors or drops in range".to_string(), false)] };
            t.push((None, "Network adapter".into(), format!("\u{1}{}", n.adapter.clone().unwrap_or_else(|| "Unknown".into())), String::new(), sub));
        }
        if w.connected {
            if let Some(i) = &w.info {
                let mut s = if i.ssid.is_empty() { "Wi-Fi".to_string() } else { i.ssid.clone() };
                if let Some(b) = &i.band {
                    s += &format!(" · {b}");
                }
                if let Some(c) = i.channel {
                    s += &format!(" · ch {c}");
                }
                if let Some(r) = i.rx_rate {
                    s += &format!(" · link {} Mbps", crate::history::js_fmt(r));
                }
                t.push((Some("wifi"), "Wi-Fi signal".into(), i.signal.to_string(), format!("% · {}", signal_word(i.signal)), vec![(s, false)]));
            }
        }
        let fresh = d.last_at.is_some_and(|t| v.now - t < 30000);
        let (val, unit) = if !fresh {
            ("–".to_string(), String::new())
        } else if d.current.is_none() {
            ("\u{2}Failed".to_string(), String::new())
        } else {
            (fmt_ms(d.current), "ms".to_string())
        };
        let mut sub = vec![(format!("avg {} · p95 {} ms", fmt_ms(d.avg), fmt_ms(d.p95)), false)];
        if d.fails > 0 {
            sub.push((" · ".into(), false));
            sub.push((format!("{} failed", d.fails), true));
        }
        if let Some(s) = &d.server {
            sub.push((format!(" · {s}"), false));
        }
        t.push((Some("dns"), "DNS lookup".into(), val, unit, sub));

        Self::grid(ui, &t, 190.0, |ui, (key, title, value, unit, sub)| {
            let p = pal(ui);
            card(ui, |ui| {
                ui.spacing_mut().item_spacing = Vec2::new(7.0, 3.0);
                ui.horizontal(|ui| {
                    if let Some(k) = key {
                        swatch(ui, series(&p, k));
                    }
                    muted(ui, title.as_str(), 12.0);
                });
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 3.0;
                    if let Some(name) = value.strip_prefix('\u{1}') {
                        // adapter name: smaller, cut to fit
                        ui.add_space(0.0);
                        ui.add(egui::Label::new(bold(name, 17.0)).truncate()).on_hover_text(name);
                    } else if let Some(failed) = value.strip_prefix('\u{2}') {
                        ui.label(bold(failed, 26.0).color(p.critical));
                    } else {
                        ui.label(bold(value.as_str(), 26.0));
                        if !unit.is_empty() {
                            ui.label(RichText::new(unit.as_str()).size(13.0).color(p.text2));
                        }
                    }
                });
                let parts: Vec<(String, TextFormat)> =
                    sub.iter().map(|(s, bad)| (s.clone(), if *bad { tfb(12.0, p.critical) } else { tf(12.0, p.text2) })).collect();
                rich(ui, &parts);
            });
        });
    }

    fn chart_head(ui: &mut Ui, title: &str, note: &str, legend: impl FnOnce(&mut Ui)) {
        // beside the title when there is room, otherwise on wrapping lines of its own
        let narrow = ui.available_width() < 720.0;
        let mut legend = Some(legend);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 14.0;
            ui.label(bold(title, 15.0));
            muted(ui, note, 12.0);
            if !narrow {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 14.0;
                    if let Some(l) = legend.take() {
                        l(ui);
                    }
                });
            }
        });
        if let Some(l) = legend {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 14.0;
                l(ui);
            });
        }
    }

    /// One legend entry, "label [mark]", as a single widget so that a row of them can wrap.
    fn legend_item(ui: &mut Ui, label: &str, mark_w: f32, mark: impl FnOnce(&egui::Painter, egui::Rect)) {
        let p = pal(ui);
        let text = ui.painter().layout_no_wrap(label.to_string(), fid(12.0), p.text2);
        let (r, _) = ui.allocate_exact_size(Vec2::new(text.size().x + 6.0 + mark_w, 16.0), egui::Sense::hover());
        let at = Pos2::new(r.left(), r.center().y - text.size().y / 2.0);
        ui.painter().galley(at, text, p.text2);
        mark(ui.painter(), egui::Rect::from_min_max(Pos2::new(r.right() - mark_w, r.top()), r.max));
    }

    fn legend_line(ui: &mut Ui, color: Color32, label: &str) {
        Self::legend_item(ui, label, 14.0, |painter, r| {
            painter.rect_filled(egui::Rect::from_center_size(r.center(), Vec2::new(14.0, 2.0)), 1.0, color);
        });
    }

    /// A "✕ marks this" legend entry.
    fn legend_cross(ui: &mut Ui, label: &str) {
        let color = pal(ui).critical;
        Self::legend_item(ui, label, 10.0, |painter, r| {
            painter.text(r.center(), egui::Align2::CENTER_CENTER, "✕", bfid(11.0), color);
        });
    }

    fn ping_card(&mut self, ui: &mut Ui, v: &View) {
        let p = pal(ui);
        let banded = v.bucket_ms > 1000;
        let hosts = self.vis_hosts();
        card(ui, |ui| {
            Self::chart_head(ui, "Ping", "milliseconds, lower is better", |ui| {
                Self::legend_item(ui, "Spike", 10.0, |painter, r| {
                    let c = r.center();
                    painter.add(egui::Shape::convex_polygon(vec![Pos2::new(c.x, c.y - 4.0), Pos2::new(c.x + 5.0, c.y + 4.0), Pos2::new(c.x - 5.0, c.y + 4.0)], p.warning, Stroke::NONE));
                });
                if banded {
                    Self::legend_item(ui, "min–max", 14.0, |painter, r| {
                        painter.rect_filled(egui::Rect::from_center_size(r.center(), Vec2::new(14.0, 8.0)), 2.0, p.muted.gamma_multiply(0.3));
                    });
                }
                for &h in hosts.iter().rev() {
                    Self::legend_line(ui, series(&p, crate::config::hosts()[h].id.as_str()), crate::config::hosts()[h].label.as_str());
                }
            });
            let defs: Vec<LineDef> = hosts
                .iter()
                .map(|&h| {
                    let s = &v.series[h];
                    LineDef {
                        label: crate::config::hosts()[h].label.as_str().to_string(),
                        color: series(&p, crate::config::hosts()[h].id.as_str()),
                        val: Box::new(move |i| if s[i].sent == 0 { Val::Skip } else { s[i].avg.map_or(Val::Gap, Val::V) }),
                        band: banded.then(|| Box::new(move |i: usize| s[i].avg.and(s[i].min.zip(s[i].max))) as Box<dyn Fn(usize) -> Option<(f64, f64)>>),
                        spike: Some(Box::new(move |i| if s[i].sp > 0 { s[i].max.unwrap_or(0.0) } else { 0.0 })),
                    }
                })
                .collect();
            chart::line_chart(ui, "pingChart", v, &mut self.it, &defs, Cfg { height: 300.0 * self.hs, fmt: |x| fmt_ms(Some(x)), unit: "ms", clip: true, y_max_fixed: None, min_y_max: 20.0, fail_marks: None });
        });
    }

    fn loss_card(&mut self, ui: &mut Ui, v: &View) {
        let p = pal(ui);
        let hosts: Vec<(usize, String, Color32)> = self.vis_hosts().iter().map(|&h| (h, crate::config::hosts()[h].label.as_str().to_string(), series(&p, crate::config::hosts()[h].id.as_str()))).collect();
        card(ui, |ui| {
            Self::chart_head(ui, "Packet loss", "% of pings with no reply", |_| {});
            // side by side with the ping chart: lanes share its height
            let n = hosts.len().max(1) as f32;
            let lane = if self.wide { ((300.0 * self.hs - 20.0) / n - 12.0).max(50.0 * self.hs) } else { 50.0 * self.hs };
            chart::loss_chart(ui, v, &mut self.it, &hosts, lane);
        });
    }

    fn route_card(&mut self, ui: &mut Ui, v: &View) {
        let p = pal(ui);
        card(ui, |ui| {
            let mut new_path = None;
            let narrow = ui.available_width() < 860.0;
            let rp = self.route_path.clone();
            let mut pick = |ui: &mut Ui| {
                let items = [("Google route", rp == "google"), ("Cloudflare route", rp == "cloudflare"), ("Both", rp == "both")];
                if let Some(i) = seg(ui, &items) {
                    new_path = Some(["google", "cloudflare", "both"][i]);
                }
            };
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 14.0;
                ui.label(bold("ISP route", 15.0));
                muted(ui, "ping to each device between your router and the internet, ms", 12.0);
                if !narrow {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.with_layout(Layout::left_to_right(Align::Center), &mut pick);
                    });
                }
            });
            if narrow {
                pick(ui);
            }
            if let Some(np) = new_path {
                self.route_path = np.to_string();
            }
            // device chips
            let items = self.route_items();
            let all_on = items.iter().all(|x| !self.route_hidden.contains(x.key));
            let mut toggle: Option<Option<&'static str>> = None;
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("Show:").size(13.0).color(p.text2));
                if chip(ui, all_on, None, "All", None).clicked() {
                    toggle = Some(None);
                }
                for x in &items {
                    let on = !self.route_hidden.contains(x.key);
                    let host = if x.end { crate::config::hosts()[x.h].host.as_str() } else { crate::config::hosts()[x.h].host.as_str() };
                    if chip(ui, on, Some(series(&p, x.cid)), &x.label, Some(on)).on_hover_text(format!("{host} · click to {}", if on { "hide" } else { "show" })).clicked() {
                        toggle = Some(Some(x.key));
                    }
                }
                muted(ui, "Click a device to hide or show it", 12.0);
            });
            match toggle {
                Some(None) => {
                    for x in &items {
                        self.route_hidden.remove(x.key);
                    }
                }
                Some(Some(k)) => {
                    if !self.route_hidden.remove(k) {
                        self.route_hidden.insert(k.to_string());
                    }
                }
                None => {}
            }
            ui.add_space(4.0);
            // chart: worst ping per point (a short burst would be flattened by an average)
            let banded = v.bucket_ms > 1000;
            let visible: Vec<&RouteItem> = items.iter().filter(|x| !self.route_hidden.contains(x.key)).collect();
            let defs: Vec<LineDef> = visible
                .iter()
                .map(|x| {
                    let s = &v.series[x.h];
                    LineDef {
                        // short enough for the label column beside the chart
                        label: x.label.replace("Cloudflare", "CF"),
                        color: series(&p, x.cid),
                        val: Box::new(move |i| if s[i].sent == 0 { Val::Skip } else { (if banded { s[i].max } else { s[i].avg }).map_or(Val::Gap, Val::V) }),
                        band: None,
                        spike: None,
                    }
                })
                .collect();
            chart::line_chart(ui, "routeChart", v, &mut self.it, &defs, Cfg { height: 280.0 * self.hs, fmt: |x| fmt_ms(Some(x)), unit: "ms", clip: true, y_max_fixed: None, min_y_max: 20.0, fail_marks: None });

            self.route_line(ui);
            if v.exit_node {
                muted(ui, "Hop pings are paused while a Tailscale exit node is on.", 12.0);
            }
            // one plain-language line per route
            let ps = self.route_paths();
            ui.add_space(6.0);
            for pth in &ps {
                let (first, prev, bad) = self.route_verdict(v, pth);
                let name = route_name(pth);
                let rc = series(&p, pth);
                let mut parts = vec![(format!("{name} "), tfb(11.0, rc))];
                if bad < 5 {
                    parts.push((format!("Not enough {name} spikes in this range to compare yet. Pick a range that includes an evening burst."), tf(13.0, p.text2)));
                } else if let Some(f) = first {
                    let fip = v.ips[f].clone().unwrap_or_else(|| crate::config::hosts()[f].host.as_str().to_string());
                    parts.push((format!("{name}'s spikes show up from {} ({fip}) onward.", crate::config::hosts()[f].label.as_str()), tfb(13.0, p.text)));
                    let before = match prev {
                        Some(pr) => format!(" ({} was fine)", crate::config::hosts()[pr].label.as_str()),
                        None => " (your router was fine)".into(),
                    };
                    let where_ = if fip.parse::<std::net::Ipv4Addr>().is_ok_and(|a| !crate::config::is_isp_internal(a)) { ", outside your ISP." } else { ", inside your ISP's network." };
                    parts.push((format!(" The delay starts at that device or the link just before it{before}{where_}"), tf(13.0, p.text2)));
                } else {
                    parts.push((format!("No device on the {name} route was consistently slow during its {bad} bad seconds."), tf(13.0, p.text2)));
                }
                rich(ui, &parts);
            }
            ui.add_space(8.0);

            // table: devices in path order
            let firsts: Vec<usize> = ps.iter().filter_map(|pth| self.route_verdict(v, pth).0).collect();
            let match_head = if ps.len() > 1 { "SLOW DURING GOOGLE / CLOUDFLARE SPIKES".to_string() } else { format!("SLOW DURING {} SPIKES", route_name(ps[0]).to_uppercase()) };
            let rows: Vec<usize> = items.iter().filter(|x| !x.end).map(|x| x.h).collect();
            let hidden = self.route_hidden.clone();
            let compact = ui.available_width() < 820.0;
            let match_help = "Of the seconds where the end of the route spiked or lost a ping, how many had this device slow too";
            if compact {
                muted(ui, format!("Bars: {}", match_head.to_lowercase()), 12.0).on_hover_text(match_help);
            }
            egui::ScrollArea::horizontal().id_salt("routeScroll").show(ui, |ui| {
                egui::Grid::new("routeTable")
                    .num_columns(if compact { 4 } else { 6 })
                    .spacing(Vec2::new(16.0, 7.0))
                    .min_col_width(60.0)
                    .with_row_color(move |row, _| {
                        if row == 0 {
                            return None;
                        }
                        rows.get(row - 1).filter(|h| firsts.contains(h)).map(|_| p.critical.gamma_multiply(0.10))
                    })
                    .show(ui, |ui| {
                        for hd in ["DEVICE", "ROUTE", "MEDIAN", "WORST", "LOST"] {
                            if !(compact && hd == "ROUTE") {
                                ui.label(RichText::new(hd).size(11.0).color(p.muted));
                            }
                        }
                        if !compact {
                            ui.label(RichText::new(&match_head).size(11.0).color(p.muted)).on_hover_text(match_help);
                        }
                        ui.end_row();
                        for x in items.iter().filter(|x| !x.end) {
                            let off = hidden.contains(x.key);
                            let dim = |c: Color32| if off { c.gamma_multiply(0.45) } else { c };
                            let st = &v.stats[x.h];
                            let r = v.route.hops[x.h].as_ref();
                            let dead = st.sent > 0 && st.lost == st.sent;
                            let matches = |ui: &mut Ui| {
                                ui.vertical(|ui| {
                                    ui.spacing_mut().item_spacing.y = 2.0;
                                    if dead {
                                        ui.label(RichText::new("–").color(dim(p.text)));
                                        return;
                                    }
                                    for pth in ps.iter().filter(|pth| crate::config::hosts()[x.h].on_path(pth)) {
                                        let pi = if *pth == "google" { 0 } else { 1 };
                                        let m = r.and_then(|m| m.per_path[pi]);
                                        ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing.x = 6.0;
                                            if ps.len() > 1 {
                                                let (rr, _) = ui.allocate_exact_size(Vec2::new(68.0, 16.0), egui::Sense::hover());
                                                ui.painter().text(rr.left_center(), egui::Align2::LEFT_CENTER, route_name(pth), fid(13.0), dim(series(&p, pth)));
                                            }
                                            match m {
                                                Some((hit, seen)) if seen > 0 => {
                                                    let pc = (hit as f64 / seen as f64 * 100.0).round();
                                                    let (rr, _) = ui.allocate_exact_size(Vec2::new((pc as f32 * 0.4).max(2.0), 6.0), egui::Sense::hover());
                                                    ui.painter().rect_filled(rr, 3.0, dim(p.critical));
                                                    ui.label(RichText::new(format!("{pc}%")).size(13.0).color(dim(p.text)));
                                                    ui.label(RichText::new(format!("({hit} of {seen})")).size(13.0).color(dim(p.muted)));
                                                }
                                                _ => {
                                                    ui.label(RichText::new("–").size(13.0).color(dim(if ps.len() > 1 { p.muted } else { p.text })));
                                                }
                                            }
                                        });
                                    }
                                });
                            };
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 1.0;
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 6.0;
                                    swatch(ui, dim(series(&p, x.cid)));
                                    ui.label(bold(&x.label, 13.0).color(dim(p.text)));
                                });
                                let ip = v.ips[x.h].clone().unwrap_or_else(|| crate::config::hosts()[x.h].host.as_str().to_string());
                                ui.horizontal(|ui| {
                                    ui.add_space(16.0);
                                    ui.label(RichText::new(format!("{ip} · {}", crate::config::hosts()[x.h].note.as_str())).size(12.0).color(dim(p.muted)));
                                });
                                if compact {
                                    ui.horizontal(|ui| {
                                        ui.add_space(16.0);
                                        matches(ui);
                                    });
                                }
                            });
                            if !compact {
                                route_tag(ui, &p, x.route, off);
                            }
                            ui.label(RichText::new(if dead { "no reply".to_string() } else { format!("{} ms", fmt_ms(r.map(|m| m.median))) }).size(13.0).color(dim(p.text)));
                            ui.label(RichText::new(format!("{} ms", fmt_ms(st.max))).size(13.0).color(dim(p.text)));
                            ui.label(RichText::new(if st.lost > 0 { format!("{} ({:.1}%)", st.lost, st.loss_pct) } else { "0".into() }).size(13.0).color(dim(p.text)));
                            if !compact {
                                matches(ui);
                            }
                            ui.end_row();
                        }
                    });
            });
        });
    }

    fn net_card(&mut self, ui: &mut Ui, v: &View) {
        let p = pal(ui);
        let s = &v.net_series;
        card(ui, |ui| {
            Self::chart_head(ui, "Bandwidth usage", "Mbps on this PC's network adapter", |ui| {
                Self::legend_cross(ui, "Adapter errors");
                Self::legend_line(ui, series(&p, "up"), "Upload");
                Self::legend_line(ui, series(&p, "down"), "Download");
            });
            let defs = vec![
                LineDef { label: "Download".into(), color: series(&p, "down"), val: Box::new(move |i| s[i].rx.map_or(Val::Gap, |x| Val::V(to_mbps(x.0)))), band: None, spike: None },
                LineDef { label: "Upload".into(), color: series(&p, "up"), val: Box::new(move |i| s[i].tx.map_or(Val::Gap, |x| Val::V(to_mbps(x.0)))), band: None, spike: None },
            ];
            let marks = move |i: usize| s[i].e.is_some_and(|e| e.1 > 0.0);
            chart::line_chart(ui, "netChart", v, &mut self.it, &defs, Cfg { height: 220.0 * self.hs, fmt: |x| fmt_mbps(Some(x)), unit: "Mbps", clip: false, y_max_fixed: None, min_y_max: 1.0, fail_marks: Some(&marks) });
        });
    }

    /// Several cards side by side, equal widths.
    fn row(&mut self, ui: &mut Ui, v: &View, cells: &[Cell]) {
        if cells.len() == 1 {
            return self.cell(ui, v, cells[0]);
        }
        let gap = 16.0;
        let cw = (ui.available_width() - gap * (cells.len() as f32 - 1.0)) / cells.len() as f32;
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for &c in cells {
                ui.allocate_ui_with_layout(Vec2::new(cw, 0.0), Layout::top_down(Align::Min), |ui| {
                    ui.set_width(cw);
                    ui.spacing_mut().item_spacing.y = 16.0;
                    self.cell(ui, v, c);
                });
            }
        });
    }

    fn cell(&mut self, ui: &mut Ui, v: &View, c: Cell) {
        match c {
            Cell::Ping => self.ping_card(ui, v),
            Cell::Loss => self.loss_card(ui, v),
            Cell::Route => self.route_card(ui, v),
            Cell::Net => self.net_card(ui, v),
            Cell::Dns => self.dns_card(ui, v),
            Cell::Wifi => self.wifi_card(ui, v),
            Cell::Events => self.events_card(ui, v),
        }
    }

    /// Wide windows get charts side by side; narrow ones stack them.
    fn charts(&mut self, ui: &mut Ui, v: &View) {
        let w = ui.available_width();
        let wifi = v.wifi.connected || v.wifi.has_history;
        // the loss chart only appears once something in the range was lost
        let loss = self.vis_hosts().iter().any(|&h| v.stats[h].lost > 0);
        let wide = w >= 1700.0;
        // ping and loss share a row only on a wide window that isn't zoomed in
        self.wide = wide && loss && self.zoom <= 1.001;
        if self.wide {
            self.row(ui, v, &[Cell::Ping, Cell::Loss]);
            self.wide = false;
        } else {
            self.cell(ui, v, Cell::Ping);
            if loss {
                self.cell(ui, v, Cell::Loss);
            }
        }
        self.cell(ui, v, Cell::Route);
        if wide {
            let row: &[Cell] = if wifi { &[Cell::Net, Cell::Dns, Cell::Wifi] } else { &[Cell::Net, Cell::Dns] };
            self.row(ui, v, row);
        } else {
            self.cell(ui, v, Cell::Net);
            if wifi && w >= 900.0 {
                self.row(ui, v, &[Cell::Dns, Cell::Wifi]);
            } else {
                self.cell(ui, v, Cell::Dns);
                if wifi {
                    self.cell(ui, v, Cell::Wifi);
                }
            }
        }
        self.cell(ui, v, Cell::Events);
    }

    fn dns_card(&mut self, ui: &mut Ui, v: &View) {
        let p = pal(ui);
        let this = self;
        {
            let s = &v.dns_series;
            card(ui, |ui| {
                Self::chart_head(ui, "DNS lookup time", &format!("ms to resolve {DNS_TEST_HOST}"), |ui| {
                    Self::legend_cross(ui, "Failed lookup");
                });
                let defs = vec![LineDef { label: "DNS".into(), color: series(&p, "dns"), val: Box::new(move |i| s[i].avg.map_or(Val::Skip, Val::V)), band: None, spike: None }];
                let marks = move |i: usize| s[i].fail.is_some_and(|f| f > 0.0);
                chart::line_chart(ui, "dnsChart", v, &mut this.it, &defs, Cfg { height: 200.0 * this.hs, fmt: |x| fmt_ms(Some(x)), unit: "ms", clip: true, y_max_fixed: None, min_y_max: 20.0, fail_marks: Some(&marks) });
            });
        }
    }

    fn wifi_card(&mut self, ui: &mut Ui, v: &View) {
        let p = pal(ui);
        let s = &v.wifi_series;
        card(ui, |ui| {
            Self::chart_head(ui, "Wi-Fi signal", "% signal quality, higher is better", |_| {});
            let defs = vec![LineDef { label: "Signal".into(), color: series(&p, "wifi"), val: Box::new(move |i| s[i].map_or(Val::Skip, Val::V)), band: None, spike: None }];
            chart::line_chart(ui, "wifiChart", v, &mut self.it, &defs, Cfg { height: 200.0 * self.hs, fmt: |x| format!("{}", x.round() as i64), unit: "%", clip: false, y_max_fixed: Some(100.0), min_y_max: 1.0, fail_marks: None });
        });
    }

    fn events_card(&self, ui: &mut Ui, v: &View) {
        let p = pal(ui);
        let evs: Vec<_> = v.events.iter().filter(|e| e.host == nh() || self.vis_hosts().contains(&e.host)).collect();
        card(ui, |ui| {
            Self::chart_head(ui, "Events", "spikes, dropped pings and failed DNS lookups in the selected range", |_| {});
            if evs.is_empty() {
                ui.add_space(10.0);
                ui.vertical_centered(|ui| {
                    muted(ui, format!("No spikes, packet loss or DNS failures in this range{}.", if self.all_shown() { "" } else { " for the selected hosts" }), 13.0);
                });
                ui.add_space(10.0);
                return;
            }
            let today = Local::now().date_naive();
            // the first three columns take about 340; the details wrap in the rest
            let details = (ui.available_width() - 340.0).max(220.0);
            egui::ScrollArea::both().max_height(320.0).auto_shrink([false, true]).show(ui, |ui| {
                egui::Grid::new("events").num_columns(4).spacing(Vec2::new(16.0, 8.0)).striped(false).show(ui, |ui| {
                    for hd in ["TIME", "SOURCE", "TYPE", "DETAILS"] {
                        ui.label(RichText::new(hd).size(11.0).color(p.muted));
                    }
                    ui.end_row();
                    for e in evs {
                        let ongoing = e.end >= v.now - 2500;
                        let dur = e.end - e.t;
                        let day = Local.timestamp_millis_opt(e.t).single().map(|d| d.date_naive());
                        let when = if day == Some(today) { fmt_time(e.t, true) } else { format!("{} {}", fmt_day(e.t), fmt_time(e.t, true)) };
                        ui.label(RichText::new(when).size(13.0));
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            let (key, label) = if e.kind == EventKind::Route { ("gend", "ISP route") } else if e.kind == EventKind::Exit { ("gend", "Tailscale") } else if e.host == nh() { ("dns", "DNS") } else { (crate::config::hosts()[e.host].id.as_str(), crate::config::hosts()[e.host].label.as_str()) };
                            swatch(ui, series(&p, key));
                            ui.label(RichText::new(label).size(13.0));
                        });
                        let (icon, ic, fg, type_label) = match e.kind {
                            EventKind::Spike => ("▲", p.warning, Color32::from_rgb(0x11, 0x11, 0x11), "Spike"),
                            EventKind::Loss => ("✕", p.critical, Color32::WHITE, "Packet loss"),
                            EventKind::Dns => ("!", p.serious, Color32::from_rgb(0x11, 0x11, 0x11), "DNS failed"),
                            EventKind::Route => ("↻", series(&p, "google"), Color32::WHITE, "Route changed"),
                            EventKind::Exit => ("↔", series(&p, "google"), Color32::WHITE, "Exit node"),
                        };
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            let (r, _) = ui.allocate_exact_size(Vec2::splat(16.0), egui::Sense::hover());
                            ui.painter().rect_filled(r, 4.0, ic);
                            ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, icon, bfid(10.0), fg);
                            ui.label(bold(type_label, 13.0));
                        });
                        let plural = |n: u32| if n > 1 { "s" } else { "" };
                        let det: Vec<(String, TextFormat)> = match e.kind {
                            EventKind::Spike => {
                                let mut s = format!("Peak {} ms (normal ≈ {} ms)", fmt_ms(Some(e.peak)), e.base as i64);
                                if e.count > 1 {
                                    s += &format!(" · {} pings over {}", e.count, fmt_dur(dur + 1000));
                                }
                                vec![(s, tf(13.0, p.text))]
                            }
                            EventKind::Loss => {
                                let mut s = format!("{} ping{} lost", e.count, plural(e.count));
                                if e.count > 1 {
                                    s += &format!(" over {}", fmt_dur(dur + 1000));
                                }
                                let mut v = vec![(s, tf(13.0, p.text))];
                                if ongoing {
                                    v.push((" · ".into(), tf(13.0, p.text)));
                                    v.push(("ongoing".into(), tfb(13.0, p.text)));
                                }
                                v
                            }
                            EventKind::Route | EventKind::Exit => vec![(e.text.clone(), tf(13.0, p.text))],
                            EventKind::Dns => vec![(format!("Couldn't resolve {DNS_TEST_HOST}"), tf(13.0, p.text))],
                        };
                        // a column of its own, so the row grows with wrapped text; padded to sit level
                        ui.vertical(|ui| {
                            ui.set_width(details);
                            ui.spacing_mut().item_spacing.y = 0.0;
                            ui.add_space(6.0);
                            rich(ui, &det);
                        });
                        ui.end_row();
                    }
                });
            });
        });
    }

    fn footer(ui: &mut Ui) {
        let p = pal(ui);
        ui.add_space(4.0);
        ui.add(egui::Label::new(RichText::new("The router is the baseline: if it drops or spikes too, the problem is inside your home network; if only Google and Cloudflare do, it's your ISP or beyond.").size(12.0).color(p.muted)).wrap());
        ui.add(
            egui::Label::new(
                RichText::new(format!(
                    "A spike is a ping at least 2× the recent median and at least 40 ms above it. Switching a Tailscale exit node on or off starts a new median. Pings every second, DNS every 10 seconds; the last {} days are kept.",
                    keep_days()
                ))
                .size(12.0)
                .color(p.muted),
            )
            .wrap(),
        );
    }

    /// The hover box next to the pointer.
    fn tooltip(&mut self, ctx: &egui::Context, v: &View) {
        let (Some(chart_id), Some(pos)) = (self.it.hover_chart, self.it.pointer) else { return };
        if self.it.drag.is_some() {
            return;
        }
        let Some(hi) = hover_idx(v, self.it.hover_t) else { return };
        let screen = ctx.content_rect();
        let mut at = pos + Vec2::new(16.0, 14.0);
        if at.x + self.tip_size.x > screen.right() - 8.0 {
            at.x = pos.x - self.tip_size.x - 16.0;
        }
        if at.y + self.tip_size.y > screen.bottom() - 8.0 {
            at.y = pos.y - self.tip_size.y - 14.0;
        }
        at.y = at.y.max(8.0);
        let t0 = v.start + hi as i64 * v.bucket_ms;
        let secs = v.bucket_ms < 60000;
        let day = if v.to - v.from > 20 * 3_600_000 { format!("{} ", fmt_day(t0)) } else { String::new() };
        let head = if v.bucket_ms <= 1000 { format!("{day}{}", fmt_time(t0, true)) } else { format!("{day}{} – {}", fmt_time(t0, secs), fmt_time(t0 + v.bucket_ms, secs)) };
        let items = self.route_items();
        let route_hidden = self.route_hidden.clone();
        let vis = self.vis_hosts();
        let r = egui::Area::new(egui::Id::new("tip")).order(egui::Order::Tooltip).fixed_pos(at).interactable(false).show(ctx, |ui| {
            let p = pal(ui);
            egui::Frame::new().fill(p.s1).stroke(Stroke::new(1.0, p.border)).corner_radius(8).inner_margin(Margin::symmetric(10, 8)).shadow(egui::Shadow { offset: [0, 6], blur: 24, spread: 0, color: Color32::from_black_alpha(60) }).show(ui, |ui| {
                ui.set_min_width(230.0);
                ui.spacing_mut().item_spacing.y = 3.0;
                ui.label(bold(head, 12.0).color(p.text2));
                ui.add_space(3.0);
                let row = |ui: &mut Ui, color: Color32, name: &str, val: String, right: String| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 7.0;
                        swatch(ui, color);
                        ui.label(RichText::new(name).size(12.0));
                        ui.label(bold(val, 12.0));
                        if !right.is_empty() {
                            ui.add_space(4.0);
                            ui.label(RichText::new(right).size(12.0).color(p.muted));
                        }
                    });
                };
                if chart_id == "routeChart" {
                    for x in items.iter().filter(|x| !route_hidden.contains(x.key)) {
                        let b = v.series[x.h][hi];
                        let val = if b.sent == 0 {
                            "no data".to_string()
                        } else if b.avg.is_none() {
                            "all lost".into()
                        } else {
                            format!("{} ms", fmt_ms(if v.bucket_ms > 1000 { b.max } else { b.avg }))
                        };
                        let lost = if b.lost > 0 { format!("{} lost", b.lost) } else { String::new() };
                        row(ui, series(&p, x.cid), &x.label, val, lost);
                    }
                    return;
                }
                for &h in &vis {
                    let b = v.series[h][hi];
                    let val = if b.sent == 0 {
                        "no data".to_string()
                    } else if b.avg.is_none() {
                        "all lost".into()
                    } else {
                        format!("{} ms", fmt_ms(b.avg))
                    };
                    let rng = if b.avg.is_some() && v.bucket_ms > 1000 { format!("{}–{}", fmt_ms(b.min), fmt_ms(b.max)) } else { String::new() };
                    row(ui, series(&p, crate::config::hosts()[h].id.as_str()), crate::config::hosts()[h].label.as_str(), val, rng);
                    let mut ex: Vec<(String, TextFormat)> = vec![];
                    if b.lost > 0 {
                        ex.push(("✕".into(), tf(12.0, p.critical)));
                        ex.push((format!(" {}/{} lost   ", b.lost, b.sent), tf(12.0, p.text2)));
                    }
                    if b.sp > 0 {
                        ex.push(("▲".into(), tf(12.0, p.warning)));
                        ex.push((format!(" {} spike{}", b.sp, if b.sp > 1 { "s" } else { "" }), tf(12.0, p.text2)));
                    }
                    if !ex.is_empty() {
                        ui.horizontal(|ui| {
                            ui.add_space(17.0);
                            rich(ui, &ex);
                        });
                    }
                }
                ui.separator();
                let nb = v.net_series[hi];
                if let (Some(rx), Some(tx)) = (nb.rx, nb.tx) {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 7.0;
                        swatch(ui, series(&p, "down"));
                        ui.label(RichText::new("Down").size(12.0));
                        ui.label(bold(format!("{} Mbps", fmt_mbps(Some(to_mbps(rx.0)))), 12.0));
                        swatch(ui, series(&p, "up"));
                        ui.label(RichText::new("Up").size(12.0));
                        ui.label(bold(format!("{} Mbps", fmt_mbps(Some(to_mbps(tx.0)))), 12.0));
                    });
                }
                if nb.e.is_some_and(|e| e.1 > 0.0) {
                    rich(ui, &[("✕".into(), tf(12.0, p.critical)), (" adapter errors/drops".into(), tf(12.0, p.text2))]);
                }
                let db = v.dns_series[hi];
                if db.avg.is_some() || db.fail.is_some_and(|f| f > 0.0) {
                    let right = if db.fail.is_some_and(|f| f > 0.0) && db.avg.is_some() { "some failed".to_string() } else { String::new() };
                    let val = db.avg.map_or("failed".to_string(), |a| format!("{} ms", fmt_ms(Some(a))));
                    row(ui, series(&p, "dns"), "DNS", val, right);
                }
                if let Some(w) = v.wifi_series[hi] {
                    row(ui, series(&p, "wifi"), "Wi-Fi", format!("{}%", w.round() as i64), String::new());
                }
            });
        });
        self.tip_size = r.response.rect.size();
    }

    fn update_title(&mut self, ctx: &egui::Context) {
        let Some(v) = &self.view else { return };
        let parts: Vec<String> = self
            .main_hosts()
            .iter()
            .map(|&h| {
                let c = v.stats[h].current;
                format!("{} {}", crate::config::hosts()[h].label.chars().next().unwrap_or('?'), if c.is_none() { "✕".to_string() } else { fmt_ms(c) })
            })
            .collect();
        let title = format!("{} ms — PingWatch", parts.join(" · "));
        if title != self.title {
            ctx.send_viewport_cmd(ViewportCommand::Title(title.clone()));
            self.title = title;
        }
    }
}

impl App {
    /// "Route found automatically · checked 3 h ago · Check now", under the route chart.
    fn route_line(&mut self, ui: &mut Ui) {
        let p = pal(ui);
        let status = crate::route::STATUS.lock().map(|s| s.clone()).unwrap_or_default();
        if status.message != self.route_msg && !status.running {
            self.route_info = Route::load(&self.shared.data_dir);
            self.route_msg = status.message.clone();
        }
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let checked = if self.route_info.checked_at > 0 {
                format!("Route found automatically · checked {}", ago(self.route_info.checked_at))
            } else {
                "Route not checked yet".to_string()
            };
            muted(ui, checked, 12.0);
            if let Some(last) = self.route_info.log.last() {
                muted(ui, format!("· last change {} {}", fmt_day(last.t), fmt_time(last.t, false)), 12.0).on_hover_text(&last.text);
            }
            if status.running {
                ui.spinner();
                muted(ui, &status.message, 12.0);
            } else {
                if ui.add(egui::Button::new(RichText::new("Check now").size(12.0)).small()).on_hover_text("Trace the route to Google and Cloudflare again (takes up to a minute)").clicked() {
                    crate::route::check_now(self.shared.clone());
                }
                if !status.message.is_empty() {
                    muted(ui, &status.message, 12.0);
                }
            }
        });
        let _ = p;
    }

    fn settings_window(&mut self, ctx: &egui::Context) {
        let Some(mut d) = self.draft.take() else { return };
        let mut open = true;
        let mut close = false;
        let mut save = false;
        let screen = ctx.content_rect();
        let width = (screen.width() - 48.0).clamp(240.0, 560.0);
        let max_height = (screen.height() - 90.0).max(160.0);
        egui::Window::new(bold("Settings", 16.0))
            .collapsible(false)
            .resizable(false)
            .open(&mut open)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .default_width(width)
            .min_width(width)
            .max_width(width)
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().max_height(max_height).show(ui, |ui| {
                ui.set_width(width - 20.0);
                let p = pal(ui);
                ui.spacing_mut().item_spacing.y = 8.0;
                ui.label(bold("Hosts to ping", 14.0));
                // fixed widths: inside a window that sizes itself, text boxes otherwise shrink to nothing
                let (cw1, cw2) = ((width * 0.24).min(150.0), (width * 0.38).min(220.0));
                let fixed = |ui: &mut Ui, w: f32, text: RichText| {
                    ui.allocate_ui_with_layout(Vec2::new(w, 28.0), Layout::left_to_right(Align::Center), |ui| {
                        ui.set_min_width(w);
                        ui.add(egui::Label::new(text).truncate());
                    });
                };
                for (name, addr) in [("Google", GOOGLE_IP), ("Cloudflare", CLOUDFLARE_IP)] {
                    ui.horizontal_wrapped(|ui| {
                        fixed(ui, cw1, RichText::new(name));
                        fixed(ui, cw2, RichText::new(addr).color(p.muted));
                        ui.label(RichText::new("built in").size(12.0).color(p.muted));
                    });
                }
                ui.horizontal_wrapped(|ui| {
                    fixed(ui, cw1, RichText::new("Router"));
                    ui.add_sized([cw2, 28.0], egui::TextEdit::singleline(&mut d.s.router));
                    ui.label(RichText::new("your local baseline").size(12.0).color(p.muted));
                });
                let mut remove = None;
                for (i, e) in d.s.extra.iter_mut().enumerate() {
                    ui.horizontal_wrapped(|ui| {
                        ui.add_sized([cw1, 28.0], egui::TextEdit::singleline(&mut e.label));
                        ui.add_sized([cw2, 28.0], egui::TextEdit::singleline(&mut e.address));
                        if ui.button("Remove").clicked() {
                            remove = Some(i);
                        }
                    });
                }
                if let Some(i) = remove {
                    d.s.extra.remove(i);
                }
                if d.s.extra.len() < MAX_EXTRA {
                    ui.horizontal_wrapped(|ui| {
                        ui.add_sized([cw1, 28.0], egui::TextEdit::singleline(&mut d.new_label).hint_text("Name, e.g. Game server"));
                        ui.add_sized([cw2, 28.0], egui::TextEdit::singleline(&mut d.new_addr).hint_text("IP address or host name"));
                        if ui.button("Add").clicked() {
                            if d.new_label.trim().is_empty() || !valid_address(&d.new_addr) {
                                d.error = Some("Give the new host a name and an IP address or host name (like game.example.com).".into());
                            } else {
                                let taken: Vec<String> = crate::config::hosts().iter().map(|h| h.id.clone()).chain(d.s.extra.iter().map(|e| e.id.clone())).collect();
                                let id = crate::settings::new_id(&d.new_label, &taken);
                                d.s.extra.push(ExtraHost { id, label: d.new_label.trim().to_string(), address: d.new_addr.trim().to_string() });
                                d.new_label.clear();
                                d.new_addr.clear();
                                d.error = None;
                            }
                        }
                    });
                }
                muted(ui, "Extra hosts get their own card, chart line and loss lane. Their history is kept under their own name.", 12.0);
                ui.separator();
                ui.label(bold("History", 14.0));
                ui.horizontal_wrapped(|ui| {
                    ui.label("Keep the last");
                    egui::ComboBox::from_id_salt("keepDays").selected_text(format!("{} days", d.s.keep_days)).width(110.0).show_ui(ui, |ui| {
                        for k in KEEP_CHOICES {
                            ui.selectable_value(&mut d.s.keep_days, k, format!("{k} days"));
                        }
                    });
                });
                if d.s.keep_days < d.original.keep_days {
                    ui.label(RichText::new(format!("History older than {} days will be deleted.", d.s.keep_days)).size(12.0).color(p.serious));
                }
                muted(ui, "Today and yesterday stay in history.csv. Older days are packed into one .csv.xz file per day in the history folder.", 12.0);
                ui.separator();
                ui.label(bold("ISP route", 14.0));
                muted(ui, "Found by tracing the route to Google and Cloudflare once a day. When it changes you get a notification and the hops follow it.", 12.0);
                self.route_line(ui);
                for l in self.route_info.log.iter().rev().take(3) {
                    ui.label(RichText::new(format!("{} {} — {}", fmt_day(l.t), fmt_time(l.t, false), l.text)).size(12.0).color(p.text2));
                }
                ui.separator();
                ui.label(bold("Updates", 14.0));
                #[cfg(target_os = "windows")]
                ui.checkbox(&mut d.s.auto_update, "Install new versions from GitHub by itself, while this window is closed");
                #[cfg(target_os = "macos")]
                ui.horizontal_wrapped(|ui| {
                    muted(ui, format!("Version {}", env!("CARGO_PKG_VERSION")), 12.0);
                    ui.hyperlink_to("Download updates from GitHub", "https://github.com/JustSad42/pingwatch/releases/latest");
                });
                #[cfg(target_os = "windows")]
                ui.horizontal_wrapped(|ui| {
                    let state = updater::state();
                    let text = match &state {
                        State::Idle => String::new(),
                        State::Checking => "Checking GitHub…".to_string(),
                        State::UpToDate => "This is the newest version.".to_string(),
                        State::Ready { version, .. } => format!("Version {version} is downloaded."),
                        State::Error(e) => e.clone(),
                    };
                    muted(ui, format!("Version {}", updater::VERSION), 12.0);
                    match state {
                        State::Checking => {
                            ui.spinner();
                        }
                        State::Ready { .. } => {
                            if ui.small_button("Install and restart").clicked() {
                                updater::install(&self.shared);
                            }
                        }
                        _ => {
                            if ui.small_button("Check for updates").clicked() {
                                let dir = self.shared.data_dir.clone();
                                std::thread::spawn(move || updater::check(&dir));
                            }
                        }
                    }
                    muted(ui, text, 12.0);
                });
                if let Some(e) = &d.error {
                    ui.label(RichText::new(e).color(p.critical).size(13.0));
                }
                ui.separator();
                ui.horizontal_wrapped(|ui| {
                    if ui.add(egui::Button::new(bold("Save", 13.0).color(Color32::WHITE)).fill(series(&p, "google")).stroke(Stroke::NONE)).clicked() {
                        save = true;
                    }
                    if ui.button("Cancel").clicked() {
                        close = true;
                    }
                    if d.s != d.original {
                        muted(ui, "Monitoring restarts to apply the changes (a few seconds).", 12.0);
                    }
                });
                });
            });
        if save {
            d.s.router = d.s.router.trim().to_string();
            for e in d.s.extra.iter_mut() {
                e.label = e.label.trim().to_string();
                e.address = e.address.trim().to_string();
            }
            if !valid_ip(&d.s.router) {
                d.error = Some("The router needs an IP address, like 192.168.1.1.".into());
            } else if let Some(e) = d.s.extra.iter().find(|e| e.label.is_empty() || !valid_address(&e.address)) {
                d.error = Some(format!("Check the name and address of “{}”.", if e.label.is_empty() { &e.address } else { &e.label }));
            } else if d.s == d.original {
                close = true;
            } else {
                match d.s.save(&self.shared.data_dir) {
                    Ok(()) => crate::restart(),
                    Err(e) => d.error = Some(format!("Couldn't save the settings: {e}")),
                }
            }
        }
        if open && !close {
            self.draft = Some(d);
        }
    }
}

fn route_tag(ui: &mut Ui, p: &Pal, r: &str, off: bool) {
    let (label, color) = match r {
        "shared" => ("Shared", p.text2),
        other => (route_name(other), series(p, other)),
    };
    let color = if off { color.gamma_multiply(0.45) } else { color };
    let border = if r == "shared" { p.border } else { color };
    egui::Frame::new().stroke(Stroke::new(1.0, border)).corner_radius(9).inner_margin(Margin::symmetric(8, 1)).show(ui, |ui| {
        ui.label(bold(label, 11.0).color(color));
    });
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.handle_inbox(ctx);
        self.zoom = ctx.zoom_factor();
        while let Ok((id, v)) = self.rx.try_recv() {
            if id == self.req_id {
                self.view = Some(v);
                self.busy = false;
                self.update_title(ctx);
            }
        }
        let minimized = ctx.input(|i| i.viewport().minimized.unwrap_or(false));
        if !self.visible || minimized {
            return; // nothing on screen: no refreshes (monitoring carries on in its own threads)
        }
        let ready = self.shared.ready.load(std::sync::atomic::Ordering::Relaxed);
        if !ready {
            ctx.request_repaint_after(Duration::from_millis(200));
            return;
        }
        let every = self.refresh_every();
        let due = self.last_fetch.is_none_or(|t| t.elapsed() + Duration::from_millis(50) >= every);
        if due && !self.busy && self.it.drag.is_none() {
            self.refresh(ctx);
        }
        let wait = self.last_fetch.map_or(every, |t| every.saturating_sub(t.elapsed()));
        ctx.request_repaint_after(wait.max(Duration::from_millis(50)));
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        #[cfg(target_os = "windows")]
        let keep_monitoring = true;
        #[cfg(target_os = "macos")]
        let keep_monitoring = crate::tray::available();
        if keep_monitoring && ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.hide_window(&ctx);
        }
        if std::mem::take(&mut self.background_at_start) {
            self.visible = false;
            crate::WINDOW_VISIBLE.store(false, std::sync::atomic::Ordering::Relaxed);
            #[cfg(target_os = "macos")]
            crate::winutil::hide_after_first_frame();
        }
        let p = pal(ui);
        self.it.hovered_any = false;
        self.it.zoom = None;
        let view = self.view.clone();
        egui::CentralPanel::default().frame(egui::Frame::new().fill(p.s0)).show(ui, |ui| {
            let scroll = egui::ScrollArea::both().auto_shrink([false, false]).show(ui, |ui| {
                // size from the window, not from last frame's content (that feeds back and creeps wider)
                // fill the window: side margins grow a little with width, charts grow with height
                let screen = ctx.content_rect();
                let full = screen.width() - 14.0;
                let pad = (full * 0.02).clamp(16.0, 40.0);
                let w = full - pad * 2.0;
                self.hs = (screen.height() / 900.0).clamp(0.7, 1.8);
                egui::Frame::new().inner_margin(Margin { left: pad as i8, right: 0, top: 20, bottom: 40 }).show(ui, |ui| {
                    ui.set_width(w.max(300.0));
                    ui.spacing_mut().item_spacing.y = 12.0;
                    self.header(ui, &ctx);
                    self.custom_row(ui, &ctx);
                    let Some(v) = view else {
                        ui.add_space(40.0);
                        ui.vertical_centered(|ui| {
                            ui.spinner();
                            muted(ui, "Reading your ping history…", 13.0);
                        });
                        return;
                    };
                    let v = &*v;
                    self.diag(ui, v);
                    self.hostbar(ui);
                    ui.spacing_mut().item_spacing.y = 16.0;
                    self.cards(ui, v);
                    self.tiles(ui, v);
                    self.charts(ui, v);

                    Self::footer(ui);
                });
            });
            self.overflow = scroll.content_size.x - scroll.inner_rect.width();
        });
        if let Some(v) = self.view.clone() {
            self.tooltip(&ctx, &v);
        }
        if self.draft.is_some() {
            self.settings_window(&ctx);
        }
        if !self.it.hovered_any && self.it.drag.is_none() {
            self.it.hover_t = None;
            self.it.hover_chart = None;
            self.it.pointer = None;
        }
        if let Some((a, b)) = self.it.zoom.take() {
            let (a, b) = (a as i64, b as i64);
            self.set_custom(&ctx, a, b.max(a + 60000));
        }
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        self.save_prefs(storage);
    }

    fn auto_save_interval(&self) -> Duration {
        Duration::from_secs(30)
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Grid;

    #[test]
    fn the_page_fits_every_window_width() {
        let shared = Arc::new(Shared::new(std::env::temp_dir(), Grid::anon(200_000, nh())));
        let now = (now_ms() / 1000) * 1000;
        {
            // enough for the long texts: losses, spikes, an exit node switch and its event
            let mut st = shared.lock();
            for i in 0..300i64 {
                let t = now - (300 - i) * 1000;
                if i == 100 {
                    shared.record_exit(&mut st, t, true, false);
                }
                for h in 0..nh() {
                    let rtt = if i % 97 == 5 { None } else if i % 89 == 7 { Some(900.0) } else { Some(40.0) };
                    shared.record_host(&mut st, h, t, rtt, false);
                }
            }
        }
        shared.ready.store(true, std::sync::atomic::Ordering::Relaxed);
        let view = Arc::new(view::build(&shared, now - 300_000, now, true, now));
        let mut wider = vec![];
        for width in [360.0, 480.0, 640.0, 853.0, 1066.0, 1366.0, 1600.0, 1920.0, 2560.0, 3840.0] {
            let ctx = egui::Context::default();
            let mut app = App::new(&eframe::CreationContext::_new_kittest(ctx.clone()), shared.clone(), 0);
            app.view = Some(view.clone());
            let mut frame = eframe::Frame::_new_kittest();
            // a few frames: grids size themselves from the one before
            for _ in 0..4 {
                let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(Pos2::ZERO, Vec2::new(width, 800.0))), ..Default::default() };
                let mut output = ctx.run_ui(input, |ui| eframe::App::ui(&mut app, ui, &mut frame));
                // This headless layout test has no renderer to consume texture uploads.
                output.textures_delta.clear();
            }
            if app.overflow > 0.5 {
                wider.push((width, app.overflow));
            }
        }
        assert!(wider.is_empty(), "wider than the window (window, excess): {wider:?}");
    }
}
