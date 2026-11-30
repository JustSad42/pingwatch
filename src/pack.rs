//! Older history, packed one file per day: data\history\YYYY-MM-DD.csv.xz.
//!
//! The lines inside are exactly the history.csv lines (same format), xz-compressed (about a tenth of the
//! size); 7-Zip or `tar -xf` opens them. history.csv keeps today and yesterday.

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};

use chrono::{Local, NaiveDate, TimeZone};
use lzma_rust2::{XzOptions, XzReader, XzWriter};

use crate::history::{line_time, parse_line};

pub fn dir(data: &Path) -> PathBuf {
    data.join("history")
}

pub fn day_of(t: i64) -> NaiveDate {
    Local.timestamp_millis_opt(t).single().map(|d| d.date_naive()).unwrap_or_default()
}

/// Local midnight at the start of `d`, in ms.
pub fn day_start(d: NaiveDate) -> i64 {
    Local.from_local_datetime(&d.and_hms_opt(0, 0, 0).unwrap()).earliest().map(|x| x.timestamp_millis()).unwrap_or(0)
}

fn file_for(data: &Path, d: NaiveDate) -> PathBuf {
    dir(data).join(format!("{}.csv.xz", d.format("%Y-%m-%d")))
}

/// Packed days, oldest first.
pub fn days(data: &Path) -> Vec<(NaiveDate, PathBuf)> {
    let mut v: Vec<(NaiveDate, PathBuf)> = std::fs::read_dir(dir(data))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let d = NaiveDate::parse_from_str(name.strip_suffix(".csv.xz")?, "%Y-%m-%d").ok()?;
            Some((d, e.path()))
        })
        .collect();
    v.sort();
    v
}

/// A fingerprint of the packed files (names and sizes): if it matches, the cache already holds them.
pub fn signature(data: &Path) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for (_, p) in days(data) {
        let size = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
        for b in p.file_name().unwrap_or_default().to_string_lossy().bytes().chain(size.to_le_bytes()) {
            h ^= b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
    }
    h
}

/// Where packed history ends (start of the day after the newest packed day), or 0 if none.
pub fn packed_through(data: &Path) -> i64 {
    days(data).last().map(|(d, _)| day_start(d.succ_opt().unwrap_or(*d))).unwrap_or(0)
}

/// Call `f` with every line of a packed day. A damaged end of file stops reading but keeps what came before.
pub fn read_day(path: &Path, mut f: impl FnMut(&str)) {
    let Ok(file) = File::open(path) else { return };
    // a day packed in two goes holds two xz streams, read one after the other
    let mut r = BufReader::with_capacity(1 << 16, XzReader::new(BufReader::new(file), true));
    let mut buf = Vec::with_capacity(128);
    loop {
        buf.clear();
        match r.read_until(b'\n', &mut buf) {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                if let Ok(s) = std::str::from_utf8(&buf) {
                    f(s);
                }
            }
        }
    }
}

#[derive(Debug, Default, PartialEq)]
pub struct PackResult {
    pub packed: u64,
    pub kept: u64,
    pub dropped: u64,
    /// Oldest time left in history.csv (i64::MAX if none).
    pub oldest_kept: i64,
}

