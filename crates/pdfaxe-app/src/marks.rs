//! Filling in forms, and adding to a page: typed text, a drawn signature,
//! a picture, freehand ink.
//!
//! Everything here ends in one of the engine's own operations, run as a
//! single undoable step. Nothing is kept "pending" on screen except text
//! that is still being typed into a form field - and that is written to the
//! document before anything is saved or closed.

use std::collections::HashMap;
use std::path::PathBuf;

use eframe::egui;
use pdfaxe_core::forms::{has_xfa, OFF};
use pdfaxe_core::lopdf::Document;
use pdfaxe_core::{
    add_image, add_ink, add_text, flatten_form, form_fields, image_size, set_field, signature_count,
    text_extent, FieldKind, FieldWidget, FormField, PageView,
};

use super::{guard, theme, Mode, PdfaxeApp};

/// Above this many fields the panel lists one page at a time.
const WHOLE_FORM_LIMIT: usize = 300;

/// Where a page is on screen, for converting between the mouse and display
/// space (points from the bottom-left of the page as shown).
pub(crate) struct PageGeom {
    /// Source page number.
    pub page: u32,
    pub rect: egui::Rect,
    /// Height of the displayed page, points.
    pub ph: f32,
    /// Screen points per page point.
    pub s: f32,
}

impl PageGeom {
    pub fn to_display(&self, pos: egui::Pos2) -> (f32, f32) {
        ((pos.x - self.rect.min.x) / self.s, self.ph - (pos.y - self.rect.min.y) / self.s)
    }

    pub fn to_screen(&self, point: (f32, f32)) -> egui::Pos2 {
        egui::pos2(self.rect.min.x + point.0 * self.s, self.rect.min.y + (self.ph - point.1) * self.s)
    }

    pub fn rect_to_screen(&self, dx: f32, dy: f32, dw: f32, dh: f32) -> egui::Rect {
        egui::Rect::from_min_size(
            egui::pos2(self.rect.min.x + dx * self.s, self.rect.min.y + (self.ph - dy - dh) * self.s),
            egui::vec2(dw * self.s, dh * self.s),
        )
    }
}

