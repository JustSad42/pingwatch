//! The history file, `data\history.csv`, in exactly the format server.js reads and writes:
//!
//!     <ms>,<host id>,<rtt ms or empty when lost>
//!     <ms>,net,<rx bytes/s>,<tx bytes/s>,<rx bytes>,<tx bytes>,<errors>
//!     <ms>,wifi,<signal %>
//!     <ms>,dns,<lookup ms or empty when failed>
//!     <ms>,exit,<1 when a Tailscale exit node came into use, 0 when it stopped>
//!
//! Numbers are written the way JavaScript prints them (38, 4.7, 0.5).

use std::io::{self, BufRead, Write};

/// The id of exit node lines. Older versions read them as an unknown host and skip them.
pub const EXIT_ID: &str = "exit";

#[derive(Debug, Clone, PartialEq)]
pub enum Line<'a> {
    Host { t: i64, id: &'a str, rtt: Option<f64> },
    Net { t: i64, rx: f64, tx: f64, rb: f64, tb: f64, e: f64 },
    Wifi { t: i64, sig: f64 },
    Dns { t: i64, ms: Option<f64> },
}

/// JavaScript's `Number(s)`: blank is 0, junk is NaN.
fn js_number(s: Option<&str>) -> f64 {
    match s {
        None => f64::NAN,
        Some(s) => {
            let s = s.trim();
            if s.is_empty() {
                0.0
            } else {
                s.parse::<f64>().unwrap_or(f64::NAN)
            }
        }
    }
}

/// server.js `num()`: blank or missing is "no value"; junk becomes NaN, which it later reads as no value.
fn js_optional(s: Option<&str>) -> Option<f64> {
    match s.map(str::trim) {
        None | Some("") => None,
        Some(v) => v.parse::<f64>().ok().filter(|x| x.is_finite()),
    }
}

/// Parse one line. Returns None for lines server.js would skip (no time, or time 0).
pub fn parse_line(line: &str) -> Option<Line<'_>> {
    let line = line.trim_end_matches(['\r', '\n']);
    let mut f = line.split(',');
    let t = js_number(f.next());
    if !t.is_finite() || t == 0.0 {
        return None;
    }
    let t = t as i64;
    let id = f.next()?.trim();
    Some(match id {
        "net" => {
            let rx = js_number(f.next());
            let tx = js_number(f.next());
            let or0 = |v: f64| if v.is_finite() { v } else { 0.0 };
            let rb = or0(js_number(f.next()));
            let tb = or0(js_number(f.next()));
            let e = or0(js_number(f.next()));
            Line::Net { t, rx, tx, rb, tb, e }
        }
        "wifi" => Line::Wifi { t, sig: js_number(f.next()) },
        "dns" => Line::Dns { t, ms: js_optional(f.next()) },
        _ => Line::Host { t, id, rtt: js_optional(f.next()) },
    })
}

/// A number printed like JavaScript does for the values PingWatch stores.
pub fn js_fmt(v: f64) -> String {
    if !v.is_finite() {
        return "NaN".into();
    }
    if v == 0.0 {
        return "0".into();
    }
    // Rust's shortest round-trip form matches JavaScript for these magnitudes ("38", "4.7", "0.5").
    format!("{v}")
}

pub fn host_line(t: i64, id: &str, rtt: Option<f64>) -> String {
    match rtt {
        Some(r) => format!("{t},{id},{}", js_fmt(r)),
        None => format!("{t},{id},"),
    }
}

/// JavaScript's Math.round (halves round up).
pub fn js_round(v: f64) -> f64 {
    (v + 0.5).floor()
}

pub fn net_line(t: i64, rx: f64, tx: f64, rb: f64, tb: f64, e: f64) -> String {
    format!("{t},net,{},{},{},{},{}", js_fmt(js_round(rx)), js_fmt(js_round(tx)), js_fmt(rb), js_fmt(tb), js_fmt(e))
}

pub fn wifi_line(t: i64, sig: f64) -> String {
    format!("{t},wifi,{}", js_fmt(sig))
}

pub fn dns_line(t: i64, ms: Option<f64>) -> String {
    match ms {
        Some(m) => format!("{t},dns,{}", js_fmt(m)),
        None => format!("{t},dns,"),
    }
}

/// Round to one decimal, like server.js does for DNS and hop times.
pub fn round1(v: f64) -> f64 {
    js_round(v * 10.0) / 10.0
}

#[derive(Debug, Default, PartialEq)]
pub struct FilterResult {
    pub kept: u64,
    pub dropped: u64,
    /// Oldest timestamp still in the file (i64::MAX if empty).
    pub oldest: i64,
}

/// Copy history lines, dropping the ones older than `cutoff` and the ones with no valid time.
/// Lines are copied byte for byte, in the same order.
pub fn filter_history(src: impl BufRead, mut dst: impl Write, cutoff: i64) -> io::Result<FilterResult> {
    let mut r = FilterResult { oldest: i64::MAX, ..Default::default() };
    let mut src = src;
    let mut buf = Vec::with_capacity(128);
    loop {
        buf.clear();
        if src.read_until(b'\n', &mut buf)? == 0 {
            break;
        }
        let t = std::str::from_utf8(&buf).ok().and_then(parse_line).map(|l| line_time(&l));
        match t {
            Some(t) if t >= cutoff => {
                dst.write_all(&buf)?;
                if !buf.ends_with(b"\n") {
                    dst.write_all(b"\n")?;
                }
                r.kept += 1;
                r.oldest = r.oldest.min(t);
            }
            _ => r.dropped += 1,
        }
    }
    dst.flush()?;
    Ok(r)
}

