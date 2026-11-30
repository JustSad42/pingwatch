//! PingWatch - network monitor in one native process.
//!
//!     PingWatch                 open the window (or bring the running one to the front)
//!     PingWatch --background    start in the tray, no window
//!     PingWatch --data DIR      use another data folder (default: the "data" folder next to the exe)
//!     PingWatch --selftest OUT  load a copy of the data folder, pack it, time every range (writes OUT)

#![windows_subsystem = "windows"]

mod config;
mod history;
mod icon_draw;
mod ipc;
mod monitor;
mod pack;
mod route;
mod settings;
mod store;
mod tray;
mod ui;
mod updater;
mod view;
mod winutil;

use std::path::PathBuf;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use store::{Grid, Shared};
use tray::{MenuItem, Tray, TrayEvent};
use ui::app::{MENU_AUTOSTART, MENU_OPEN, MENU_QUIT};
use view::Level;

static DATA_DIR: OnceLock<PathBuf> = OnceLock::new();
static CUSTOM_DATA: OnceLock<bool> = OnceLock::new();
static SHARED: OnceLock<Arc<Shared>> = OnceLock::new();
static TRAY: OnceLock<Tray> = OnceLock::new();
/// Set once the window exists: tray events then go to it.
static UI_CTX: Mutex<Option<egui::Context>> = Mutex::new(None);
static INBOX: Mutex<Vec<TrayEvent>> = Mutex::new(Vec::new());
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

pub fn notify(title: &str, text: &str) {
    if let Some(t) = TRAY.get() {
        t.notify(title, text);
    }
}

/// Stop monitoring and exit (history is flushed first).
pub fn quit() -> ! {
    if let Some(s) = SHARED.get() {
        s.quitting.store(true, Relaxed);
        s.flush();
    }
    if let Some(t) = TRAY.get() {
        t.remove_icon();
    }
    std::process::exit(0);
}

fn menu() -> Vec<MenuItem> {
    vec![
        MenuItem { id: MENU_OPEN, label: "Open PingWatch".into(), checked: false, separator_before: false },
        MenuItem { id: MENU_AUTOSTART, label: "Start with Windows".into(), checked: winutil::autostart_enabled(), separator_before: true },
        MenuItem { id: MENU_QUIT, label: "Stop monitoring and quit".into(), checked: false, separator_before: true },
    ]
}

pub fn set_autostart(on: bool) -> Result<(), String> {
    let dir = DATA_DIR.get().cloned().unwrap_or_default();
    let legacy_backup = dir.parent().map(PathBuf::from).unwrap_or_else(|| dir.clone());
    let r = winutil::set_autostart(on, &dir, *CUSTOM_DATA.get().unwrap_or(&false), &legacy_backup);
    if let Some(t) = TRAY.get() {
        t.set_menu(menu());
    }
    r
}

fn fnv(s: &str) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.to_lowercase().as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")[..10].to_string()
}

fn user_name() -> String {
    let u: String = std::env::var("USERNAME").unwrap_or_default().chars().filter(|c| c.is_alphanumeric()).collect();
    if u.is_empty() {
        "user".into()
    } else {
        u
    }
}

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
    let bg = match key {
        1 => [0x0c, 0xa3, 0x0c],
        2 => [0xd9, 0x96, 0x00],
        3 => [0xec, 0x83, 0x5a],
        4 => [0xd0, 0x3b, 0x3b],
        _ => [0x2a, 0x78, 0xd6],
    };
    let size = (unsafe { GetSystemMetrics(SM_CXSMICON) }).clamp(16, 64) as u32;
    let icon = tray::make_icon(&icon_draw::draw_icon(size, bg), size);
    if let Ok(mut c) = CACHE.lock() {
        c.push((key, icon.0 as isize));
    }
    icon
}

/// Keep the tray icon's colour and tooltip current (every 5 s, window open or not).
fn status_loop(shared: Arc<Shared>, tray: Tray) {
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
        let icon = (last_level != Some(d.level)).then(|| icon_for(Some(d.level)));
        last_level = Some(d.level);
        tray.update(&tip, icon);
    }
}

fn main() {
    std::panic::set_hook(Box::new(|info| log_error(&format!("panic: {info}"))));
    let args: Vec<String> = std::env::args().skip(1).collect();
    let background = args.iter().any(|a| a == "--background");
    let custom = args.iter().position(|a| a == "--data").and_then(|i| args.get(i + 1)).map(PathBuf::from);
    let exe_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(PathBuf::from)).unwrap_or_default();
    let data_dir = custom.clone().map(|d| std::path::absolute(&d).unwrap_or(d)).unwrap_or_else(|| exe_dir.join("data"));
    let _ = DATA_DIR.set(data_dir.clone());
    let _ = CUSTOM_DATA.set(custom.is_some());
    if let Some(pid) = args.iter().position(|a| a == "--wait-pid").and_then(|i| args.get(i + 1)).and_then(|p| p.parse().ok()) {
        wait_for_pid(pid);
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
    let channel = format!("{}-{key}", user_name());
    let Some(listener) = ipc::claim(&channel, if background { "noop" } else { "show" }) else { return };

    let cache = PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default()).join("PingWatch").join(format!("history-{key}.cache"));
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
    std::thread::Builder::new().name("status".into()).stack_size(256 << 10).spawn(move || status_loop(s, tray)).ok();

    if background {
        // no window until it's asked for: stays light while it sits in the tray
        tray::run_message_loop();
        if QUIT_EARLY.load(Relaxed) {
            quit();
        }
    }

    let mut vp = egui::ViewportBuilder::default().with_title("PingWatch").with_inner_size([1280.0, 900.0]).with_min_inner_size([640.0, 480.0]).with_app_id("PingWatch");
    vp = vp.with_icon(egui::IconData { width: 64, height: 64, rgba: icon_draw::draw_icon(64, [0x2a, 0x78, 0xd6]) });
    let opts = eframe::NativeOptions { viewport: vp, persist_window: true, renderer: eframe::Renderer::Glow, ..Default::default() };
    let s = shared.clone();
    let result = eframe::run_native(
        "PingWatch",
        opts,
        Box::new(move |cc| {
            let hwnd = hwnd_of(cc);
            if let Ok(mut c) = UI_CTX.lock() {
                *c = Some(cc.egui_ctx.clone());
            }
            Ok(Box::new(ui::app::App::new(cc, s, hwnd)))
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

fn hwnd_of(h: &impl raw_window_handle::HasWindowHandle) -> isize {
    match h.window_handle().map(|w| w.as_raw()) {
        Ok(raw_window_handle::RawWindowHandle::Win32(w)) => w.hwnd.get(),
        _ => 0,
    }
}