/// Split history.csv: lines before `boundary` go into their day's .xz file (appended), lines before `cutoff`
/// are dropped, the rest are written to `rest` (the new history.csv). Lines keep their order.
pub fn split(src: impl BufRead, rest: impl Write, data: &Path, boundary: i64, cutoff: i64) -> io::Result<PackResult> {
    std::fs::create_dir_all(dir(data))?;
    let mut src = src;
    let mut rest = BufWriter::new(rest);
    // plain per-day parts first, compressed one day at a time afterwards (one encoder in memory at once)
    let mut out: BTreeMap<NaiveDate, BufWriter<File>> = BTreeMap::new();
    let mut r = PackResult { oldest_kept: i64::MAX, ..Default::default() };
    let mut buf = Vec::with_capacity(128);
    loop {
        buf.clear();
        if src.read_until(b'\n', &mut buf)? == 0 {
            break;
        }
        let Some(t) = std::str::from_utf8(&buf).ok().and_then(parse_line).map(|l| line_time(&l)) else {
            r.dropped += 1;
            continue;
        };
        let line = if buf.ends_with(b"\n") { &buf[..] } else { &[&buf[..], b"\n"].concat()[..] };
        let line = line.to_vec();
        if t < cutoff {
            r.dropped += 1;
        } else if t < boundary {
            let d = day_of(t);
            if !out.contains_key(&d) {
                out.insert(d, BufWriter::with_capacity(1 << 16, File::create(part_for(data, d))?));
            }
            out.get_mut(&d).unwrap().write_all(&line)?;
            r.packed += 1;
        } else {
            rest.write_all(&line)?;
            r.kept += 1;
            r.oldest_kept = r.oldest_kept.min(t);
        }
    }
    for (d, w) in out {
        w.into_inner().map_err(|e| e.into_error())?.sync_all()?;
        compress_part(data, d)?;
    }
    rest.flush()?;
    Ok(r)
}

fn part_for(data: &Path, d: NaiveDate) -> PathBuf {
    dir(data).join(format!("{}.part", d.format("%Y-%m-%d")))
}

/// Append a day's plain part to its .xz file (as a new xz stream), then delete the part.
fn compress_part(data: &Path, d: NaiveDate) -> io::Result<()> {
    let part = part_for(data, d);
    let mut src = BufReader::with_capacity(1 << 16, File::open(&part)?);
    let dst = OpenOptions::new().create(true).append(true).open(file_for(data, d))?;
    let mut xz = XzWriter::new(BufWriter::with_capacity(1 << 16, dst), XzOptions::with_preset(6))?;
    io::copy(&mut src, &mut xz)?;
    xz.finish()?.flush()?;
    drop(src);
    std::fs::remove_file(part)
}

/// Delete packed days that are entirely older than `cutoff`.
pub fn prune(data: &Path, cutoff: i64) {
    for (d, p) in days(data) {
        if day_start(d.succ_opt().unwrap_or(d)) <= cutoff {
            let _ = std::fs::remove_file(p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packs_old_days_and_reads_them_back() {
        let data = std::env::temp_dir().join(format!("pingwatch-pack-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        let d1 = NaiveDate::from_ymd_opt(2026, 11, 8).unwrap();
        let d2 = d1.succ_opt().unwrap();
        let d3 = d2.succ_opt().unwrap();
        let (t1, t2, t3) = (day_start(d1) + 1000, day_start(d2) + 2000, day_start(d3) + 3000);
        let src = format!("{t2},google,39\n{t1},google,38\n{t3},google,40\n{t2},net,1,2,3,4,0\r\nbad\n{t3},dns,");
        let mut rest = vec![];
        let r = split(src.as_bytes(), &mut rest, &data, day_start(d3), 0).unwrap();
        assert_eq!(r, PackResult { packed: 3, kept: 2, dropped: 1, oldest_kept: t3 });
        assert_eq!(String::from_utf8(rest).unwrap(), format!("{t3},google,40\n{t3},dns,\n"));
        let names: Vec<NaiveDate> = days(&data).into_iter().map(|x| x.0).collect();
        assert_eq!(names, vec![d1, d2]);
        let mut lines = vec![];
        read_day(&file_for(&data, d2), |l| lines.push(l.to_string()));
        assert_eq!(lines, vec![format!("{t2},google,39\n"), format!("{t2},net,1,2,3,4,0\r\n")]);

        // packing more of the same day appends; reading returns both parts in order
        let more = format!("{},google,41\n", t2 + 5000);
        split(more.as_bytes(), &mut vec![], &data, day_start(d3), 0).unwrap();
        let mut lines = vec![];
        read_day(&file_for(&data, d2), |l| lines.push(l.to_string()));
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[2], format!("{},google,41\n", t2 + 5000));
        assert_eq!(packed_through(&data), day_start(d3));
        let sig = signature(&data);
        prune(&data, day_start(d2));
        assert_eq!(days(&data).len(), 1);
        assert_ne!(signature(&data), sig);
        let _ = std::fs::remove_dir_all(&data);
    }
}