/// Something a click or drag on a page asked for. Collected while the pages
/// are laid out and carried out afterwards.
pub(crate) enum PageAction {
    SelectField { name: String, focus: bool },
    SetField { name: String, value: String },
    PlaceText { page: u32, at: (f32, f32) },
    PlaceInk { page: u32, strokes: Vec<Vec<(f32, f32)>>, what: &'static str },
    PlaceImage { page: u32, area: (f32, f32, f32, f32) },
    Hint(&'static str),
}

// ----- forms ----------------------------------------------------------------

/// Fill-form state of one open document.
#[derive(Default)]
pub(crate) struct FormUi {
    /// The document's fields, as read at revision `.0`.
    read: Option<(u64, Vec<FormField>)>,
    signatures: usize,
    xfa: bool,
    /// Text typed into a field and not yet written to the document.
    typing: HashMap<String, String>,
    pub(crate) selected: Option<String>,
    /// The field whose editor should take the keyboard (one frame).
    focus: Option<String>,
    /// Bring the selected field into view in the panel (one frame).
    reveal: bool,
}

impl FormUi {
    /// Read the fields again if the document changed since they were read.
    pub(crate) fn refresh(&mut self, doc: &Document, rev: u64) {
        if self.read.as_ref().is_some_and(|(at, _)| *at == rev) {
            return;
        }
        let read =
            guard::catch("reading the form", || Ok((form_fields(doc), signature_count(doc), has_xfa(doc))));
        let (fields, signatures, xfa) = read.unwrap_or_default();
        self.read = Some((rev, fields));
        self.signatures = signatures;
        self.xfa = xfa;
        // What was being typed belonged to the document as it was.
        self.typing.clear();
    }

    pub(crate) fn fields(&self) -> &[FormField] {
        self.read.as_ref().map_or(&[], |(_, fields)| fields.as_slice())
    }

    /// How many signature fields of the document are signed.
    pub(crate) fn signatures(&self) -> usize {
        self.signatures
    }
}

/// A field value the way a text box shows it.
fn shown(value: &str) -> String {
    value.replace("\r\n", "\n").replace('\r', "\n")
}

fn is_on(value: &str) -> bool {
    !value.is_empty() && value != OFF
}

fn title_of(field: &FormField) -> String {
    let label = field.label.as_deref().map(str::trim).filter(|l| !l.is_empty());
    let mut title =
        label.map_or_else(|| field.name.rsplit('.').next().unwrap_or(&field.name).to_owned(), str::to_owned);
    if title.chars().count() > 60 {
        title = title.chars().take(60).collect();
        title.push('…');
    }
    if field.required {
        title.push_str(" *");
    }
    title
}

/// The first page (by source number) a field is shown on, if any.
fn home_page(field: &FormField) -> Option<u32> {
    field.widgets.iter().filter(|w| !w.hidden && w.page >= 1).map(|w| w.page).next()
}

fn click_on_widget(field: &FormField, widget: &FieldWidget) -> PageAction {
    let name = field.name.clone();
    if !field.fillable() {
        return PageAction::SelectField { name, focus: false };
    }
    match field.kind {
        FieldKind::Checkbox | FieldKind::Radio => {
            let stands_for = widget.choice.clone();
            let on_now = is_on(&field.value) && stands_for.as_ref().is_none_or(|c| *c == field.value);
            match (on_now, field.kind) {
                // A radio button that is already chosen stays chosen.
                (true, FieldKind::Radio) => PageAction::SelectField { name, focus: false },
                (true, _) => PageAction::SetField { name, value: OFF.to_owned() },
                (false, _) => {
                    PageAction::SetField { name, value: stands_for.unwrap_or_else(|| "yes".to_owned()) }
                }
            }
        }
        _ => PageAction::SelectField { name, focus: true },
    }
}

/// Outline the form's fields on a page and turn clicks on them into actions.
pub(crate) fn form_on_page(
    ui: &egui::Ui,
    form: &FormUi,
    geom: &PageGeom,
    view: &PageView,
    response: &egui::Response,
    pal: &theme::Palette,
    action: &mut Option<PageAction>,
) {
    let page = geom.page;
    let pointer = response.hover_pos();
    let clicked_at = if response.clicked() { response.interact_pointer_pos() } else { None };
    let mut over_fillable = false;
    for field in form.fields() {
        let selected = form.selected.as_deref() == Some(field.name.as_str());
        let fillable = field.fillable();
        for widget in field.widgets.iter().filter(|w| w.page == page && !w.hidden) {
            let [left, bottom, right, top] = widget.rect;
            if right - left < 1.0 || top - bottom < 1.0 {
                continue;
            }
            let (dx, dy, dw, dh) = view.rect_to_display(left, bottom, right - left, top - bottom);
            let on_screen = geom.rect_to_screen(dx, dy, dw, dh);
            if !ui.is_rect_visible(on_screen) {
                continue;
            }
            let (fill, stroke) = if selected {
                (theme::ACCENT.gamma_multiply(0.14), egui::Stroke::new(2.0, theme::ACCENT_BRIGHT))
            } else if fillable {
                (theme::ACCENT.gamma_multiply(0.07), egui::Stroke::new(1.0, theme::ACCENT))
            } else {
                (egui::Color32::TRANSPARENT, egui::Stroke::new(1.0, pal.border))
            };
            ui.painter().rect_filled(on_screen, 0.0, fill);
            ui.painter().rect_stroke(on_screen, 0.0, stroke, egui::StrokeKind::Outside);
            over_fillable |= fillable && pointer.is_some_and(|p| on_screen.contains(p));
            if clicked_at.is_some_and(|p| on_screen.contains(p)) {
                *action = Some(click_on_widget(field, widget));
            }
        }
    }
    if over_fillable {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
}

// ----- adding to a page -----------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum AddTool {
    Text,
    Signature,
    Picture,
    Draw,
}

/// Ink colours offered as one-click swatches.
const INKS: [(&str, [f32; 3]); 3] =
    [("Black", [0.0, 0.0, 0.0]), ("Blue", [0.07, 0.2, 0.6]), ("Red", [0.69, 0.13, 0.05])];

const PAD_HEIGHT: f32 = 120.0;
/// Pen width inside the signature pad, screen points.
const PAD_PEN: f32 = 2.0;

/// What the Add panel holds between clicks.
pub(crate) struct AddUi {
    pub tool: AddTool,
    pub text: String,
    pub text_size: f32,
    /// Colour of added text and ink.
    pub colour: [f32; 3],
    /// Ink width on the page, points.
    pub pen: f32,
    /// The signature as drawn in the pad: strokes in pad points, y down.
    pub signature: Vec<Vec<(f32, f32)>>,
    pad_stroke: Option<Vec<(f32, f32)>>,
    /// Width of the placed signature on the page, points.
    pub signature_width: f32,
    /// The chosen picture and its pixel size.
    pub picture: Option<(PathBuf, (u32, u32))>,
    pub picture_width: f32,
    /// A stroke being drawn on a page: (source page, display points).
    stroke: Option<(u32, Vec<(f32, f32)>)>,
}

impl Default for AddUi {
    fn default() -> Self {
        AddUi {
            tool: AddTool::Text,
            text: String::new(),
            text_size: 12.0,
            colour: INKS[0].1,
            pen: 1.2,
            signature: Vec::new(),
            pad_stroke: None,
            signature_width: 160.0,
            picture: None,
            picture_width: 150.0,
            stroke: None,
        }
    }
}

impl AddUi {
    /// The pad's strokes laid on a page: scaled to the chosen width and
    /// centred on `centre` (display points).
    fn signature_at(&self, centre: (f32, f32)) -> Vec<Vec<(f32, f32)>> {
        let points = || self.signature.iter().flatten();
        let (min_x, max_x) =
            points().fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), p| (lo.min(p.0), hi.max(p.0)));
        let (min_y, max_y) =
            points().fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), p| (lo.min(p.1), hi.max(p.1)));
        if !(min_x.is_finite() && min_y.is_finite()) {
            return Vec::new();
        }
        let scale = self.signature_width / (max_x - min_x).max(max_y - min_y).max(1.0);
        let (mid_x, mid_y) = ((min_x + max_x) / 2.0, (min_y + max_y) / 2.0);
        self.signature
            .iter()
            .map(|stroke| {
                // The pad's y runs down the screen; the page's runs up.
                stroke
                    .iter()
                    .map(|p| (centre.0 + (p.0 - mid_x) * scale, centre.1 - (p.1 - mid_y) * scale))
                    .collect()
            })
            .collect()
    }

    /// A stroke left unfinished because the mouse was released somewhere
    /// its page was not laid out.
    pub(crate) fn take_stray_stroke(&mut self) -> Option<PageAction> {
        let (page, points) = self.stroke.take()?;
        (!points.is_empty()).then_some(PageAction::PlaceInk { page, strokes: vec![points], what: "drawing" })
    }

    pub(crate) fn drawing(&self) -> bool {
        self.stroke.is_some()
    }
}

