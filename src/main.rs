//! PingWatch - network monitor in one native process.
//!
//!     PingWatch                 open the window (or bring the running one to the front)
//!     PingWatch --background    start in the tray or menu bar, with the window hidden
//!     PingWatch --data DIR      use a different data folder
//!     PingWatch --selftest OUT  load a copy of the data folder, pack it, time every range (writes OUT)

#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

mod config;
mod dns;
mod history;
mod icon_draw;
#[cfg(target_os = "windows")]
mod ipc;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos::{ipc, monitor, platform as winutil};
#[cfg(target_os = "windows")]
mod monitor;
mod monitor_common;
mod pack;
mod route;
mod settings;
mod store;
#[cfg(target_os = "windows")]
mod tray;
#[cfg(target_os = "macos")]
use macos::tray;
mod ui;
#[cfg(target_os = "windows")]
mod updater;
mod view;
#[cfg(target_os = "windows")]
mod winutil;

use std::path::PathBuf;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use store::{Grid, Shared};
use tray::TrayEvent;
#[cfg(target_os = "windows")]
use tray::{MenuItem, Tray};
#[cfg(target_os = "windows")]
use ui::app::{MENU_AUTOSTART, MENU_OPEN, MENU_QUIT};
use view::Level;

static DATA_DIR: OnceLock<PathBuf> = OnceLock::new();
static CUSTOM_DATA: OnceLock<bool> = OnceLock::new();
static SHARED: OnceLock<Arc<Shared>> = OnceLock::new();
#[cfg(target_os = "windows")]
static TRAY: OnceLock<Tray> = OnceLock::new();
/// Set once the window exists: tray events then go to it.
static UI_CTX: Mutex<Option<egui::Context>> = Mutex::new(None);
static INBOX: Mutex<Vec<TrayEvent>> = Mutex::new(Vec::new());
#[cfg(target_os = "windows")]
static QUIT_EARLY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The window is on screen (a restart brings it back).
pub static WINDOW_VISIBLE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Redraw the window if there is one (from any thread).
pub fn repaint() {
    if let Some(ctx) = UI_CTX.lock().ok().and_then(|c| c.clone()) {
        ctx.request_repaint();
    }
}

/// Start a fresh PingWatch (new settings or route) and exit this one. The new one waits for this one to go.
pub fn restart() -> ! {
    restart_as(std::env::current_exe().unwrap_or_default())
}

/// The same, starting the given exe (an update moves the running one aside first).
pub fn restart_as(exe: PathBuf) -> ! {
    let mut args: Vec<String> = vec![];
    if !WINDOW_VISIBLE.load(Relaxed) {
        args.push("--background".into());
    }
    if *CUSTOM_DATA.get().unwrap_or(&false) {
        args.push("--data".into());
        args.push(DATA_DIR.get().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default());
    }
    args.push("--wait-pid".into());
    args.push(std::process::id().to_string());
    if let Err(e) = std::process::Command::new(exe).args(&args).spawn() {
        log_error(&format!("restart: {e}"));
    }
    quit();
}

/// Wait (up to 15 s) for an earlier PingWatch to exit, when restarting.
#[cfg(target_os = "windows")]
fn wait_for_pid(pid: u32) {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE};
    unsafe {
        if let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            let _ = WaitForSingleObject(h, 15000);
            let _ = CloseHandle(h);
        }
    }
}

pub fn log_error(text: &str) {
    let dir = DATA_DIR.get().cloned().unwrap_or_else(std::env::temp_dir);
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("error.log")) {
        let _ = writeln!(f, "{} [rust] {text}", chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ"));
    }
}

pub fn take_inbox() -> Vec<TrayEvent> {
    INBOX.lock().map(|mut v| std::mem::take(&mut *v)).unwrap_or_default()
}

#[cfg(target_os = "windows")]
pub fn notify(title: &str, text: &str) {
    if let Some(t) = TRAY.get() {
        t.notify(title, text);
    }
}

#[cfg(target_os = "macos")]
pub fn notify(title: &str, text: &str) {
    macos::platform::notify(title, text);
}

