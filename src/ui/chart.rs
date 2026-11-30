//! The charts, drawn the same way as the old page's canvas code: lines with min-max bands, spike
//! markers, direct labels at the line ends, a shared crosshair, and drag-to-zoom.

use chrono::{Local, TimeZone, Timelike};
use egui::{Align2, Color32, CursorIcon, Mesh, Painter, Pos2, Rect, Sense, Shape, Stroke, Ui, Vec2};

use super::{bfid, fid, Pal};
use crate::view::View;

pub const PAD_L: f32 = 46.0;
/// Room right of the plot for the labels at the line ends; on narrow charts only the values fit.
pub fn pad_r(width: f32) -> f32 {
    if width < 560.0 {
        96.0
    } else {
        142.0
    }
}

pub struct XScale {
    pub t0: f64,
    pub t1: f64,
    pub left: f32,
    pub pw: f32,
    pub right: f32,
}

impl XScale {
    pub fn new(v: &View, rect: Rect) -> XScale {
        let pw = (rect.width() - PAD_L - pad_r(rect.width())).max(10.0);
        XScale { t0: v.from as f64, t1: v.to as f64, left: rect.left() + PAD_L, pw, right: rect.left() + PAD_L + pw }
    }
    pub fn x(&self, t: f64) -> f32 {
        self.left + ((t - self.t0) / (self.t1 - self.t0)) as f32 * self.pw
    }
    pub fn t(&self, x: f32) -> f64 {
        self.t0 + ((x - self.left) / self.pw) as f64 * (self.t1 - self.t0)
    }
}

pub fn bucket_x(v: &View, xs: &XScale, i: usize) -> f32 {
    xs.x((v.start + i as i64 * v.bucket_ms) as f64 + v.bucket_ms as f64 / 2.0)
}

pub fn hover_idx(v: &View, hover_t: Option<f64>) -> Option<usize> {
    let t = hover_t?;
    if t < v.from as f64 || t > v.to as f64 {
        return None;
    }
    Some((((t - v.start as f64) / v.bucket_ms as f64).floor().max(0.0) as usize).min(v.n - 1))
}

/// Pointer state shared by every chart (one crosshair across all of them).
#[derive(Default)]
pub struct Interact {
    pub hover_t: Option<f64>,
    pub hover_chart: Option<&'static str>,
    pub pointer: Option<Pos2>,
    pub drag: Option<(f64, f32)>,
    /// Set when a drag selected a time window to zoom into.
    pub zoom: Option<(f64, f64)>,
    pub hovered_any: bool,
}

/// Reserve the chart's space and track the pointer over it.
pub fn area(ui: &mut Ui, id: &'static str, height: f32, v: &View, it: &mut Interact) -> (Rect, Painter, XScale) {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), height), Sense::click_and_drag());
    let xs = XScale::new(v, rect);
    if let Some(pos) = resp.hover_pos() {
        it.hover_t = Some(xs.t(pos.x));
        it.hover_chart = Some(id);
        it.pointer = Some(pos);
        it.hovered_any = true;
    }
    if resp.drag_started() {
        if let Some(p) = resp.interact_pointer_pos() {
            it.drag = Some((xs.t(p.x), p.x));
        }
    }
    if resp.dragged() {
        if let Some(p) = resp.interact_pointer_pos() {
            it.hover_t = Some(xs.t(p.x));
            it.hover_chart = Some(id);
            it.pointer = Some(p);
            it.hovered_any = true;
        }
    }
    if resp.drag_stopped() {
        if let (Some((t0, x0)), Some(p)) = (it.drag.take(), resp.interact_pointer_pos()) {
            if (p.x - x0).abs() > 8.0 {
                let t1 = xs.t(p.x);
                it.zoom = Some((t0.min(t1).max(v.from as f64), t0.max(t1).min(v.to as f64)));
            }
        }
    }
    resp.on_hover_cursor(CursorIcon::Crosshair);
    (rect, ui.painter_at(rect), xs)
}

pub fn nice_max(v: f64) -> f64 {
    if v <= 0.0 {
        return 1.0;
    }
    let p = 10f64.powf(v.log10().floor());
    for m in [1.0, 2.0, 2.5, 5.0, 10.0] {
        if m * p >= v - 1e-9 {
            return m * p;
        }
    }
    10.0 * p
}