fn colour32(rgb: [f32; 3]) -> egui::Color32 {
    let channel = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    egui::Color32::from_rgb(channel(rgb[0]), channel(rgb[1]), channel(rgb[2]))
}

fn paint_stroke(painter: &egui::Painter, points: Vec<egui::Pos2>, width: f32, colour: egui::Color32) {
    match points.len() {
        0 => {}
        1 => {
            painter.circle_filled(points[0], (width / 2.0).max(0.75), colour);
        }
        _ => {
            painter.add(egui::Shape::line(points, egui::Stroke::new(width.max(1.0), colour)));
        }
    }
}

/// Show what a click would place, follow a stroke being drawn, and turn
/// clicks and drags on a page into actions.
pub(crate) fn add_on_page(
    ui: &egui::Ui,
    add: &mut AddUi,
    geom: &PageGeom,
    response: &egui::Response,
    action: &mut Option<PageAction>,
) {
    let page = geom.page;
    let ctx = ui.ctx().clone();
    let hover = response.hover_pos();
    if hover.is_some() {
        ctx.set_cursor_icon(egui::CursorIcon::Crosshair);
    }
    let clicked_at = if response.clicked() { response.interact_pointer_pos() } else { None };
    let ghost = theme::ACCENT.gamma_multiply(0.8);
    let ink = colour32(add.colour);

    match add.tool {
        AddTool::Text => {
            let ready = !add.text.trim().is_empty();
            // The click lands on the middle of the first line.
            let top_left = |pos: egui::Pos2| {
                let (dx, dy) = geom.to_display(pos);
                (dx, dy + add.text_size * 0.5)
            };
            if let (true, Some(pos)) = (ready, hover) {
                let (w, h) = text_extent(&add.text, add.text_size);
                let (x, top) = top_left(pos);
                let on_screen = geom.rect_to_screen(x, top - h, w, h);
                ui.painter().text(
                    on_screen.left_top(),
                    egui::Align2::LEFT_TOP,
                    &add.text,
                    egui::FontId::proportional((add.text_size * geom.s).max(4.0)),
                    ink.gamma_multiply(0.75),
                );
                ui.painter().rect_stroke(
                    on_screen.expand(2.0),
                    0.0,
                    egui::Stroke::new(1.0, ghost),
                    egui::StrokeKind::Outside,
                );
            }
            if let Some(pos) = clicked_at {
                *action = Some(if ready {
                    PageAction::PlaceText { page, at: top_left(pos) }
                } else {
                    PageAction::Hint("Type the text in the panel on the right first, then click on the page.")
                });
            }
        }
        AddTool::Signature => {
            let ready = !add.signature.is_empty();
            if let (true, Some(pos)) = (ready, hover) {
                for stroke in add.signature_at(geom.to_display(pos)) {
                    let points = stroke.into_iter().map(|p| geom.to_screen(p)).collect();
                    paint_stroke(ui.painter(), points, add.pen * geom.s, ink.gamma_multiply(0.75));
                }
            }
            if let Some(pos) = clicked_at {
                *action = Some(if ready {
                    PageAction::PlaceInk {
                        page,
                        strokes: add.signature_at(geom.to_display(pos)),
                        what: "signature",
                    }
                } else {
                    PageAction::Hint(
                        "Draw your signature in the pad on the right first, then click on the page.",
                    )
                });
            }
        }
        AddTool::Picture => {
            let area = |pos: egui::Pos2, pixels: (u32, u32)| {
                let (cx, cy) = geom.to_display(pos);
                let w = add.picture_width;
                let h = w * pixels.1 as f32 / (pixels.0 as f32).max(1.0);
                (cx - w / 2.0, cy - h / 2.0, w, h)
            };
            let pixels = add.picture.as_ref().map(|(_, size)| *size);
            if let (Some(pixels), Some(pos)) = (pixels, hover) {
                let (x, y, w, h) = area(pos, pixels);
                let on_screen = geom.rect_to_screen(x, y, w, h);
                ui.painter().rect_filled(on_screen, 0.0, theme::ACCENT.gamma_multiply(0.10));
                ui.painter().rect_stroke(
                    on_screen,
                    0.0,
                    egui::Stroke::new(1.0, ghost),
                    egui::StrokeKind::Outside,
                );
                ui.painter().text(
                    on_screen.center(),
                    egui::Align2::CENTER_CENTER,
                    "picture",
                    egui::FontId::proportional(11.0),
                    ghost,
                );
            }
            if let Some(pos) = clicked_at {
                *action = Some(match pixels {
                    Some(pixels) => PageAction::PlaceImage { page, area: area(pos, pixels) },
                    None => PageAction::Hint(
                        "Choose a picture in the panel on the right first, then click on the page.",
                    ),
                });
            }
        }
        AddTool::Draw => {
            if response.drag_started() {
                // From where the button went down, not where the drag was
                // recognised a few pixels later.
                let origin = ctx.input(|i| i.pointer.press_origin());
                if let Some(pos) = origin.or_else(|| response.interact_pointer_pos()) {
                    add.stroke = Some((page, vec![geom.to_display(pos)]));
                }
            }
            let mut finished = false;
            if let Some((on_page, points)) = &mut add.stroke
                && *on_page == page
            {
                if let Some(pos) = response.interact_pointer_pos().or_else(|| ctx.pointer_latest_pos()) {
                    let next = geom.to_display(pos);
                    let moved = points.last().is_none_or(|last| {
                        (last.0 - next.0).abs() + (last.1 - next.1).abs() > 0.6 / geom.s.max(0.1)
                    });
                    if moved {
                        points.push(next);
                    }
                }
                let on_screen = points.iter().map(|p| geom.to_screen(*p)).collect();
                paint_stroke(ui.painter(), on_screen, add.pen * geom.s, ink);
                finished = response.drag_stopped();
            }
            if finished {
                *action = add.take_stray_stroke();
            } else if let Some(pos) = clicked_at {
                // A click without a drag is a dot.
                *action = Some(PageAction::PlaceInk {
                    page,
                    strokes: vec![vec![geom.to_display(pos)]],
                    what: "drawing",
                });
            }
        }
    }
}