#[cfg(target_os = "macos")]
pub fn post_event(event: TrayEvent) {
    if let Ok(mut queue) = INBOX.lock() {
        queue.push(event);
    }
    repaint();
}

/// Stop monitoring and exit (history is flushed first).
pub fn quit() -> ! {
    if let Some(s) = SHARED.get() {
        s.quitting.store(true, Relaxed);
        s.flush();
    }
    #[cfg(target_os = "windows")]
    if let Some(t) = TRAY.get() {
        t.remove_icon();
    }
    std::process::exit(0);
}

#[cfg(target_os = "windows")]
fn menu() -> Vec<MenuItem> {
    vec![
        MenuItem { id: MENU_OPEN, label: "Open PingWatch".into(), checked: false, separator_before: false },
        MenuItem { id: MENU_AUTOSTART, label: AUTOSTART_LABEL.into(), checked: winutil::autostart_enabled(), separator_before: true },
        MenuItem { id: MENU_QUIT, label: "Stop monitoring and quit".into(), checked: false, separator_before: true },
    ]
}

#[cfg(target_os = "windows")]
pub const AUTOSTART_LABEL: &str = "Start with Windows";
#[cfg(target_os = "macos")]
pub const AUTOSTART_LABEL: &str = "Open at Login";

pub fn set_autostart(on: bool) -> Result<(), String> {
    let dir = DATA_DIR.get().cloned().unwrap_or_default();
    let custom = *CUSTOM_DATA.get().unwrap_or(&false);
    #[cfg(target_os = "windows")]
    {
        let legacy_backup = dir.parent().map(PathBuf::from).unwrap_or_else(|| dir.clone());
        let result = winutil::set_autostart(on, &dir, custom, &legacy_backup);
        if let Some(t) = TRAY.get() {
            t.set_menu(menu());
        }
        result
    }
    #[cfg(target_os = "macos")]
    {
        let result = winutil::set_autostart(on, &dir, custom);
        tray::update_autostart();
        result
    }
}

fn fnv(s: &str) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.to_lowercase().as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")[..10].to_string()
}

#[cfg(target_os = "windows")]
fn user_name() -> String {
    let u: String = std::env::var("USERNAME").unwrap_or_default().chars().filter(|c| c.is_alphanumeric()).collect();
    if u.is_empty() {
        "user".into()
    } else {
        u
    }
}

#[cfg(target_os = "windows")]
fn icon_for(level: Option<Level>) -> windows::Win32::UI::WindowsAndMessaging::HICON {
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, HICON, SM_CXSMICON};
    static CACHE: Mutex<Vec<(u8, isize)>> = Mutex::new(Vec::new());
    let key = match level {
        None => 0,
        Some(Level::Good) => 1,
        Some(Level::Warning) => 2,
        Some(Level::Serious) => 3,
        Some(Level::Critical) => 4,
    };
    if let Some(h) = CACHE.lock().ok().and_then(|c| c.iter().find(|x| x.0 == key).map(|x| x.1)) {
        return HICON(h as *mut _);
    }
    let size = (unsafe { GetSystemMetrics(SM_CXSMICON) }).clamp(16, 64) as u32;
    let icon = tray::make_icon(&icon_draw::draw_icon(size, status_color(level)), size);
    if let Ok(mut c) = CACHE.lock() {
        c.push((key, icon.0 as isize));
    }
    icon
}

pub fn status_color(level: Option<Level>) -> [u8; 3] {
    match level {
        Some(Level::Good) => [0x0c, 0xa3, 0x0c],
        Some(Level::Warning) => [0xd9, 0x96, 0x00],
        Some(Level::Serious) => [0xec, 0x83, 0x5a],
        Some(Level::Critical) => [0xd0, 0x3b, 0x3b],
        _ => [0x2a, 0x78, 0xd6],
    }
}