/// Like JavaScript's `+v.toPrecision(3) + ''`.
fn fmt_axis(v: f64) -> String {
    let p: f64 = format!("{:.2e}", v).parse().unwrap_or(v);
    format!("{}", p + 0.0)
}

pub fn fmt_time(t: i64, secs: bool) -> String {
    let d = Local.timestamp_millis_opt(t).single().unwrap_or_default();
    if secs {
        d.format("%H:%M:%S").to_string()
    } else {
        d.format("%H:%M").to_string()
    }
}

pub fn fmt_day(t: i64) -> String {
    Local.timestamp_millis_opt(t).single().map(|d| d.format("%b %-d").to_string()).unwrap_or_default()
}

pub fn time_ticks(painter: &Painter, p: &Pal, xs: &XScale, top: f32, bottom: f32) {
    let span = xs.t1 - xs.t0;
    let target = 3f64.max((xs.pw / 100.0).floor() as f64);
    let step = [5, 10, 15, 30, 60, 120, 300, 600, 900, 1800, 3600, 7200, 10800, 21600, 43200, 86400, 172800]
        .iter()
        .map(|s| *s as f64 * 1000.0)
        .find(|s| span / s <= target)
        .unwrap_or(172_800_000.0);
    let off = -(Local::now().offset().local_minus_utc() as f64) * 1000.0;
    let mut t = ((xs.t0 - off) / step).ceil() * step + off;
    while t <= xs.t1 {
        let x = xs.x(t);
        if x >= xs.left + 10.0 && x <= xs.right - 10.0 {
            let xr = x.round() + 0.5;
            painter.line_segment([Pos2::new(xr, top), Pos2::new(xr, bottom)], Stroke::new(1.0, p.grid));
            let d = Local.timestamp_millis_opt(t as i64).single();
            let midnight = d.is_some_and(|d| d.hour() == 0 && d.minute() == 0) && step >= 3_600_000.0;
            let label = if midnight { fmt_day(t as i64) } else { fmt_time(t as i64, step < 60000.0) };
            painter.text(Pos2::new(x, bottom + 6.0), Align2::CENTER_TOP, label, fid(11.0), p.muted);
        }
        t += step;
    }
}

/// Selection while dragging, and the dashed crosshair. Returns the hovered bucket and its x.
pub fn overlay(painter: &Painter, p: &Pal, v: &View, xs: &XScale, it: &Interact, top: f32, bottom: f32) -> Option<(usize, f32)> {
    if let (Some((t0, _)), Some(ht)) = (it.drag, it.hover_t) {
        let a = xs.x(t0.min(ht).max(xs.t0));
        let b = xs.x(t0.max(ht).min(xs.t1));
        painter.rect_filled(Rect::from_min_max(Pos2::new(a, top), Pos2::new(b, bottom)), 0.0, p.select);
    }
    let hi = hover_idx(v, it.hover_t)?;
    let x = bucket_x(v, xs, hi).round() + 0.5;
    painter.extend(Shape::dashed_line(&[Pos2::new(x, top), Pos2::new(x, bottom)], Stroke::new(1.0, p.muted), 3.0, 3.0));
    Some((hi, x))
}

pub fn fail_mark(painter: &Painter, p: &Pal, x: f32, y: f32) {
    let s = Stroke::new(2.0, p.critical);
    painter.line_segment([Pos2::new(x - 4.0, y - 4.0), Pos2::new(x + 4.0, y + 4.0)], s);
    painter.line_segment([Pos2::new(x + 4.0, y - 4.0), Pos2::new(x - 4.0, y + 4.0)], s);
}

#[derive(Clone, Copy)]
pub enum Val {
    /// No data at all here (keep the line going).
    Skip,
    /// A gap (break the line).
    Gap,
    V(f64),
}

impl Val {
    fn num(self) -> Option<f64> {
        match self {
            Val::V(x) => Some(x),
            _ => None,
        }
    }
}