fn colour_row(ui: &mut egui::Ui, colour: &mut [f32; 3]) {
    ui.horizontal(|ui| {
        ui.label("Colour");
        for (name, rgb) in INKS {
            let chosen = *colour == rgb;
            let (rect, response) = ui.allocate_exact_size(egui::vec2(20.0, 20.0), egui::Sense::click());
            response.widget_info(|| {
                egui::WidgetInfo::selected(egui::WidgetType::RadioButton, true, chosen, name)
            });
            ui.painter().rect_filled(rect.shrink(3.0), 2.0, colour32(rgb));
            if chosen {
                ui.painter().rect_stroke(
                    rect,
                    2.0,
                    egui::Stroke::new(2.0, theme::ACCENT),
                    egui::StrokeKind::Inside,
                );
            }
            if response.on_hover_text(name).clicked() {
                *colour = rgb;
            }
        }
        ui.color_edit_button_rgb(colour).on_hover_text("Any other colour");
    });
}

impl PdfaxeApp {
    /// Write what is still being typed into form fields to the document.
    /// Called before anything is saved, closed or flattened, so a value on
    /// screen is never left out of the file.
    pub(crate) fn commit_typing(&mut self) {
        let Some(open) = &mut self.open else { return };
        if open.form.typing.is_empty() {
            return;
        }
        let typed = std::mem::take(&mut open.form.typing);
        let sets: Vec<(String, String)> = open
            .form
            .fields()
            .iter()
            .filter(|f| f.fillable())
            .filter_map(|f| {
                let text = typed.get(&f.name)?;
                (*text != shown(&f.value)).then(|| (f.name.clone(), text.clone()))
            })
            .collect();
        self.set_form_values(sets);
    }

