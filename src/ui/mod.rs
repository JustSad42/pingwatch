//! Look and feel: the dashboard's colours (light/dark, following Windows), Segoe UI fonts, small widgets.

pub mod app;
pub mod chart;

use std::sync::Arc;

use egui::{Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin, Pos2, Rect, Response, RichText, Sense, Stroke, TextStyle, Ui, Vec2};

use crate::view::Level;

#[derive(Clone, Copy)]
pub struct Pal {
    pub dark: bool,
    pub s0: Color32,
    pub s1: Color32,
    pub border: Color32,
    pub grid: Color32,
    pub text: Color32,
    pub text2: Color32,
    pub muted: Color32,
    pub good: Color32,
    pub warning: Color32,
    pub serious: Color32,
    pub critical: Color32,
    pub pill: Color32,
    pub select: Color32,
}

const fn hex(v: u32) -> Color32 {
    Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

pub const LIGHT: Pal = Pal {
    dark: false,
    s0: hex(0xf4f3f0),
    s1: hex(0xfcfcfb),
    border: hex(0xe4e3de),
    grid: hex(0xebeae6),
    text: hex(0x0b0b0b),
    text2: hex(0x52514e),
    muted: hex(0x7a7974),
    good: hex(0x0ca30c),
    warning: hex(0xfab219),
    serious: hex(0xec835a),
    critical: hex(0xd03b3b),
    pill: hex(0xefeee9),
    select: Color32::from_rgba_premultiplied(5, 14, 26, 31),
};

pub const DARK: Pal = Pal {
    dark: true,
    s0: hex(0x121211),
    s1: hex(0x1a1a19),
    border: hex(0x2c2c29),
    grid: hex(0x2a2a27),
    text: hex(0xf0efec),
    text2: hex(0xc3c2b7),
    muted: hex(0x8f8e86),
    good: hex(0x0ca30c),
    warning: hex(0xfab219),
    serious: hex(0xec835a),
    critical: hex(0xd03b3b),
    pill: hex(0x262624),
    select: Color32::from_rgba_premultiplied(10, 24, 41, 46),
};

pub fn pal(ui: &Ui) -> Pal {
    if ui.visuals().dark_mode {
        DARK
    } else {
        LIGHT
    }
}

/// Series colours (the --series-* variables).
pub fn series(p: &Pal, key: &str) -> Color32 {
    let (l, d) = match key {
        "google" => (0x2a78d6, 0x3987e5),
        "cloudflare" => (0xeb6834, 0xd95926),
        "router" => (0x1baf7a, 0x199e70),
        "down" => (0x6250d6, 0x9085e9),
        "up" => (0xe87ba4, 0xd55181),
        "wifi" => (0x008300, 0x008300),
        "dns" => (0x52514e, 0xc3c2b7),
        "hop2" => (0xb08d00, 0xd4ac1a),
        "hop3" => (0x5e9a00, 0x7fbf1a),
        "hop4" => (0x12967a, 0x2bbf9c),
        "hop5" => (0x1683b0, 0x35a6d8),
        "hop6" => (0x4a68d0, 0x7090f0),
        "hop7" => (0x7a48c8, 0xa07ae8),
        "hop8" => (0xb0369e, 0xdc62c8),
        "cf3" => (0xc76a12, 0xf0a050),
        "cf8" => (0x6b4f3a, 0xc9a27e),
        "gend" => (0x0b0b0b, 0xf0efec),
        // extra hosts and newly found hops: a stable colour from the id
        other => {
            const MORE: [(u32, u32); 8] = [
                (0x8a5cf6, 0xa78bfa),
                (0x0e9aa7, 0x2cc4d0),
                (0xc2410c, 0xf97316),
                (0x65a30d, 0x84cc16),
                (0xbe185d, 0xec4899),
                (0x4d7c0f, 0xa3e635),
                (0x0369a1, 0x38bdf8),
                (0x92400e, 0xd6a35c),
            ];
            let h = other.bytes().fold(0u32, |a, b| a.wrapping_mul(31).wrapping_add(b as u32));
            MORE[(h % MORE.len() as u32) as usize]
        }
    };
    hex(if p.dark { d } else { l })
}

pub fn level_color(p: &Pal, l: Level) -> Color32 {
    match l {
        Level::Good => p.good,
        Level::Warning => p.warning,
        Level::Serious => p.serious,
        Level::Critical => p.critical,
    }
}

pub fn bold_family() -> FontFamily {
    FontFamily::Name("bold".into())
}

pub fn fid(size: f32) -> FontId {
    FontId::proportional(size)
}

pub fn bfid(size: f32) -> FontId {
    FontId::new(size, bold_family())
}

pub fn bold(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text).family(bold_family()).size(size)
}