pub struct LineDef<'a> {
    pub label: String,
    pub color: Color32,
    pub val: Box<dyn Fn(usize) -> Val + 'a>,
    pub band: Option<Box<dyn Fn(usize) -> Option<(f64, f64)> + 'a>>,
    pub spike: Option<Box<dyn Fn(usize) -> f64 + 'a>>,
}

pub struct Cfg<'a> {
    pub height: f32,
    pub fmt: fn(f64) -> String,
    pub unit: &'a str,
    pub clip: bool,
    pub y_max_fixed: Option<f64>,
    pub min_y_max: f64,
    /// Red ✕ marks along the bottom (failed DNS lookups, adapter errors).
    pub fail_marks: Option<&'a dyn Fn(usize) -> bool>,
}

pub fn line_chart(ui: &mut Ui, id: &'static str, v: &View, it: &mut Interact, defs: &[LineDef], cfg: Cfg) {
    let p = super::pal(ui);
    let (rect, painter, xs) = area(ui, id, cfg.height, v, it);
    let top = rect.top() + 12.0;
    let bottom = rect.bottom() - 26.0;
    let n = v.n;
    let mut vals = vec![];
    let mut tops = vec![];
    for d in defs {
        for i in 0..n {
            let Some(x) = (d.val)(i).num() else { continue };
            vals.push(x);
            tops.push(d.band.as_ref().and_then(|b| b(i)).map_or(x, |b| b.1));
        }
    }
    let y_max = if let Some(f) = cfg.y_max_fixed {
        f
    } else {
        let all_max = tops.iter().cloned().fold(0f64, f64::max);
        let mut y = nice_max((all_max * 1.08).max(cfg.min_y_max));
        if cfg.clip && !vals.is_empty() {
            vals.sort_by(|a, b| a.total_cmp(b));
            let cap = nice_max((vals[(vals.len() as f64 * 0.95).floor() as usize] * 3.0).max(cfg.min_y_max));
            if all_max > cap * 1.25 {
                y = cap;
            }
        }
        y
    };
    let y = |val: f64| bottom - (val.min(y_max) / y_max) as f32 * (bottom - top);

    let y_step = nice_max(y_max / 5.0);
    let mut k = 0;
    while k as f64 * y_step <= y_max + 1e-9 {
        let val = k as f64 * y_step;
        let yy = y(val).round() + 0.5;
        painter.line_segment([Pos2::new(xs.left, yy), Pos2::new(xs.right, yy)], Stroke::new(1.0, p.grid));
        painter.text(Pos2::new(xs.left - 8.0, yy), Align2::RIGHT_CENTER, fmt_axis(val), fid(11.0), p.muted);
        k += 1;
    }
    time_ticks(&painter, &p, &xs, top, bottom);

    struct Label {
        color: Color32,
        label: String,
        v: f64,
        y: f32,
        x: f32,
    }
    let mut labels: Vec<Label> = vec![];
    for d in defs {
        if let Some(band) = &d.band {
            let fill = d.color.gamma_multiply(0.16);
            let mut seg: Vec<(f32, f32, f32)> = vec![];
            let flush = |seg: &mut Vec<(f32, f32, f32)>| {
                if seg.len() > 1 {
                    let mut m = Mesh::default();
                    for &(x, hi, lo) in seg.iter() {
                        m.colored_vertex(Pos2::new(x, hi), fill);
                        m.colored_vertex(Pos2::new(x, lo), fill);
                    }
                    for k in 0..seg.len() as u32 - 1 {
                        let a = k * 2;
                        m.add_triangle(a, a + 1, a + 2);
                        m.add_triangle(a + 1, a + 3, a + 2);
                    }
                    painter.add(Shape::mesh(m));
                }
                seg.clear();
            };
            for i in 0..n {
                match ((d.val)(i), band(i)) {
                    (Val::Skip, _) => continue,
                    (Val::V(_), Some((lo, hi))) => seg.push((bucket_x(v, &xs, i), y(hi), y(lo))),
                    _ => flush(&mut seg),
                }
            }
            flush(&mut seg);
        }
        let stroke = Stroke::new(2.0, d.color);
        let mut line: Vec<Pos2> = vec![];
        let mut last = None;
        for i in 0..n {
            match (d.val)(i) {
                Val::Skip => continue,
                Val::Gap => {
                    if line.len() > 1 {
                        painter.add(Shape::line(std::mem::take(&mut line), stroke));
                    }
                    line.clear();
                }
                Val::V(val) => {
                    line.push(Pos2::new(bucket_x(v, &xs, i), y(val)));
                    last = Some((i, val));
                }
            }
        }
        if line.len() > 1 {
            painter.add(Shape::line(line, stroke));
        }
        if let Some((i, val)) = last {
            labels.push(Label { color: d.color, label: d.label.clone(), v: val, y: y(val), x: bucket_x(v, &xs, i) });
        }
    }

    // spike markers on top of all lines
    let mut clipped = vec![];
    for d in defs {
        let Some(spike) = &d.spike else { continue };
        for i in 0..n {
            let peak = spike(i);
            if peak <= 0.0 {
                continue;
            }
            let px = bucket_x(v, &xs, i);
            let py = (top + 7.0).max(y(peak) - 2.0);
            painter.add(Shape::convex_polygon(
                vec![Pos2::new(px, py - 7.0), Pos2::new(px + 5.5, py + 3.0), Pos2::new(px - 5.5, py + 3.0)],
                p.warning,
                Stroke::new(1.0, p.s1),
            ));
            if peak > y_max {
                clipped.push((px, py, peak));
            }
        }
    }
    // values of spikes cut off at the top; highest first, skipping overlaps
    clipped.sort_by(|a, b| b.2.total_cmp(&a.2));
    let mut placed: Vec<(f32, f32)> = vec![];
    for (px, py, peak) in clipped {
        let txt = (cfg.fmt)(peak);
        let g = painter.layout_no_wrap(txt, bfid(10.0), p.text2);
        let half = g.size().x / 2.0 + 3.0;
        if placed.iter().any(|(x, h)| (x - px).abs() < h + half) {
            continue;
        }
        painter.galley(Pos2::new(px - g.size().x / 2.0, py + 5.0), g, p.text2);
        placed.push((px, half));
    }
    if let Some(marks) = cfg.fail_marks {
        for i in 0..n {
            if marks(i) {
                fail_mark(&painter, &p, bucket_x(v, &xs, i), bottom - 6.0);
            }
        }
    }

    // direct labels at the line ends, pushed apart so they never overlap
    labels.sort_by(|a, b| a.y.total_cmp(&b.y));
    let mut ly: Vec<f32> = labels.iter().map(|l| l.y).collect();
    for i in 1..ly.len() {
        if ly[i] - ly[i - 1] < 17.0 {
            ly[i] = ly[i - 1] + 17.0;
        }
    }
    for i in (0..ly.len()).rev() {
        let limit = if i == ly.len() - 1 { bottom - 4.0 } else { ly[i + 1] - 17.0 };
        if ly[i] > limit {
            ly[i] = limit;
        }
    }
    let tx = rect.right() - pad_r(rect.width()) + 12.0;
    for (l, &yy) in labels.iter().zip(&ly) {
        let yy = yy.max(top + 4.0);
        painter.circle(Pos2::new(l.x, y(l.v)), 4.0, l.color, Stroke::new(2.0, p.s1));
        let txt = format!("{} {}", (cfg.fmt)(l.v), cfg.unit);
        let g1 = painter.layout_no_wrap(txt, bfid(12.0), p.text);
        let w = g1.size().x;
        let h = g1.size().y;
        // without a name beside it, the value carries the line's colour
        let ink = if rect.width() < 560.0 { l.color } else { p.text };
        painter.galley_with_override_text_color(Pos2::new(tx, yy - h / 2.0), g1, ink);
        if rect.width() >= 560.0 {
            painter.text(Pos2::new(tx + w + 4.0, yy), Align2::LEFT_CENTER, &l.label, fid(12.0), p.text2);
        }
    }

    if let Some((hi, x)) = overlay(&painter, &p, v, &xs, it, top, bottom) {
        for d in defs {
            if let Val::V(val) = (d.val)(hi) {
                painter.circle(Pos2::new(x, y(val)), 4.5, d.color, Stroke::new(2.0, p.s1));
            }
        }
    }
}