/// Keep the tray icon's colour and tooltip current (every 5 s, window open or not).
fn status_loop(shared: Arc<Shared>, update: impl Fn(&str, Option<Level>)) {
    let mut last_level = None;
    loop {
        std::thread::sleep(Duration::from_secs(5));
        if !shared.ready.load(Relaxed) {
            continue;
        }
        let now = store::now_ms();
        let v = view::build(&shared, now - 60_000, now, true, now);
        let d = view::diagnose(&v);
        let ms = |h: usize| view::fmt_ms(v.stats[h].current);
        let tip = format!(
            "PingWatch — {}\nGoogle {} · Cloudflare {} · Router {} ms",
            d.title,
            ms(config::GOOGLE),
            ms(config::CLOUDFLARE),
            ms(config::ROUTER)
        );
        let changed = (last_level != Some(d.level)).then_some(d.level);
        last_level = Some(d.level);
        update(&tip, changed);
    }
}

fn main() {
    std::panic::set_hook(Box::new(|info| log_error(&format!("panic: {info}"))));
    let args: Vec<String> = std::env::args().skip(1).collect();
    let background = args.iter().any(|a| a == "--background");
    let custom = args.iter().position(|a| a == "--data").and_then(|i| args.get(i + 1)).map(PathBuf::from);
    let data_dir = custom.clone().map(|d| std::path::absolute(&d).unwrap_or(d)).unwrap_or_else(default_data_dir);
    let _ = DATA_DIR.set(data_dir.clone());
    let _ = CUSTOM_DATA.set(custom.is_some());
    if let Some(pid) = args.iter().position(|a| a == "--wait-pid").and_then(|i| args.get(i + 1)).and_then(|p| p.parse().ok()) {
        #[cfg(target_os = "windows")]
        wait_for_pid(pid);
        #[cfg(target_os = "macos")]
        winutil::wait_for_pid(pid);
    }
    // what to watch: settings + the ISP route found last time
    let settings = settings::Settings::load(&data_dir);
    let route = settings::Route::load(&data_dir);
    config::init(config::build(&settings, &route), settings.keep_days);
    if let Some(i) = args.iter().position(|a| a == "--selftest") {
        return selftest(data_dir, args.get(i + 1).map(PathBuf::from).unwrap_or_else(|| "selftest.txt".into()));
    }

    // one PingWatch per data folder; a second launch just shows the window
    let key = fnv(&data_dir.to_string_lossy());
    #[cfg(target_os = "windows")]
    let channel = format!("{}-{key}", user_name());
    #[cfg(target_os = "macos")]
    let channel = key.clone();
    let Some(listener) = ipc::claim(&channel, if background { "noop" } else { "show" }) else { return };

    let cache = cache_dir().join(format!("history-{key}.cache"));
    let ids: Vec<String> = config::hosts().iter().map(|h| h.id.clone()).collect();
    let grid = match Grid::open(&cache, store::ring_for(config::keep_ms()), &ids, pack::signature(&data_dir)) {
        Ok(g) => g,
        Err(e) => {
            log_error(&format!("cache {}: {e}", cache.display()));
            winutil::ask(0, &format!("PingWatch couldn't create its cache file:\n{}\n\n{e}", cache.display()));
            return;
        }
    };
    let shared = Arc::new(Shared::new(data_dir, grid));
    let _ = SHARED.set(shared.clone());

    // read the history, then start measuring
    let s = shared.clone();
    std::thread::Builder::new()
        .name("load".into())
        .spawn(move || {
            s.load();
            s.ready.store(true, Relaxed);
            monitor::start(s.clone());
            route::schedule(s.clone());
            if let Some(ctx) = UI_CTX.lock().ok().and_then(|c| c.clone()) {
                ctx.request_repaint();
            }
            winutil::trim_memory(); // the read buffers are gone; give the pages back
        })
        .ok();

    run_window(shared, listener, background, &settings);
}

#[cfg(target_os = "windows")]
fn default_data_dir() -> PathBuf {
    std::env::current_exe().ok().and_then(|p| p.parent().map(PathBuf::from)).unwrap_or_default().join("data")
}

#[cfg(target_os = "windows")]
fn cache_dir() -> PathBuf {
    PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default()).join("PingWatch")
}

