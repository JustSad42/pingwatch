//! What the user can change (data\settings.json) and the discovered ISP route (data\route.json).

use std::path::Path;

use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct Settings {
    /// Days of history to keep.
    pub keep_days: i64,
    /// The router's address (the local baseline).
    pub router: String,
    /// Extra hosts to ping, shown like Google and Cloudflare.
    pub extra: Vec<ExtraHost>,
    /// Install new releases from GitHub by itself (while the window is closed).
    pub auto_update: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct ExtraHost {
    /// Name used in history.csv. Kept when the label changes.
    pub id: String,
    pub label: String,
    /// IPv4 address or host name.
    pub address: String,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { keep_days: 90, router: "192.168.100.1".into(), extra: vec![], auto_update: true }
    }
}

fn default_for_machine() -> Settings {
    let settings = Settings::default();
    #[cfg(target_os = "macos")]
    let settings = Settings {
        router: crate::winutil::default_gateway().map_or(settings.router, |ip| ip.to_string()),
        ..settings
    };
    settings
}

pub const KEEP_CHOICES: [i64; 6] = [7, 30, 60, 90, 180, 365];
pub const MAX_EXTRA: usize = 8;

impl Settings {
    pub fn load(data_dir: &Path) -> Settings {
        let mut s: Settings = std::fs::read_to_string(data_dir.join("settings.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_else(default_for_machine);
        s.keep_days = s.keep_days.clamp(1, 3650);
        s.extra.truncate(MAX_EXTRA);
        s
    }

    pub fn save(&self, data_dir: &Path) -> std::io::Result<()> {
        let tmp = data_dir.join("settings.json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(self).unwrap_or_default())?;
        std::fs::rename(&tmp, data_dir.join("settings.json"))
    }
}

/// An id for a new extra host: "x-" + the label in lower case letters and digits, made unique.
pub fn new_id(label: &str, taken: &[String]) -> String {
    let slug: String = label.to_lowercase().chars().filter(|c| c.is_ascii_alphanumeric()).take(20).collect();
    let base = format!("x-{}", if slug.is_empty() { "host".to_string() } else { slug });
    let mut id = base.clone();
    let mut n = 2;
    while taken.iter().any(|t| t == &id) {
        id = format!("{base}{n}");
        n += 1;
    }
    id
}

// ---------------------------------------------------------------- route

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct RouteHop {
    /// Position on the route (TTL that expires there).
    pub ttl: u8,
    /// "both", "google" or "cloudflare".
    pub path: String,
    pub addr: String,
    /// Answers normal pings (otherwise probed with an expiring ping).
    pub direct: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct RouteLog {
    pub t: i64,
    pub text: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct Route {
    /// When the route was last checked (ms), 0 = never.
    pub checked_at: i64,
    pub hops: Vec<RouteHop>,
    /// Route changes, newest last.
    pub log: Vec<RouteLog>,
}

#[cfg(test)]
fn hop(ttl: u8, path: &str, addr: &str, direct: bool) -> RouteHop {
    RouteHop { ttl, path: path.into(), addr: addr.into(), direct }
}

impl Route {
    /// A made-up route for tests.
    #[cfg(test)]
    pub fn example() -> Route {
        Route {
            checked_at: 0,
            hops: vec![
                hop(2, "both", "100.64.0.1", true),
                hop(3, "google", "10.0.3.1", false),
                hop(3, "cloudflare", "10.0.3.2", false),
                hop(4, "both", "10.0.4.1", false),
                hop(5, "both", "10.0.5.1", false),
                hop(6, "both", "10.0.6.1", false),
                hop(7, "both", "10.0.7.1", false),
                hop(8, "google", "203.0.113.8", true),
                hop(8, "cloudflare", "198.51.100.8", true),
            ],
            log: vec![],
        }
    }

    pub fn load(data_dir: &Path) -> Route {
        std::fs::read_to_string(data_dir.join("route.json")).ok().and_then(|t| serde_json::from_str::<Route>(&t).ok()).unwrap_or_default()
    }

    pub fn save(&self, data_dir: &Path) -> std::io::Result<()> {
        let tmp = data_dir.join("route.json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(self).unwrap_or_default())?;
        std::fs::rename(&tmp, data_dir.join("route.json"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_unique_and_csv_safe() {
        let taken = vec!["x-gameserver".to_string()];
        assert_eq!(new_id("Game server", &taken), "x-gameserver2");
        assert_eq!(new_id("NAS, upstairs", &[]), "x-nasupstairs");
        assert_eq!(new_id("!!!", &[]), "x-host");
    }

    #[test]
    fn settings_survive_missing_fields() {
        let s: Settings = serde_json::from_str(r#"{"extra":[{"label":"NAS","address":"192.168.100.20","id":"x-nas"}]}"#).unwrap();
        assert_eq!(s.keep_days, 90);
        assert!(s.auto_update, "settings saved by older versions keep updating");
        assert_eq!(s.router, "192.168.100.1");
        assert_eq!(s.extra[0].id, "x-nas");
    }
}