    /// Fill in fields, each as its own undoable step.
    pub(crate) fn set_form_values(&mut self, sets: Vec<(String, String)>) {
        let Some(open) = &mut self.open else { return };
        for (name, value) in sets {
            let pages: Vec<u32> = open
                .form
                .fields()
                .iter()
                .filter(|f| f.name == name)
                .flat_map(|f| f.widgets.iter().map(|w| w.page))
                .collect();
            match open.edit_doc("form field", |doc| set_field(doc, &name, &value)) {
                Ok(()) => {
                    for page in pages {
                        open.invalidate_page(page);
                    }
                    open.form.selected = Some(name.clone());
                    self.status = format!("Filled in “{name}”");
                }
                Err(e) => {
                    self.status = format!("Couldn't fill in “{name}” — it keeps its old value: {e:#}");
                }
            }
        }
    }

    pub(crate) fn has_form(&self) -> bool {
        self.open.as_ref().is_some_and(|o| !o.form.fields().is_empty())
    }

    /// Make the form's fields part of the page.
    pub(crate) fn flatten_form_now(&mut self) {
        self.commit_typing();
        let Some(open) = &mut self.open else { return };
        match open.edit_doc_if("flatten form", flatten_form, |fields| *fields > 0) {
            Ok(0) => self.status = "This PDF has no form fields to flatten.".into(),
            Ok(fields) => {
                open.invalidate_all();
                open.form.selected = None;
                self.search_dirty = true;
                self.status = format!(
                    "Flattened {fields} field(s) — what they showed is part of the page now and can no longer be \
                     changed · Ctrl+Z takes it back"
                );
            }
            Err(e) => self.status = format!("Flatten failed — nothing was changed: {e:#}"),
        }
    }