#[cfg(target_os = "macos")]
use winutil::{cache_dir, default_data_dir};

#[cfg(target_os = "windows")]
fn run_window(shared: Arc<Shared>, listener: ipc::Listener, background: bool, settings: &settings::Settings) {
    // tray icon (main thread)
    let Some(tray) = Tray::new("PingWatch — starting", icon_for(None), |e| {
        let ctx = UI_CTX.lock().ok().and_then(|c| c.clone());
        match ctx {
            Some(ctx) => {
                if let Ok(mut q) = INBOX.lock() {
                    q.push(e);
                }
                ctx.request_repaint();
            }
            None => match e {
                TrayEvent::Open | TrayEvent::Menu(MENU_OPEN) => unsafe { windows::Win32::UI::WindowsAndMessaging::PostQuitMessage(0) },
                TrayEvent::Menu(MENU_AUTOSTART) => {
                    if let Err(err) = set_autostart(!winutil::autostart_enabled()) {
                        log_error(&format!("autostart: {err}"));
                    }
                }
                TrayEvent::Menu(MENU_QUIT) => {
                    QUIT_EARLY.store(true, Relaxed);
                    unsafe { windows::Win32::UI::WindowsAndMessaging::PostQuitMessage(0) }
                }
                _ => {}
            },
        }
    }) else {
        log_error("couldn't create the tray icon");
        return;
    };
    let _ = TRAY.set(tray);
    updater::cleanup(); // this version started, so the one before it can go
    if settings.auto_update {
        updater::spawn_auto(shared.clone());
    }
    tray.set_menu(menu());
    ipc::serve(listener, move |msg| {
        if msg == "show" {
            tray.post_show();
        }
    });
    let s = shared.clone();
    std::thread::Builder::new().name("status".into()).stack_size(256 << 10).spawn(move || status_loop(s, |tip, level| tray.update(tip, level.map(|l| icon_for(Some(l)))))).ok();

    if background {
        // no window until it's asked for: stays light while it sits in the tray
        tray::run_message_loop();
        if QUIT_EARLY.load(Relaxed) {
            quit();
        }
    }

    open_window(shared, move |cc| (hwnd_of(cc), false));
}

#[cfg(target_os = "macos")]
fn run_window(shared: Arc<Shared>, listener: ipc::Listener, background: bool, _: &settings::Settings) {
    let status = shared.clone();
    open_window(shared, move |cc| {
        let menu_available = tray::init(cc);
        ipc::serve(listener, |msg| {
            if msg == "show" {
                post_event(TrayEvent::Open);
            }
        });
        if menu_available {
            std::thread::Builder::new().name("status".into())
                .spawn(move || status_loop(status, tray::update)).ok();
        }
        (0, background && menu_available)
    });
}