pub fn line_time(l: &Line) -> i64 {
    match l {
        Line::Host { t, .. } | Line::Net { t, .. } | Line::Wifi { t, .. } | Line::Dns { t, .. } => *t,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_lines_written_by_server_js() {
        assert_eq!(parse_line("1794087349375,google,39"), Some(Line::Host { t: 1794087349375, id: "google", rtt: Some(39.0) }));
        assert_eq!(parse_line("1794419292344,hop6,5.3\r\n"), Some(Line::Host { t: 1794419292344, id: "hop6", rtt: Some(5.3) }));
        assert_eq!(parse_line("1794419293127,router,0.5"), Some(Line::Host { t: 1794419293127, id: "router", rtt: Some(0.5) }));
        assert_eq!(parse_line("1794419293129,cf3,"), Some(Line::Host { t: 1794419293129, id: "cf3", rtt: None }));
        assert_eq!(
            parse_line("1794419292392,net,6947301,133653,7190457,138331,0"),
            Some(Line::Net { t: 1794419292392, rx: 6947301.0, tx: 133653.0, rb: 7190457.0, tb: 138331.0, e: 0.0 })
        );
        assert_eq!(parse_line("1794419292000,wifi,87"), Some(Line::Wifi { t: 1794419292000, sig: 87.0 }));
        assert_eq!(parse_line("1794419292000,dns,12.4"), Some(Line::Dns { t: 1794419292000, ms: Some(12.4) }));
        assert_eq!(parse_line("1794419292000,dns,"), Some(Line::Dns { t: 1794419292000, ms: None }));
    }

    #[test]
    fn skips_lines_server_js_skips() {
        assert_eq!(parse_line(""), None);
        assert_eq!(parse_line("\n"), None);
        assert_eq!(parse_line("0,google,5"), None);
        assert_eq!(parse_line("abc,google,5"), None);
        assert_eq!(parse_line("1794419292000"), None);
    }

    #[test]
    fn junk_values_read_as_missing() {
        // server.js stores junk as NaN and reads NaN back as "no value" (a lost ping)
        assert_eq!(parse_line("1794419292000,google,xx"), Some(Line::Host { t: 1794419292000, id: "google", rtt: None }));
        // old net lines without the byte/error columns read those as 0
        match parse_line("1794419292000,net,100,200").unwrap() {
            Line::Net { rx, tx, rb, tb, e, .. } => assert_eq!((rx, tx, rb, tb, e), (100.0, 200.0, 0.0, 0.0, 0.0)),
            _ => panic!(),
        }
        match parse_line("1794419292000,net,,").unwrap() {
            Line::Net { rx, tx, .. } => assert_eq!((rx, tx), (0.0, 0.0)),
            _ => panic!(),
        }
        match parse_line("1794419292000,net").unwrap() {
            Line::Net { rx, .. } => assert!(rx.is_nan()),
            _ => panic!(),
        }
    }

    #[test]
    fn numbers_print_like_javascript() {
        assert_eq!(js_fmt(38.0), "38");
        assert_eq!(js_fmt(4.7), "4.7");
        assert_eq!(js_fmt(0.5), "0.5");
        assert_eq!(js_fmt(133653.0), "133653");
        assert_eq!(js_fmt(-0.0), "0");
        assert_eq!(js_fmt(round1(12.345678)), "12.3");
        assert_eq!(js_fmt(round1(0.05)), "0.1");
        assert_eq!(js_round(2.5), 3.0);
        assert_eq!(js_round(6947300.6), 6947301.0);
    }

    #[test]
    fn writes_lines_server_js_can_read() {
        assert_eq!(host_line(1794087349375, "google", Some(39.0)), "1794087349375,google,39");
        assert_eq!(host_line(1794087349375, "hop7", Some(4.7)), "1794087349375,hop7,4.7");
        assert_eq!(host_line(1794087349375, "cf8", None), "1794087349375,cf8,");
        assert_eq!(net_line(1794419292392, 6947300.6, 133653.2, 7190457.0, 138331.0, 0.0), "1794419292392,net,6947301,133653,7190457,138331,0");
        assert_eq!(wifi_line(1794419292000, 87.0), "1794419292000,wifi,87");
        assert_eq!(dns_line(1794419292000, Some(12.4)), "1794419292000,dns,12.4");
        assert_eq!(dns_line(1794419292000, None), "1794419292000,dns,");
    }

    #[test]
    fn round_trip() {
        let lines = [
            host_line(1794087349375, "google", Some(39.0)),
            host_line(1794087349376, "hop3", Some(10.6)),
            host_line(1794087349377, "router", None),
            net_line(1794087349378, 1.0, 2.0, 3.0, 4.0, 5.0),
            wifi_line(1794087349379, 64.0),
            dns_line(1794087349380, Some(22.1)),
            dns_line(1794087349381, None),
        ];
        for l in &lines {
            let p = parse_line(l).unwrap();
            let back = match p {
                Line::Host { t, id, rtt } => host_line(t, id, rtt),
                Line::Net { t, rx, tx, rb, tb, e } => net_line(t, rx, tx, rb, tb, e),
                Line::Wifi { t, sig } => wifi_line(t, sig),
                Line::Dns { t, ms } => dns_line(t, ms),
            };
            assert_eq!(&back, l);
        }
    }

    #[test]
    fn filter_keeps_recent_lines_unchanged_and_in_order() {
        let src = "100,google,5\n2000,google,6\nbad line\n1500,net,1,2,3,4,0\r\n3000,dns,\n50,router,\n2500,cf3,4.7";
        let mut out = vec![];
        let r = filter_history(src.as_bytes(), &mut out, 1000).unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "2000,google,6\n1500,net,1,2,3,4,0\r\n3000,dns,\n2500,cf3,4.7\n");
        assert_eq!(r, FilterResult { kept: 4, dropped: 3, oldest: 1500 });
    }
}