fn read_font(name: &str) -> Option<Vec<u8>> {
    let dir = std::env::var_os("WINDIR").map(std::path::PathBuf::from).unwrap_or_else(|| "C:\\Windows".into()).join("Fonts");
    std::fs::read(dir.join(name)).ok()
}

/// Segoe UI (what Windows itself uses), semibold for headings, Segoe UI Symbol for ✕ ▲ ● ✓.
pub fn setup(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let defaults = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let mut add = |key: &str, file: &str| {
        if let Some(d) = read_font(file) {
            fonts.font_data.insert(key.into(), Arc::new(FontData::from_owned(d)));
            true
        } else {
            false
        }
    };
    let has_regular = add("segoe", "segoeui.ttf");
    let has_sb = add("segoe-sb", "seguisb.ttf");
    let has_sym = add("segoe-sym", "seguisym.ttf");
    let mut regular: Vec<String> = vec![];
    if has_regular {
        regular.push("segoe".into());
    }
    if has_sym {
        regular.push("segoe-sym".into());
    }
    regular.extend(defaults.iter().cloned());
    let mut b: Vec<String> = vec![];
    if has_sb {
        b.push("segoe-sb".into());
    } else if has_regular {
        b.push("segoe".into());
    }
    if has_sym {
        b.push("segoe-sym".into());
    }
    b.extend(defaults);
    fonts.families.insert(FontFamily::Proportional, regular);
    fonts.families.insert(bold_family(), b);
    ctx.set_fonts(fonts);

    ctx.set_visuals_of(egui::Theme::Dark, visuals(&DARK));
    ctx.set_visuals_of(egui::Theme::Light, visuals(&LIGHT));
    ctx.set_theme(egui::ThemePreference::System);
    ctx.all_styles_mut(|s| {
        s.spacing.item_spacing = Vec2::new(8.0, 8.0);
        s.spacing.button_padding = Vec2::new(10.0, 5.0);
        s.spacing.interact_size.y = 28.0;
        s.text_styles.insert(TextStyle::Body, fid(14.0));
        s.text_styles.insert(TextStyle::Button, fid(13.0));
        s.text_styles.insert(TextStyle::Small, fid(12.0));
        s.text_styles.insert(TextStyle::Heading, bfid(20.0));
        s.interaction.tooltip_delay = 0.3;
    });
}

fn visuals(p: &Pal) -> egui::Visuals {
    let mut v = if p.dark { egui::Visuals::dark() } else { egui::Visuals::light() };
    v.panel_fill = p.s0;
    v.window_fill = p.s1;
    v.window_stroke = Stroke::new(1.0, p.border);
    v.window_corner_radius = CornerRadius::same(8);
    v.menu_corner_radius = CornerRadius::same(8);
    v.extreme_bg_color = p.s0;
    v.faint_bg_color = p.pill;
    v.override_text_color = Some(p.text);
    v.selection.bg_fill = hex(0x2a78d6).gamma_multiply(0.35);
    v.selection.stroke = Stroke::new(1.0, hex(0x2a78d6));
    let r = CornerRadius::same(6);
    for w in [&mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.open, &mut v.widgets.noninteractive] {
        w.corner_radius = r;
    }
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, p.border);
    v.widgets.inactive.weak_bg_fill = p.s1;
    v.widgets.inactive.bg_fill = p.s0;
    v.widgets.inactive.bg_stroke = Stroke::new(1.0, p.border);
    v.widgets.inactive.fg_stroke = Stroke::new(1.0, p.text);
    v.widgets.hovered.weak_bg_fill = p.s1;
    v.widgets.hovered.bg_fill = p.s0;
    v.widgets.hovered.bg_stroke = Stroke::new(1.0, p.muted);
    v.widgets.hovered.fg_stroke = Stroke::new(1.0, p.text);
    v.widgets.active.weak_bg_fill = p.pill;
    v.widgets.active.bg_stroke = Stroke::new(1.0, p.muted);
    v.widgets.open.weak_bg_fill = p.pill;
    v
}