    /// Right panel in Fill form mode: every field with its editor.
    pub(crate) fn form_panel(&mut self, ui: &mut egui::Ui, pal: &theme::Palette, frame: egui::Frame) {
        let Some(open) = &mut self.open else { return };
        open.form.refresh(&open.doc, open.rev);
        let fields: Vec<FormField> = open.form.fields().to_vec();
        let position: HashMap<u32, usize> =
            open.rows.iter().enumerate().map(|(i, r)| (r.src_page, i)).collect();
        let current = open.rows.get(open.selected).map(|r| r.src_page);
        let focus = open.form.focus.take();
        let reveal = std::mem::take(&mut open.form.reveal);
        let whole = fields.len() <= WHOLE_FORM_LIMIT;

        // (list position, field) for every field that is on a page still in
        // the list; one page at a time when the form is very large.
        let mut listed: Vec<(usize, &FormField)> = fields
            .iter()
            .filter_map(|f| {
                let page = home_page(f)?;
                let at = *position.get(&page)?;
                (whole || Some(page) == current).then_some((at, f))
            })
            .collect();
        listed.sort_by_key(|(at, _)| *at);

        let mut sets: Vec<(String, String)> = Vec::new();
        let mut commit = false;
        let mut select: Option<(String, Option<usize>)> = None;
        let mut flatten = false;
        let mut to_add = false;

        egui::Panel::right("form").resizable(true).default_size(320.0).frame(frame).show(ui, |ui| {
            ui.add_space(2.0);
            ui.label(egui::RichText::new("FORM").color(pal.text_weak).small().strong());
            if fields.is_empty() {
                ui.add_space(4.0);
                ui.label(egui::RichText::new("This PDF has no form fields.").color(pal.text_weak));
                ui.label(
                    egui::RichText::new("To write on it anyway, put text where you need it with Add / sign.")
                        .color(pal.text_weak)
                        .small(),
                );
                ui.add_space(6.0);
                to_add = ui.button("Add text instead").clicked();
                return;
            }
            let mut notes = String::from(
                "Click a field on the page or fill it in here. Scripts inside the form are not run, so \
                 totals the form computes for itself do not update.",
            );
            if open.form.xfa {
                notes.push_str(" This form also carries an XFA layer; filling it here removes that layer.");
            }
            ui.label(egui::RichText::new(notes).color(pal.text_weak).small());
            if open.form.signatures > 0 {
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new(
                        "This document is digitally signed. A copy saved from here no longer carries a valid \
                         signature.",
                    )
                    .color(pal.error)
                    .small(),
                );
            }
            if !whole {
                ui.label(
                    egui::RichText::new(format!(
                        "Showing the fields of the page in view — the form has {} in all.",
                        fields.len()
                    ))
                    .color(pal.text_weak)
                    .small(),
                );
            }
            ui.add_space(6.0);

            egui::ScrollArea::vertical().max_height((ui.available_height() - 44.0).max(80.0)).show(ui, |ui| {
                let mut heading: Option<usize> = None;
                for (at, field) in &listed {
                    if heading != Some(*at) {
                        heading = Some(*at);
                        ui.add_space(4.0);
                        ui.label(egui::RichText::new(format!("PAGE {}", at + 1)).color(pal.text_weak).small());
                    }
                    let chosen = open.form.selected.as_deref() == Some(field.name.as_str());
                    let entry = egui::Frame::new()
                        .fill(if chosen { pal.selected_bg } else { egui::Color32::TRANSPARENT })
                        .corner_radius(egui::CornerRadius::same(4))
                        .inner_margin(egui::Margin::same(6))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            let title = ui
                                .add(
                                    egui::Label::new(egui::RichText::new(title_of(field)).strong())
                                        .sense(egui::Sense::click()),
                                )
                                .on_hover_text(format!("Field name: {} · click to show it on the page", field.name));
                            if title.clicked() {
                                select = Some((field.name.clone(), Some(*at)));
                            }
                            let name = &field.name;
                            let enabled = field.fillable();
                            match field.kind {
                                FieldKind::Text => {
                                    let buffer =
                                        open.form.typing.entry(name.clone()).or_insert_with(|| shown(&field.value));
                                    let mut edit = if field.multiline {
                                        egui::TextEdit::multiline(buffer).desired_rows(3)
                                    } else {
                                        egui::TextEdit::singleline(buffer)
                                    };
                                    edit = edit.desired_width(f32::INFINITY).password(field.password);
                                    if let Some(limit) = field.max_len {
                                        edit = edit.char_limit(limit);
                                    }
                                    let response = ui.add_enabled(enabled, edit).labelled_by(title.id);
                                    if focus.as_deref() == Some(name.as_str()) {
                                        response.request_focus();
                                    }
                                    if response.gained_focus() {
                                        select = Some((name.clone(), None));
                                    }
                                    commit |= response.lost_focus();
                                }
                                FieldKind::Checkbox if field.options.len() <= 1 => {
                                    let mut on = is_on(&field.value);
                                    let tick = ui.add_enabled(enabled, egui::Checkbox::without_text(&mut on));
                                    if tick.labelled_by(title.id).changed() {
                                        let value = if on {
                                            field.options.first().cloned().unwrap_or_else(|| "yes".to_owned())
                                        } else {
                                            OFF.to_owned()
                                        };
                                        sets.push((name.clone(), value));
                                    }
                                }
                                FieldKind::Checkbox | FieldKind::Radio => {
                                    ui.add_enabled_ui(enabled, |ui| {
                                        ui.horizontal_wrapped(|ui| {
                                            for option in &field.options {
                                                if ui.radio(field.value == *option, option).clicked()
                                                    && field.value != *option
                                                {
                                                    sets.push((name.clone(), option.clone()));
                                                }
                                            }
                                            if is_on(&field.value) && ui.small_button("Clear").clicked() {
                                                sets.push((name.clone(), OFF.to_owned()));
                                            }
                                        });
                                    });
                                }
                                FieldKind::Dropdown | FieldKind::ListBox => {
                                    ui.add_enabled_ui(enabled, |ui| {
                                        let current = if field.value.is_empty() { "(nothing chosen)" } else { &field.value };
                                        egui::ComboBox::from_id_salt(("form-choice", name))
                                            .selected_text(current)
                                            .width(ui.available_width() - 8.0)
                                            .show_ui(ui, |ui| {
                                                for option in &field.options {
                                                    if ui.selectable_label(field.value == *option, option).clicked()
                                                        && field.value != *option
                                                    {
                                                        sets.push((name.clone(), option.clone()));
                                                    }
                                                }
                                            });
                                        if field.editable {
                                            let buffer = open
                                                .form
                                                .typing
                                                .entry(name.clone())
                                                .or_insert_with(|| shown(&field.value));
                                            let response = ui.add(
                                                egui::TextEdit::singleline(buffer)
                                                    .desired_width(f32::INFINITY)
                                                    .hint_text("…or type your own"),
                                            );
                                            commit |= response.lost_focus();
                                        }
                                        if field.multi_select {
                                            ui.label(
                                                egui::RichText::new("One choice at a time here.")
                                                    .color(pal.text_weak)
                                                    .small(),
                                            );
                                        }
                                    });
                                }
                                FieldKind::Button => {
                                    ui.label(
                                        egui::RichText::new("A button that runs a script — it does nothing here.")
                                            .color(pal.text_weak)
                                            .small(),
                                    );
                                }
                                FieldKind::Signature => {
                                    let state = if field.value.is_empty() { "not signed" } else { "signed" };
                                    ui.label(
                                        egui::RichText::new(format!(
                                            "Digital signature field ({state}). PDFAxe does not sign digitally; \
                                             Add / sign can draw a signature on the page."
                                        ))
                                        .color(pal.text_weak)
                                        .small(),
                                    );
                                }
                            }
                            if field.read_only && field.kind != FieldKind::Button && field.kind != FieldKind::Signature {
                                ui.label(egui::RichText::new("Read-only").color(pal.text_weak).small());
                            }
                        });
                    if chosen && reveal {
                        ui.scroll_to_rect(entry.response.rect, Some(egui::Align::Center));
                    }
                }
                if listed.is_empty() {
                    ui.label(egui::RichText::new("(no fields on this page)").color(pal.text_weak));
                }
            });