fn open_window(shared: Arc<Shared>, init: impl FnOnce(&eframe::CreationContext<'_>) -> (isize, bool) + 'static) {
    let mut vp = egui::ViewportBuilder::default().with_title("PingWatch").with_inner_size([1280.0, 900.0]).with_min_inner_size([360.0, 300.0]).with_app_id("PingWatch");
    vp = vp.with_icon(egui::IconData { width: 64, height: 64, rgba: icon_draw::draw_icon(64, [0x2a, 0x78, 0xd6]) });
    let opts = eframe::NativeOptions { viewport: vp, persist_window: true, renderer: eframe::Renderer::Glow, ..Default::default() };
    let s = shared.clone();
    let result = eframe::run_native(
        "PingWatch",
        opts,
        Box::new(move |cc| {
            if let Ok(mut c) = UI_CTX.lock() {
                *c = Some(cc.egui_ctx.clone());
            }
            let (hwnd, background) = init(cc);
            let mut app = ui::app::App::new(cc, s, hwnd);
            if background {
                app.start_in_background();
            }
            Ok(Box::new(app))
        }),
    );
    if let Err(e) = result {
        log_error(&format!("window: {e}"));
        winutil::ask(0, &format!("PingWatch couldn't open its window:\n\n{e}\n\nMonitoring has stopped."));
    }
    quit();
}

/// Check a data folder without touching it: copy it, load it cold, pack it, load it again warm (reusing the
/// cache), and time every range. Writes the results to `out`.
fn selftest(data_dir: PathBuf, out: PathBuf) {
    use std::fmt::Write as _;
    let mut r = String::new();
    let tmp = std::env::temp_dir().join(format!("pingwatch-selftest-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let _ = std::fs::create_dir_all(tmp.join("history"));
    let _ = std::fs::copy(data_dir.join("history.csv"), tmp.join("history.csv"));
    for (_, p) in pack::days(&data_dir) {
        let _ = std::fs::copy(&p, tmp.join("history").join(p.file_name().unwrap_or_default()));
    }
    let cache = tmp.join("selftest.cache");
    let ids: Vec<String> = config::hosts().iter().map(|h| h.id.clone()).collect();
    let ring = store::ring_for(config::keep_ms());
    let size = |dir: &std::path::Path| -> u64 {
        let csv = std::fs::metadata(dir.join("history.csv")).map(|m| m.len()).unwrap_or(0);
        csv + pack::days(dir).iter().map(|(_, p)| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0)).sum::<u64>()
    };
    let before = size(&tmp);
    {
        let grid = Grid::open(&cache, ring, &ids, pack::signature(&tmp)).expect("cache");
        let shared = Shared::new(tmp.clone(), grid);
        let t = std::time::Instant::now();
        shared.load();
        let _ = writeln!(r, "cold load (rebuild cache): {} ms", t.elapsed().as_millis());
        let t = std::time::Instant::now();
        shared.pack_if_due();
        let _ = writeln!(r, "pack: {} ms; history {:.1} MB -> {:.1} MB ({} day files)", t.elapsed().as_millis(), before as f64 / 1e6, size(&tmp) as f64 / 1e6, pack::days(&tmp).len());
        let _ = writeln!(r, "  history.csv {:.1} MB", std::fs::metadata(tmp.join("history.csv")).map(|m| m.len()).unwrap_or(0) as f64 / 1e6);
        for (d, p) in pack::days(&tmp) {
            let mut raw = 0u64;
            pack::read_day(&p, |l| raw += l.len() as u64);
            let gz = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(r, "  {d}: {:.1} MB of lines -> {:.1} MB packed (x{:.1})", raw as f64 / 1e6, gz as f64 / 1e6, raw as f64 / gz.max(1) as f64);
        }
    }
    let grid = Grid::open(&cache, ring, &ids, pack::signature(&tmp)).expect("cache");
    let reused = grid.reused;
    let shared = Shared::new(tmp.clone(), grid);
    let t = std::time::Instant::now();
    shared.load();
    let _ = writeln!(r, "warm load (cache reused: {reused}): {} ms", t.elapsed().as_millis());
    let now = store::now_ms();
    for (name, secs) in [("15m", 900i64), ("24h", 86400), ("7d", 604800), ("30d", 2592000)] {
        let t = std::time::Instant::now();
        let v = view::build(&shared, now - secs * 1000, now, true, now);
        let ms = t.elapsed().as_millis();
        let counts: Vec<String> = config::hosts().iter().enumerate().map(|(h, x)| format!("{}={}", x.id, v.stats[h].sent)).collect();
        let _ = writeln!(r, "{name}: {ms} ms, buckets {} x {} s | {} | dns {} | net bytes {:.0} MB | events {}", v.n, v.bucket_ms / 1000, counts.join(" "), v.dns.lookups, (v.net.bytes_rx + v.net.bytes_tx) / 1e6, v.events.len());
    }
    let _ = std::fs::write(out, r);
    drop(shared);
    let _ = std::fs::remove_dir_all(&tmp);
    let _ = std::fs::remove_file(&cache);
}

#[cfg(target_os = "windows")]
fn hwnd_of(h: &impl raw_window_handle::HasWindowHandle) -> isize {
    match h.window_handle().map(|w| w.as_raw()) {
        Ok(raw_window_handle::RawWindowHandle::Win32(w)) => w.hwnd.get(),
        _ => 0,
    }
}