/// Packet loss: one lane per host on the same 0..max% scale.
pub fn loss_chart(ui: &mut Ui, v: &View, it: &mut Interact, hosts: &[(usize, String, Color32)], lane: f32) {
    let p = super::pal(ui);
    let gap = 12.0;
    let top_pad = 6.0;
    let height = top_pad + hosts.len() as f32 * (lane + gap) + 14.0;
    let (rect, painter, xs) = area(ui, "lossChart", height, v, it);
    let top = rect.top() + top_pad;
    let bottom = rect.bottom() - 22.0;
    let mut max_pct = 0f64;
    for (h, ..) in hosts {
        for b in &v.series[*h] {
            if b.sent > 0 {
                max_pct = max_pct.max(b.lost as f64 / b.sent as f64 * 100.0);
            }
        }
    }
    let y_max = 10f64.max(100f64.min(nice_max(max_pct)));
    let bw = xs.pw * v.bucket_ms as f32 / (v.to - v.from) as f32;
    let gap_px = if bw > 5.0 {
        2.0
    } else if bw > 2.5 {
        1.0
    } else {
        0.0
    };
    let hi = hover_idx(v, it.hover_t);
    time_ticks(&painter, &p, &xs, top, bottom);
    for (li, (h, label, color)) in hosts.iter().enumerate() {
        let y0 = top + li as f32 * (lane + gap) + lane;
        let yv = |pc: f64| y0 - (pc / y_max) as f32 * (lane - 14.0);
        let st = &v.stats[*h];
        let lx = rect.right() - pad_r(rect.width()) + 12.0;
        painter.rect_filled(Rect::from_min_size(Pos2::new(lx, y0 - lane + 4.0), Vec2::splat(8.0)), 1.0, *color);
        painter.text(Pos2::new(lx + 14.0, y0 - lane + 1.0), Align2::LEFT_TOP, label, bfid(12.0), p.text2);
        let pct = if st.loss_pct > 0.0 && st.loss_pct < 1.0 { format!("{:.2}", st.loss_pct) } else { format!("{:.1}", st.loss_pct) };
        painter.text(Pos2::new(lx, y0 - lane + 17.0), Align2::LEFT_TOP, format!("{} lost · {pct}%", st.lost), fid(11.0), p.muted);
        painter.text(Pos2::new(xs.left - 8.0, yv(y_max)), Align2::RIGHT_CENTER, format!("{}%", y_max), fid(11.0), p.muted);
        painter.text(Pos2::new(xs.left - 8.0, y0), Align2::RIGHT_CENTER, "0", fid(11.0), p.muted);
        let yt = yv(y_max).round() + 0.5;
        painter.line_segment([Pos2::new(xs.left, yt), Pos2::new(xs.right, yt)], Stroke::new(1.0, p.grid));
        painter.line_segment([Pos2::new(xs.left, y0 + 0.5), Pos2::new(xs.right, y0 + 0.5)], Stroke::new(1.0, p.muted));
        let mut any = false;
        for (k, b) in v.series[*h].iter().enumerate() {
            if b.lost == 0 {
                continue;
            }
            any = true;
            let pc = b.lost as f64 / b.sent as f64 * 100.0;
            let x0 = xs.x(b.t as f64) + gap_px / 2.0;
            let bwid = (bw - gap_px).max(1.5);
            let bh = (y0 - yv(pc)).max(3.0);
            let alpha = if hi.is_none() || hi == Some(k) { 1.0 } else { 0.55 };
            let r = if bwid >= 4.0 { (bwid / 2.0).min(4.0) as u8 } else { 0 };
            painter.rect_filled(
                Rect::from_min_size(Pos2::new(x0, y0 - bh), Vec2::new(bwid, bh)),
                egui::CornerRadius { nw: r, ne: r, sw: 0, se: 0 },
                p.critical.gamma_multiply(alpha),
            );
        }
        if !any {
            let msg = if st.sent > 0 { "✓ No packet loss in this range" } else { "Waiting for data…" };
            painter.text(Pos2::new(xs.left + xs.pw / 2.0, y0 - lane / 2.0 + 4.0), Align2::CENTER_CENTER, msg, fid(12.0), p.muted);
        }
    }
    overlay(&painter, &p, v, &xs, it, top, bottom);
}
