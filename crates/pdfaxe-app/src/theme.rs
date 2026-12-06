//! PDFAxe visual theme - the brand's own colours: warm paper, near-black
//! ink, and the red of the crossed axes. Light is the default; dark mode
//! mirrors the same hierarchy.

use eframe::egui::{self, Color32, CornerRadius, Stroke};

/// Axe red, as on the logo and the website. For strokes, highlights and the
/// wordmark - not for small text on white, where it is too light to read.
pub const ACCENT: Color32 = Color32::from_rgb(0xE5, 0x31, 0x1B);
/// Brighter red for highlights drawn on top of page content.
pub const ACCENT_BRIGHT: Color32 = Color32::from_rgb(0xFF, 0x5F, 0x45);
/// Deep red: button fills (white text reads at about 7:1) and small red text.
pub const ACCENT_DEEP: Color32 = Color32::from_rgb(0xB1, 0x22, 0x0D);
/// Darker still, for actions that destroy content.
pub const DANGER: Color32 = Color32::from_rgb(0x7F, 0x16, 0x06);

pub struct Palette {
    pub page_bg: Color32,
    pub card_bg: Color32,
    pub border: Color32,
    pub text: Color32,
    pub text_weak: Color32,
    pub hover_bg: Color32,
    pub selected_bg: Color32,
    pub field_bg: Color32,
    /// Error text that stays readable on `card_bg`.
    pub error: Color32,
}

pub fn palette(dark: bool) -> Palette {
    if dark {
        Palette {
            page_bg: Color32::from_rgb(0x11, 0x11, 0x14),
            card_bg: Color32::from_rgb(0x1C, 0x1C, 0x21),
            border: Color32::from_rgb(0x3A, 0x3A, 0x42),
            text: Color32::from_rgb(0xF4, 0xF4, 0xF0),
            text_weak: Color32::from_rgb(0xB8, 0xB8, 0xBF),
            hover_bg: Color32::from_rgb(0x2E, 0x1A, 0x17),
            selected_bg: Color32::from_rgb(0x5C, 0x1B, 0x10),
            field_bg: Color32::from_rgb(0x0B, 0x0B, 0x0D),
            error: ACCENT_BRIGHT,
        }
    } else {
        Palette {
            page_bg: Color32::from_rgb(0xFA, 0xFA, 0xF7),
            card_bg: Color32::WHITE,
            border: Color32::from_rgb(0xD9, 0xD9, 0xD1),
            text: Color32::from_rgb(0x11, 0x11, 0x14),
            text_weak: Color32::from_rgb(0x50, 0x4F, 0x48),
            hover_bg: Color32::from_rgb(0xFD, 0xEE, 0xEB),
            selected_bg: Color32::from_rgb(0xFA, 0xD9, 0xD3),
            field_bg: Color32::WHITE,
            error: ACCENT_DEEP,
        }
    }
}

pub fn apply(ctx: &egui::Context, dark: bool) {
    let p = palette(dark);
    let mut v = if dark { egui::Visuals::dark() } else { egui::Visuals::light() };

    v.panel_fill = p.page_bg;
    v.window_fill = p.card_bg;
    v.extreme_bg_color = p.field_bg;
    v.faint_bg_color = p.hover_bg;
    v.override_text_color = Some(p.text);
    v.hyperlink_color = if dark { ACCENT_BRIGHT } else { ACCENT_DEEP };
    v.selection.bg_fill = p.selected_bg;
    v.selection.stroke = Stroke::new(1.0, ACCENT);

    let radius = CornerRadius::same(4);
    for w in [
        &mut v.widgets.noninteractive,
        &mut v.widgets.inactive,
        &mut v.widgets.hovered,
        &mut v.widgets.active,
        &mut v.widgets.open,
    ] {
        w.corner_radius = radius;
        w.fg_stroke = Stroke::new(1.0, p.text);
    }
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, p.border);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0, p.text_weak);

    v.widgets.inactive.weak_bg_fill = p.card_bg;
    v.widgets.inactive.bg_fill = p.card_bg;
    v.widgets.inactive.bg_stroke = Stroke::new(1.0, p.border);

    v.widgets.hovered.weak_bg_fill = p.hover_bg;
    v.widgets.hovered.bg_fill = p.hover_bg;
    v.widgets.hovered.bg_stroke = Stroke::new(1.0, ACCENT);

    v.widgets.active.weak_bg_fill = p.selected_bg;
    v.widgets.active.bg_fill = p.selected_bg;
    v.widgets.active.bg_stroke = Stroke::new(1.0, ACCENT);

    v.widgets.open.weak_bg_fill = p.hover_bg;
    v.widgets.open.bg_fill = p.card_bg;
    v.widgets.open.bg_stroke = Stroke::new(1.0, p.border);

    ctx.set_visuals(v);
}

/// White-on-red primary action button.
pub fn primary_button(text: &str) -> egui::Button<'static> {
    egui::Button::new(egui::RichText::new(text.to_owned()).color(Color32::WHITE).strong()).fill(ACCENT_DEEP)
}

/// Darker red for actions that destroy content (burning redactions).
pub fn danger_button(text: &str) -> egui::Button<'static> {
    egui::Button::new(egui::RichText::new(text.to_owned()).color(Color32::WHITE).strong()).fill(DANGER)
}

/// The PDF**Axe** wordmark as a two-colour layout job.
pub fn wordmark(size: f32, text_color: Color32) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    let base = egui::TextFormat {
        font_id: egui::FontId::proportional(size),
        color: text_color,
        ..Default::default()
    };
    let mut red = base.clone();
    red.color = ACCENT;
    job.append("PDF", 0.0, base);
    job.append("Axe", 0.0, red);
    job
}