            ui.separator();
            flatten = ui
                .button("Flatten form")
                .on_hover_text(
                    "Make the fields part of the page: what they show stays, and nobody can change it afterwards",
                )
                .clicked();
        });

        if let Some((name, jump)) = select {
            open.form.selected = Some(name);
            if let Some(at) = jump {
                open.selected = at;
                open.scroll_to = Some(at);
            }
        }
        if to_add {
            self.mode = Mode::Add;
        }
        if commit || !sets.is_empty() {
            self.commit_typing();
        }
        if !sets.is_empty() {
            self.set_form_values(sets);
        }
        if flatten {
            self.flatten_form_now();
        }
    }

    /// Right panel in Add mode: the tools and what they will place.
    pub(crate) fn add_panel(&mut self, ui: &mut egui::Ui, pal: &theme::Palette, frame: egui::Frame) {
        let mut choose_picture = false;
        let add = &mut self.add;
        egui::Panel::right("add").resizable(true).default_size(320.0).frame(frame).show(ui, |ui| {
            ui.add_space(2.0);
            ui.label(egui::RichText::new("ADD TO THE PAGE").color(pal.text_weak).small().strong());
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                for (tool, label) in [
                    (AddTool::Text, "Text"),
                    (AddTool::Signature, "Signature"),
                    (AddTool::Picture, "Picture"),
                    (AddTool::Draw, "Draw"),
                ] {
                    ui.selectable_value(&mut add.tool, tool, label);
                }
            });
            ui.separator();
            let hint = |ui: &mut egui::Ui, text: &str| {
                ui.label(egui::RichText::new(text).color(pal.text_weak).small());
            };
            match add.tool {
                AddTool::Text => {
                    ui.add(
                        egui::TextEdit::multiline(&mut add.text)
                            .desired_rows(3)
                            .desired_width(f32::INFINITY)
                            .hint_text("Type here, then click on the page"),
                    );
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label("Size");
                        ui.add(egui::DragValue::new(&mut add.text_size).range(4.0..=144.0).speed(0.25).suffix(" pt"));
                    });
                    colour_row(ui, &mut add.colour);
                    ui.add_space(6.0);
                    hint(ui, "Click on a page to put the text there. It becomes part of the page. Ctrl+Z takes it back.");
                }
                AddTool::Signature => {
                    ui.label("Draw your signature:");
                    let width = ui.available_width();
                    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, PAD_HEIGHT), egui::Sense::drag());
                    response
                        .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Other, true, "Signature pad"));
                    let painter = ui.painter_at(rect);
                    // Paper, whatever the theme: this is what goes on a page.
                    painter.rect_filled(rect, 2.0, egui::Color32::WHITE);
                    painter.rect_stroke(rect, 2.0, egui::Stroke::new(1.0, pal.border), egui::StrokeKind::Inside);
                    let rule = rect.bottom() - PAD_HEIGHT * 0.28;
                    painter.line_segment(
                        [egui::pos2(rect.left() + 12.0, rule), egui::pos2(rect.right() - 12.0, rule)],
                        egui::Stroke::new(1.0, egui::Color32::from_gray(205)),
                    );
                    let local = |pos: egui::Pos2| (pos.x - rect.min.x, pos.y - rect.min.y);
                    if response.drag_started() {
                        let origin = ui.input(|i| i.pointer.press_origin());
                        if let Some(pos) = origin.or_else(|| response.interact_pointer_pos()) {
                            add.pad_stroke = Some(vec![local(pos)]);
                        }
                    }
                    let pointer = response.interact_pointer_pos().or_else(|| ui.ctx().pointer_latest_pos());
                    if let (Some(points), Some(pos)) = (&mut add.pad_stroke, pointer) {
                        let next = local(rect.clamp(pos));
                        if points.last().is_none_or(|l| (l.0 - next.0).abs() + (l.1 - next.1).abs() > 0.8) {
                            points.push(next);
                        }
                    }
                    if (response.drag_stopped() || (add.pad_stroke.is_some() && ui.input(|i| !i.pointer.any_down())))
                        && let Some(points) = add.pad_stroke.take() {
                            add.signature.push(points);
                        }
                    let ink = colour32(add.colour);
                    for stroke in add.signature.iter().chain(add.pad_stroke.iter()) {
                        let points = stroke.iter().map(|p| egui::pos2(rect.min.x + p.0, rect.min.y + p.1)).collect();
                        paint_stroke(&painter, points, PAD_PEN, ink);
                    }
                    ui.horizontal(|ui| {
                        if ui.add_enabled(!add.signature.is_empty(), egui::Button::new("Clear")).clicked() {
                            add.signature.clear();
                        }
                    });
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label("Width on the page");
                        ui.add(
                            egui::DragValue::new(&mut add.signature_width).range(30.0..=500.0).speed(1.0).suffix(" pt"),
                        );
                    });
                    ui.horizontal(|ui| {
                        ui.label("Pen");
                        ui.add(egui::DragValue::new(&mut add.pen).range(0.3..=8.0).speed(0.05).suffix(" pt"));
                    });
                    colour_row(ui, &mut add.colour);
                    ui.add_space(6.0);
                    hint(ui, "Click on a page to place it — as many times as you need.");
                    ui.add_space(4.0);
                    hint(
                        ui,
                        "This puts a drawing of your signature on the page. It is not a digital signature: it \
                         does not prove who signed or that the document is unchanged. The drawing is kept only \
                         until PDFAxe is closed.",
                    );
                }
                AddTool::Picture => {
                    choose_picture = ui.button("Choose picture…").clicked();
                    match &add.picture {
                        Some((path, (w, h))) => {
                            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                            ui.label(format!("{name} · {w}×{h} px"));
                            ui.horizontal(|ui| {
                                ui.label("Width on the page");
                                ui.add(
                                    egui::DragValue::new(&mut add.picture_width)
                                        .range(8.0..=2000.0)
                                        .speed(1.0)
                                        .suffix(" pt"),
                                );
                            });
                            ui.add_space(6.0);
                            hint(ui, "Click on a page to place it. Ctrl+Z takes it back.");
                        }
                        None => hint(
                            ui,
                            "A PNG or JPEG: a scanned signature, a stamp, a logo. See-through parts of a PNG \
                             stay see-through.",
                        ),
                    }
                }
                AddTool::Draw => {
                    ui.horizontal(|ui| {
                        ui.label("Pen");
                        ui.add(egui::DragValue::new(&mut add.pen).range(0.3..=8.0).speed(0.05).suffix(" pt"));
                    });
                    colour_row(ui, &mut add.colour);
                    ui.add_space(6.0);
                    hint(ui, "Drag on a page to draw. Every stroke is one step for Ctrl+Z.");
                }
            }
        });

        if choose_picture && let Some(path) = self.shell.pick_image() {
            match guard::catch("reading the picture", || image_size(&path)) {
                Ok((w, h)) => {
                    // Natural size at 96 px per inch, within reason.
                    self.add.picture_width = (w as f32 * 0.75).clamp(24.0, 300.0);
                    self.add.picture = Some((path, (w, h)));
                }
                Err(e) => self.status = format!("That picture can't be used: {e:#}"),
            }
        }
    }

    /// Carry out what a click or drag on a page asked for.
    pub(crate) fn do_page_action(&mut self, action: PageAction) {
        match action {
            PageAction::Hint(text) => self.status = text.to_owned(),
            PageAction::SelectField { name, focus } => {
                if let Some(open) = &mut self.open {
                    open.form.selected = Some(name.clone());
                    open.form.reveal = true;
                    if focus {
                        open.form.focus = Some(name);
                    }
                }
            }
            PageAction::SetField { name, value } => {
                self.commit_typing();
                if let Some(open) = &mut self.open {
                    open.form.reveal = true;
                }
                self.set_form_values(vec![(name, value)]);
            }
            PageAction::PlaceText { page, at } => {
                let (text, size, colour) = (self.add.text.clone(), self.add.text_size, self.add.colour);
                self.place(page, "added text", "Text added", |doc| {
                    add_text(doc, page, at, &text, size, colour).map(|font| {
                        font.map(|font| {
                            format!(" · characters Helvetica does not have are set in embedded {font}")
                        })
                    })
                });
            }
            PageAction::PlaceInk { page, strokes, what } => {
                let (pen, colour) = (self.add.pen, self.add.colour);
                let done = if what == "signature" { "Signature drawn" } else { "Drawing added" };
                self.place(page, what, done, |doc| add_ink(doc, page, &strokes, pen, colour).map(|()| None));
            }
            PageAction::PlaceImage { page, area } => {
                let Some((path, _)) = self.add.picture.clone() else { return };
                self.place(page, "picture", "Picture placed", |doc| {
                    add_image(doc, page, &path, area).map(|()| None)
                });
            }
        }
    }

    /// One addition to one page, as one undoable step.
    fn place(
        &mut self,
        page: u32,
        label: &str,
        done: &str,
        f: impl FnOnce(&mut Document) -> anyhow::Result<Option<String>>,
    ) {
        let Some(open) = &mut self.open else { return };
        let at = open.rows.iter().position(|r| r.src_page == page).map_or(page as usize, |i| i + 1);
        match open.edit_doc(label, f) {
            Ok(note) => {
                open.invalidate_page(page);
                self.search_dirty = true;
                self.status =
                    format!("{done} on page {at}{} · Ctrl+Z takes it back", note.unwrap_or_default());
            }
            Err(e) => self.status = format!("Nothing was added: {e:#}"),
        }
    }
}
