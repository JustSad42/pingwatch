//! Self-update from GitHub Releases: download PingWatch.exe + .sha256, verify, swap the exe in place and
//! restart. A missing or mismatched checksum never installs. The data folder is not touched.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use crate::store::Shared;

const REPO: &str = "JustSad42/pingwatch";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const CHECK_EVERY: Duration = Duration::from_secs(6 * 3600);

#[derive(Clone, PartialEq, Debug)]
pub enum State {
    Idle,
    Checking,
    UpToDate,
    Ready { version: String, path: PathBuf },
    Error(String),
}

pub static STATE: Mutex<State> = Mutex::new(State::Idle);

pub fn state() -> State {
    STATE.lock().map(|s| s.clone()).unwrap_or(State::Idle)
}

fn set(s: State) {
    if let Ok(mut x) = STATE.lock() {
        *x = s;
    }
    crate::repaint();
}

fn parse(v: &str) -> (u32, u32, u32) {
    let mut it = v.trim_start_matches('v').split('.').map(|x| x.parse::<u32>().unwrap_or(0));
    (it.next().unwrap_or(0), it.next().unwrap_or(0), it.next().unwrap_or(0))
}

fn newer(remote: &str, local: &str) -> bool {
    parse(remote) > parse(local)
}

#[derive(serde::Deserialize)]
struct Release {
    tag_name: String,
    assets: Vec<Asset>,
}

#[derive(serde::Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
}

fn get(url: &str, limit: u64) -> Result<Vec<u8>, String> {
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(120))).build().into();
    let mut r = agent.get(url).header("User-Agent", "PingWatch-updater").call().map_err(|e| match e {
        ureq::Error::StatusCode(404) => "No releases published yet.".to_string(),
        e => format!("Couldn't reach GitHub: {e}"),
    })?;
    r.body_mut().with_config().limit(limit).read_to_vec().map_err(|e| format!("Download failed: {e}"))
}

/// The download must be the file the checksum file names.
fn verify(bytes: &[u8], sum_file: &str) -> Result<(), String> {
    let want = sum_file.split_whitespace().next().unwrap_or("").to_lowercase();
    let got: String = Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect();
    if got != want {
        return Err("The download didn't match the release checksum, so it was discarded.".into());
    }
    Ok(())
}

fn fetch(data_dir: &Path) -> Result<State, String> {
    let json = get(&format!("https://api.github.com/repos/{REPO}/releases/latest"), 1 << 20)?;
    let rel: Release = serde_json::from_slice(&json).map_err(|e| e.to_string())?;
    if !newer(&rel.tag_name, VERSION) {
        return Ok(State::UpToDate);
    }
    let url = |name: &str| rel.assets.iter().find(|a| a.name.eq_ignore_ascii_case(name)).map(|a| a.browser_download_url.clone()).ok_or(format!("The release has no {name}."));
    let sum = get(&url("PingWatch.exe.sha256")?, 4096)?;
    let bytes = get(&url("PingWatch.exe")?, 200 << 20)?;
    verify(&bytes, &String::from_utf8_lossy(&sum))?;
    let version = rel.tag_name.trim_start_matches('v').to_string();
    let dir = data_dir.join("update");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join(format!("PingWatch-{version}.exe"));
    std::fs::write(&path, &bytes).map_err(|e| format!("Couldn't save the update: {e}"))?;
    Ok(State::Ready { version, path })
}

/// Look for a newer release and download it. Does nothing while a check is already running.
pub fn check(data_dir: &Path) {
    {
        let Ok(mut s) = STATE.lock() else { return };
        if *s == State::Checking {
            return;
        }
        *s = State::Checking;
    }
    crate::repaint();
    set(fetch(data_dir).unwrap_or_else(State::Error));
}

/// Put `new` where `exe` is, keeping the old one beside it. Windows lets a running exe be renamed.
fn swap(new: &Path, exe: &Path) -> Result<(), String> {
    let old = exe.with_extension("old.exe");
    let _ = std::fs::remove_file(&old);
    std::fs::rename(exe, &old).map_err(|e| format!("Couldn't replace the app: {e}"))?;
    if let Err(e) = std::fs::copy(new, exe) {
        let _ = std::fs::remove_file(exe);
        let _ = std::fs::rename(&old, exe);
        return Err(format!("Couldn't install the update: {e}"));
    }
    let _ = std::fs::remove_file(new);
    Ok(())
}

/// Install a downloaded update and restart. Returns only if it couldn't.
pub fn install(shared: &Shared) {
    let State::Ready { path, .. } = state() else { return };
    // never restart while history is loading or being packed
    if !shared.ready.load(Relaxed) || shared.is_packing() {
        return;
    }
    let result = std::env::current_exe().map_err(|e| e.to_string()).and_then(|exe| swap(&path, &exe).map(|()| exe));
    match result {
        Ok(exe) => crate::restart_as(exe),
        Err(e) => {
            crate::log_error(&format!("update: {e}"));
            set(State::Error(e));
        }
    }
}

/// Remove the exe left over from the last update.
pub fn cleanup() {
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::fs::remove_file(exe.with_extension("old.exe"));
    }
}

/// Check a minute after start and then every 6 hours; install while the window is closed.
pub fn spawn_auto(shared: Arc<Shared>) {
    // a build run from cargo's folder is for development: leave it alone
    if std::env::current_exe().is_ok_and(|p| p.components().any(|c| c.as_os_str() == "target")) {
        return;
    }
    std::thread::Builder::new()
        .name("updater".into())
        .spawn(move || {
            std::thread::sleep(Duration::from_secs(60));
            let mut last: Option<Instant> = None;
            while !shared.quitting.load(Relaxed) {
                if !matches!(state(), State::Ready { .. }) && last.is_none_or(|t| t.elapsed() >= CHECK_EVERY) {
                    check(&shared.data_dir);
                    last = Some(Instant::now());
                }
                if !crate::WINDOW_VISIBLE.load(Relaxed) {
                    install(&shared);
                }
                std::thread::sleep(Duration::from_secs(30));
            }
        })
        .ok();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert!(newer("v2.2.0", "2.1.9"));
        assert!(newer("2.10.0", "2.9.0"));
        assert!(!newer("v2.1.0", "2.1.0"));
        assert!(!newer("2.0.9", "2.1.0"));
    }

    #[test]
    fn only_a_matching_checksum_passes() {
        let abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  PingWatch.exe";
        assert!(verify(b"abc", abc).is_ok());
        assert!(verify(b"abd", abc).is_err());
        assert!(verify(b"abc", "").is_err());
    }

    #[test]
    fn swapping_keeps_the_old_exe_and_survives_a_missing_download() {
        let dir = std::env::temp_dir().join(format!("pingwatch-swap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (exe, new) = (dir.join("PingWatch.exe"), dir.join("new.exe"));
        std::fs::write(&exe, "old").unwrap();
        assert!(swap(&new, &exe).is_err());
        assert_eq!(std::fs::read_to_string(&exe).unwrap(), "old");
        std::fs::write(&new, "new").unwrap();
        swap(&new, &exe).unwrap();
        assert_eq!(std::fs::read_to_string(&exe).unwrap(), "new");
        assert_eq!(std::fs::read_to_string(dir.join("PingWatch.old.exe")).unwrap(), "old");
        let _ = std::fs::remove_dir_all(dir);
    }
}