/// A white-ish card with a border (the page's `.card`).
pub fn card<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let p = pal(ui);
    egui::Frame::new()
        .fill(p.s1)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::symmetric(18, 16))
        .show(ui, |ui| {
            ui.set_width((ui.available_width() - 2.0).max(0.0)); // room for the border
            add(ui)
        })
        .inner
}

/// A small coloured square.
pub fn swatch(ui: &mut Ui, color: Color32) {
    let (r, _) = ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
    ui.painter().rect_filled(r, 3.0, color);
}

pub fn paint_swatch(painter: &egui::Painter, at: Pos2, color: Color32) {
    painter.rect_filled(Rect::from_min_size(at, Vec2::splat(10.0)), 3.0, color);
}

/// A rounded toggle chip: optional check mark and swatch, then the label.
pub fn chip(ui: &mut Ui, on: bool, sw: Option<Color32>, label: &str, check: Option<bool>) -> Response {
    let p = pal(ui);
    let font = if on { bfid(13.0) } else { fid(13.0) };
    let galley = ui.painter().layout_no_wrap(label.to_string(), font, if on { p.text } else { p.text2 });
    let mut w = 22.0 + galley.size().x;
    if sw.is_some() {
        w += 17.0;
    }
    if check.is_some() {
        w += 17.0;
    }
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, 28.0), Sense::click());
    let hovered = resp.hovered();
    let painter = ui.painter();
    painter.rect(
        rect,
        CornerRadius::same(14),
        if on { p.pill } else { p.s1 },
        Stroke::new(1.0, if on || hovered { p.muted } else { p.border }),
        egui::StrokeKind::Inside,
    );
    let mut x = rect.left() + 11.0;
    let cy = rect.center().y;
    if let Some(c) = check {
        if c {
            painter.text(Pos2::new(x + 5.0, cy), egui::Align2::CENTER_CENTER, "✓", fid(11.0), p.text);
        }
        x += 17.0;
    }
    if let Some(c) = sw {
        let c = if on || check == Some(true) { c } else { c.gamma_multiply(0.35) };
        paint_swatch(painter, Pos2::new(x, cy - 5.0), c);
        x += 17.0;
    }
    painter.galley(Pos2::new(x, cy - galley.size().y / 2.0), galley, p.text);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// A segmented control. Returns the index clicked.
pub fn seg(ui: &mut Ui, items: &[(&str, bool)]) -> Option<usize> {
    let p = pal(ui);
    let mut clicked = None;
    egui::Frame::new().fill(p.s1).stroke(Stroke::new(1.0, p.border)).corner_radius(8).inner_margin(Margin::same(3)).show(ui, |ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        ui.horizontal_wrapped(|ui| {
            for (i, (label, on)) in items.iter().enumerate() {
                let text = if *on { bold(*label, 13.0).color(p.text) } else { RichText::new(*label).size(13.0).color(p.text2) };
                let b = egui::Button::new(text).fill(if *on { p.pill } else { Color32::TRANSPARENT }).stroke(Stroke::NONE).corner_radius(6).min_size(Vec2::new(0.0, 24.0));
                if ui.add(b).clicked() {
                    clicked = Some(i);
                }
            }
        });
    });
    clicked
}

/// The `.pill` status badge.
pub fn pill(ui: &mut Ui, icon: &str, icon_color: Color32, label: &str) {
    let p = pal(ui);
    egui::Frame::new().fill(p.pill).corner_radius(CornerRadius::same(12)).inner_margin(Margin::symmetric(9, 3)).show(ui, |ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.horizontal(|ui| {
            // a row inside a right-aligned layout fills right to left: add in reverse so it reads "● Good"
            if ui.layout().prefer_right_to_left() {
                ui.label(bold(label, 12.0).color(p.text));
                ui.label(RichText::new(icon).size(11.0).color(icon_color));
            } else {
                ui.label(RichText::new(icon).size(11.0).color(icon_color));
                ui.label(bold(label, 12.0).color(p.text));
            }
        });
    });
}

pub fn muted(ui: &mut Ui, text: impl Into<String>, size: f32) -> Response {
    let p = pal(ui);
    ui.label(RichText::new(text).size(size).color(p.muted))
}
