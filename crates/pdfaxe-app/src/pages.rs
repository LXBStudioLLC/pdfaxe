//! Everything that shows or changes pages: the page list, the text editor
//! and redaction panels, the stamp dialogs, and the scrolling page view.

use std::collections::{HashMap, HashSet};

use eframe::egui;
use pdfaxe_core::text::{edit_run, TextRun};
use pdfaxe_core::{
    page_numbers_in, redact_pages, rotate_pages, strip_metadata, watermark, RedactOpts, RedactRect, StampOpts,
};

use super::marks::{add_on_page, form_on_page, PageAction, PageGeom};
use super::{
    describe_strip, rasterize, theme, Mode, PdfaxeApp, Zoom, MAX_RENDER_PX, MIN_RENDER_PX, RENDER_STEP_PX,
    THUMB_WIDTH,
};

/// A redaction box after its page is turned 90° clockwise. `old_width` is
/// the page's displayed width before the turn. Display space has its origin
/// at the bottom-left, so what was the left edge becomes the top.
pub(crate) fn rotate_box_cw(r: RedactRect, old_width: f32) -> RedactRect {
    RedactRect { x: r.y, y: old_width - r.x - r.w, w: r.h, h: r.w }
}

impl PdfaxeApp {
    /// The Watermark and Page numbers dialogs.
    pub(crate) fn stamp_dialogs(&mut self, ctx: &egui::Context, pal: &theme::Palette) {
        if self.wm_open {
            let mut keep_open = true;
            let mut apply = false;
            egui::Window::new("Watermark")
                .open(&mut keep_open)
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    egui::Grid::new("wm_grid").num_columns(2).spacing([8.0, 6.0]).show(ui, |ui| {
                        ui.label("Text");
                        ui.text_edit_singleline(&mut self.wm_text);
                        ui.end_row();
                        ui.label("Pages");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.wm_pages).hint_text("all — or e.g. 1-3,5"),
                        );
                        ui.end_row();
                    });
                    ui.label(
                        egui::RichText::new("Page numbers are positions in the page list, as it is now.")
                            .color(pal.text_weak)
                            .small(),
                    );
                    ui.add_space(4.0);
                    ui.add(egui::Slider::new(&mut self.wm_size, 12.0..=144.0).text("size (pt)"));
                    ui.add(egui::Slider::new(&mut self.wm_angle, -90.0..=90.0).text("angle (°)"));
                    ui.add(egui::Slider::new(&mut self.wm_alpha, 0.05..=1.0).text("opacity"));
                    ui.add(egui::Slider::new(&mut self.wm_gray, 0.0..=1.0).text("gray"));
                    ui.add_space(6.0);
                    apply = ui.add(theme::primary_button("Stamp watermark")).clicked();
                });
            self.wm_open = keep_open;
            if apply && !self.wm_text.trim().is_empty() {
                self.apply_watermark();
            }
        }
        if self.pn_open {
            let mut keep_open = true;
            let mut apply = false;
            egui::Window::new("Page numbers")
                .open(&mut keep_open)
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.label("Format");
                        ui.text_edit_singleline(&mut self.pn_template);
                    });
                    ui.label(
                        egui::RichText::new(
                            "{page} = page number · {total} = page count — counted down the page list, \
                             bottom center of every page",
                        )
                        .color(pal.text_weak)
                        .small(),
                    );
                    ui.add_space(4.0);
                    ui.add(egui::Slider::new(&mut self.pn_size, 6.0..=24.0).text("size (pt)"));
                    ui.add(egui::Slider::new(&mut self.pn_gray, 0.0..=1.0).text("gray"));
                    ui.add_space(6.0);
                    apply = ui.add(theme::primary_button("Stamp page numbers")).clicked();
                });
            self.pn_open = keep_open;
            if apply && !self.pn_template.trim().is_empty() {
                self.apply_page_numbers();
            }
        }
    }

    fn apply_watermark(&mut self) {
        let pages: Vec<u32> = match self.rows_for(&self.wm_pages) {
            Ok(picked) => picked.into_iter().map(|(_, row)| row.src_page).collect(),
            Err(e) => {
                self.status = format!("Watermark failed: {e:#}");
                return;
            }
        };
        let opts =
            StampOpts { size: self.wm_size, gray: self.wm_gray, alpha: self.wm_alpha, angle: self.wm_angle };
        let text = self.wm_text.clone();
        let Some(open) = &mut self.open else { return };
        match open.edit_doc("watermark", |doc| watermark(doc, &pages, &text, &opts)) {
            Ok(()) => {
                open.invalidate_all();
                self.search_dirty = true;
                self.wm_open = false;
                self.status = format!("Watermarked {} page(s)", pages.len());
            }
            Err(e) => self.status = format!("Watermark failed — nothing was changed: {e:#}"),
        }
    }

    fn apply_page_numbers(&mut self) {
        let opts = StampOpts { size: self.pn_size, gray: self.pn_gray, ..Default::default() };
        let template = self.pn_template.clone();
        let Some(open) = &mut self.open else { return };
        // Number the list the reader will get: its order, without removed pages.
        let order: Vec<u32> = open.rows.iter().map(|r| r.src_page).collect();
        match open.edit_doc("page numbers", |doc| page_numbers_in(doc, &order, &template, &opts)) {
            Ok(n) => {
                open.invalidate_all();
                self.search_dirty = true;
                self.pn_open = false;
                self.status = format!("Numbered {n} pages (bottom center)");
            }
            Err(e) => self.status = format!("Page numbers failed — nothing was changed: {e:#}"),
        }
    }

    pub(crate) fn strip_metadata_now(&mut self) {
        let Some(open) = &mut self.open else { return };
        let stripped =
            open.edit_doc_if("strip metadata", |doc| Ok(strip_metadata(doc)), |rep| !rep.is_empty());
        self.status = match stripped {
            Ok(rep) if rep.is_empty() => "No document metadata to strip.".into(),
            Ok(rep) => format!("Stripped {}", describe_strip(&rep)),
            Err(e) => format!("Strip metadata failed — nothing was changed: {e:#}"),
        };
    }

    /// Burn every drawn box into the document. All of them, or — if any
    /// page fails — none: a half-redacted document is worse than an error.
    pub(crate) fn burn_redactions(&mut self) -> bool {
        let Some(open) = &mut self.open else { return false };
        if open.redact_boxes.is_empty() {
            return true;
        }
        let mut by_page: HashMap<u32, Vec<RedactRect>> = HashMap::new();
        for (p, r) in &open.redact_boxes {
            by_page.entry(*p).or_default().push(*r);
        }
        let mut jobs: Vec<(u32, Vec<RedactRect>)> = by_page.into_iter().collect();
        jobs.sort_by_key(|(p, _)| *p);
        let opts = RedactOpts {
            dpi: self.redact_dpi,
            strip_metadata: self.redact_strip_metadata,
            prune_bookmarks: self.redact_prune_bookmarks,
        };
        match open.edit_doc("redaction", |doc| redact_pages(doc, &jobs, &opts)) {
            Ok(report) => {
                open.redact_boxes.clear();
                open.invalidate_all();
                open.recompute_geometry();
                self.search_dirty = true;
                let mut msg = format!(
                    "Burned {} box(es) on {} page(s) — those pages are bitmaps now",
                    report.boxes,
                    report.pages.len()
                );
                if report.fields_detached > 0 {
                    msg.push_str(&format!(" · {} form field(s) detached", report.fields_detached));
                }
                if report.bookmarks_removed > 0 {
                    msg.push_str(&format!(" · {} bookmark(s) removed", report.bookmarks_removed));
                }
                if !report.metadata.is_empty() {
                    msg.push_str(&format!(" · stripped {}", describe_strip(&report.metadata)));
                }
                if report.structure_dropped {
                    msg.push_str(" · tag tree dropped");
                }
                msg.push_str(" · save to write it to disk");
                self.status = msg;
                true
            }
            Err(e) => {
                self.status = format!(
                    "Redaction failed — nothing was changed, and the boxes are still unburned: {e:#}"
                );
                false
            }
        }
    }

    /// Rasterize at most a couple of queued thumbnails per frame so large
    /// documents never freeze the UI; the page list re-queues what's missing.
    pub(crate) fn render_thumbnails(&mut self, ctx: &egui::Context) {
        let Some(open) = &mut self.open else { return };
        let wants = std::mem::take(&mut open.thumb_wants);
        let mut budget = 2usize;
        for page in wants {
            if open.thumbs.contains_key(&page) || open.thumb_failed.contains(&page) || budget == 0 {
                continue;
            }
            // A page that could not be drawn full-size is not tried again small.
            if open.render_errors.contains_key(&page) {
                open.thumb_failed.insert(page);
                continue;
            }
            budget -= 1;
            match rasterize(ctx, format!("thumb-{page}"), &open.bytes, page, THUMB_WIDTH) {
                Ok((tex, points)) => {
                    open.thumbs.insert(page, tex);
                    open.page_points.entry(page).or_insert(points);
                }
                Err(_) => {
                    open.thumb_failed.insert(page);
                }
            }
        }
    }

    /// Left panel: the page list, with the page-level actions.
    pub(crate) fn page_list(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        pal: &theme::Palette,
        frame: egui::Frame,
    ) {
        let last_selected = self.last_selected;
        let Some(open) = &mut self.open else { return };
        let mut move_up: Option<usize> = None;
        let mut move_down: Option<usize> = None;
        let mut rotate: Option<usize> = None;
        let mut delete: Option<usize> = None;
        let mut want_thumbs: Vec<u32> = Vec::new();

        egui::Panel::left("pages").resizable(true).default_size(240.0).frame(frame).show(ui, |ui| {
            ui.add_space(2.0);
            ui.label(
                egui::RichText::new(format!("{} PAGES", open.rows.len()))
                    .color(pal.text_weak)
                    .small()
                    .strong(),
            );
            ui.add_space(4.0);
            egui::ScrollArea::vertical().show(ui, |ui| {
                for i in 0..open.rows.len() {
                    let page = open.rows[i].src_page;
                    let is_sel = open.selected == i;
                    let card = egui::Frame::new()
                        .fill(if is_sel { pal.selected_bg } else { egui::Color32::TRANSPARENT })
                        .corner_radius(egui::CornerRadius::same(4))
                        .inner_margin(egui::Margin::same(6));
                    let card_resp = card.show(ui, |ui| {
                        let thumb_w = ui.available_width().clamp(40.0, 150.0);
                        let (pw, ph) = open.page_points.get(&page).copied().unwrap_or((595.0, 842.0));
                        let size = egui::vec2(thumb_w, thumb_w * ph / pw.max(1.0));
                        let clicked = if let Some(tex) = open.thumbs.get(&page) {
                            let resp = ui.add(
                                egui::Image::new(tex)
                                    .fit_to_exact_size(size)
                                    .corner_radius(2.0)
                                    .sense(egui::Sense::click()),
                            );
                            let stroke = if is_sel {
                                egui::Stroke::new(2.0, theme::ACCENT)
                            } else {
                                egui::Stroke::new(1.0, pal.border)
                            };
                            ui.painter().rect_stroke(resp.rect, 2.0, stroke, egui::StrokeKind::Outside);
                            resp.clicked()
                        } else {
                            let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
                            if ui.is_rect_visible(rect) {
                                ui.painter().rect_filled(rect, 2.0, pal.page_bg);
                                ui.painter().rect_stroke(
                                    rect,
                                    2.0,
                                    egui::Stroke::new(1.0, pal.border),
                                    egui::StrokeKind::Outside,
                                );
                                ui.painter().text(
                                    rect.center(),
                                    egui::Align2::CENTER_CENTER,
                                    format!("page {}", i + 1),
                                    egui::FontId::proportional(11.0),
                                    pal.text_weak,
                                );
                                if !open.thumb_failed.contains(&page) {
                                    want_thumbs.push(page);
                                }
                            }
                            resp.clicked()
                        };
                        if clicked {
                            open.selected = i;
                            open.selected_run = None;
                            open.scroll_to = Some(i);
                        }
                        // The position is what will be saved; the original
                        // page number is shown only once they differ.
                        let label = if page as usize == i + 1 {
                            format!("Page {}", i + 1)
                        } else {
                            format!("Page {} · was {page}", i + 1)
                        };
                        ui.label(egui::RichText::new(label).small().color(if is_sel {
                            pal.text
                        } else {
                            pal.text_weak
                        }));
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            if ui.small_button("Up").on_hover_text("Move this page up").clicked() {
                                move_up = Some(i);
                            }
                            if ui.small_button("Down").on_hover_text("Move this page down").clicked() {
                                move_down = Some(i);
                            }
                            if ui
                                .small_button("Rotate")
                                .on_hover_text("Turn this page 90° clockwise")
                                .clicked()
                            {
                                rotate = Some(i);
                            }
                            if ui
                                .small_button("Delete")
                                .on_hover_text("Remove this page (Ctrl+Z brings it back)")
                                .clicked()
                            {
                                delete = Some(i);
                            }
                        });
                    });
                    // Follow selection changes (scroll tracking, --page).
                    if is_sel && last_selected != Some(i) {
                        ui.scroll_to_rect(card_resp.response.rect, Some(egui::Align::Center));
                    }
                    ui.add_space(4.0);
                }
            });
        });

        open.thumb_wants = want_thumbs;
        if !open.thumb_wants.is_empty() {
            // Thumbnails still pending — keep frames coming until they're in.
            ctx.request_repaint();
        }

        if let Some(i) = move_up.filter(|&i| i > 0) {
            open.edit_rows("move page", |rows| rows.swap(i, i - 1));
            open.selected = i - 1;
        }
        if let Some(i) = move_down.filter(|&i| i + 1 < open.rows.len()) {
            open.edit_rows("move page", |rows| rows.swap(i, i + 1));
            open.selected = i + 1;
        }
        if let Some(i) = rotate {
            let src = open.rows[i].src_page;
            let (old_width, _) = open.view(src).display_size();
            match open.edit_doc("rotate page", |doc| rotate_pages(doc, &[src], 90)) {
                Ok(()) => {
                    open.invalidate_page(src);
                    open.recompute_geometry();
                    // Unburned boxes turn with the page they were drawn on.
                    for (p, r) in &mut open.redact_boxes {
                        if *p == src {
                            *r = rotate_box_cw(*r, old_width);
                        }
                    }
                    self.search_dirty = true;
                }
                Err(e) => self.status = format!("Rotate failed — nothing was changed: {e:#}"),
            }
        }
        if let Some(i) = delete {
            let src = open.rows[i].src_page;
            open.edit_rows("delete page", |rows| {
                rows.remove(i);
            });
            open.redact_boxes.retain(|(p, _)| *p != src);
            open.selected = open.selected.min(open.rows.len().saturating_sub(1));
            open.selected_run = None;
            self.search_dirty = true;
            self.status = format!("Deleted page {} — Ctrl+Z brings it back", i + 1);
        }
    }

    /// Right panel in Edit text mode: the page's text lines and the editor.
    pub(crate) fn editor_panel(&mut self, ui: &mut egui::Ui, pal: &theme::Palette, frame: egui::Frame) {
        let Some(open) = &mut self.open else { return };
        let Some(page) = open.rows.get(open.selected).map(|r| r.src_page) else { return };
        if let Some(problem) = open.ensure_runs(page) {
            self.status = format!("Couldn't read this page's text: {problem}");
        }
        let mut apply_edit: Option<TextRun> = None;

        egui::Panel::right("editor").resizable(true).default_size(320.0).frame(frame).show(ui, |ui| {
            ui.add_space(2.0);
            ui.label(egui::RichText::new("TEXT ON THIS PAGE").color(pal.text_weak).small().strong());
            ui.label(
                egui::RichText::new(
                    "Same font · paragraphs re-wrap when detected, other lines reflow in place.",
                )
                .color(pal.text_weak)
                .small(),
            );
            ui.add_space(6.0);

            let runs = open.runs_cache.get(&page).cloned().unwrap_or_default();
            egui::ScrollArea::vertical().max_height(ui.available_height() * 0.55).show(ui, |ui| {
                for (i, run) in runs.iter().enumerate() {
                    let mut label = run.text.clone();
                    if label.chars().count() > 42 {
                        label = label.chars().take(42).collect();
                        label.push('…');
                    }
                    if label.trim().is_empty() {
                        label = "(spaces)".into();
                    }
                    let text = if run.editable {
                        egui::RichText::new(label)
                    } else {
                        egui::RichText::new(label).color(pal.text_weak).italics()
                    };
                    let mut resp = ui.selectable_label(open.selected_run == Some(i), text);
                    if !run.editable {
                        resp = resp
                            .on_hover_text("Read-only — this text can be found and redacted, but not edited");
                    }
                    if resp.clicked() {
                        open.selected_run = Some(i);
                        open.edit_buffer = run.text.clone();
                    }
                }
                if runs.is_empty() {
                    ui.label(egui::RichText::new("(no text on this page)").color(pal.text_weak));
                }
            });

            ui.separator();
            if let Some(run) = open.selected_run.and_then(|ri| runs.get(ri)) {
                let why = if run.editable {
                    ""
                } else if run.in_form {
                    "· read-only (drawn through a form XObject)"
                } else {
                    "· read-only (complex font)"
                };
                ui.label(
                    egui::RichText::new(format!("{} · {:.0}pt {why}", run.font_res, run.display_size))
                        .color(pal.text_weak)
                        .small(),
                );
                ui.add(
                    egui::TextEdit::singleline(&mut open.edit_buffer)
                        .desired_width(f32::INFINITY)
                        .interactive(run.editable),
                );
                ui.add_space(4.0);
                if run.editable
                    && ui.add(theme::primary_button("Apply edit")).clicked()
                    && open.edit_buffer != run.text
                {
                    apply_edit = Some(run.clone());
                }
            } else {
                ui.label(
                    egui::RichText::new("Select a line here or click text on the page.").color(pal.text_weak),
                );
            }
        });

        if let Some(run) = apply_edit {
            let new_text = open.edit_buffer.clone();
            match open.edit_doc("text edit", |doc| edit_run(doc, page, &run, &new_text)) {
                Ok(outcome) => {
                    open.invalidate_page(page);
                    open.selected_run = None;
                    self.search_dirty = true;
                    self.status = match outcome.refont {
                        Some(font) => format!("Edited — new characters set in embedded {font}"),
                        None => "Edited".into(),
                    };
                }
                Err(e) => self.status = format!("Edit failed — nothing was changed: {e:#}"),
            }
        }
    }

    /// Right panel in Redact mode: options, the drawn boxes, and Burn.
    pub(crate) fn redact_panel(&mut self, ui: &mut egui::Ui, pal: &theme::Palette, frame: egui::Frame) {
        let Some(open) = &mut self.open else { return };
        let mut burn_clicked = false;
        egui::Panel::right("redact").resizable(true).default_size(280.0).frame(frame).show(ui, |ui| {
            ui.add_space(2.0);
            ui.label(egui::RichText::new("REDACT").color(pal.text_weak).small().strong());
            ui.label(
                egui::RichText::new(
                    "Drag boxes over content on the page, then burn them. A box is only a mark until \
                     it is burned. Burning re-renders those pages as bitmaps — the covered content is \
                     destroyed, not hidden (and the page's text stops being selectable). Annotations, \
                     form fields and the thumbnail of a burned page go with it.",
                )
                .color(pal.text_weak)
                .small(),
            );
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label("Burn resolution");
                egui::ComboBox::from_id_salt("redact_dpi")
                    .selected_text(format!("{} dpi", self.redact_dpi as u32))
                    .show_ui(ui, |ui| {
                        for d in [150.0f32, 200.0, 300.0] {
                            ui.selectable_value(&mut self.redact_dpi, d, format!("{} dpi", d as u32));
                        }
                    });
            });
            ui.checkbox(&mut self.redact_strip_metadata, "Also strip document metadata")
                .on_hover_text("Info dictionary (title, author, producer…), XMP and app-private data");
            ui.checkbox(&mut self.redact_prune_bookmarks, "Also remove bookmarks to burned pages")
                .on_hover_text("Bookmark titles tend to say what a page was about");
            ui.add_space(6.0);

            let position: HashMap<u32, usize> =
                open.rows.iter().enumerate().map(|(i, r)| (r.src_page, i + 1)).collect();
            let mut remove: Option<usize> = None;
            for (i, (p, r)) in open.redact_boxes.iter().enumerate() {
                ui.horizontal(|ui| {
                    let at = position.get(p).copied().unwrap_or(*p as usize);
                    ui.label(format!("page {at} · {:.0}×{:.0} pt", r.w, r.h));
                    if ui.small_button("Remove").on_hover_text("Remove this box").clicked() {
                        remove = Some(i);
                    }
                });
            }
            if let Some(i) = remove {
                open.redact_boxes.remove(i);
            }
            if open.redact_boxes.is_empty() {
                ui.label(egui::RichText::new("(no boxes yet — drag on the page)").color(pal.text_weak));
            } else {
                ui.add_space(8.0);
                let label = format!("Burn {} box(es)", open.redact_boxes.len());
                burn_clicked = ui.add(theme::danger_button(&label)).clicked();
                if ui.button("Clear all").clicked() {
                    open.redact_boxes.clear();
                }
            }
        });
        if burn_clicked {
            self.burn_redactions();
        }
    }

    /// Center: continuous scroll over every page in the list.
    pub(crate) fn page_view(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, pal: &theme::Palette) {
        let mode = self.mode;
        let Some(open) = &mut self.open else { return };
        let Some(page) = open.rows.get(open.selected).map(|r| r.src_page) else { return };
        let mut page_action: Option<PageAction> = None;

        egui::CentralPanel::default().show(ui, |ui| {
            let state = if !open.on_disk {
                " (not saved yet)"
            } else if open.edited() {
                " (edited)"
            } else {
                ""
            };
            let copy_note = match open.protection {
                pdfaxe_core::Protection::None => "",
                _ => " · protected file, open as an unprotected copy",
            };
            let signed_note = if open.form.signatures() > 0 {
                " · digitally signed: a copy saved from here will not carry a valid signature"
            } else {
                ""
            };
            ui.label(
                egui::RichText::new(format!(
                    "{}{state} · PDF {} · {} pages · page {}{copy_note}{signed_note}",
                    open.file_name(),
                    pdfaxe_core::info(&open.doc).version,
                    open.rows.len(),
                    open.selected + 1,
                ))
                .color(pal.text_weak)
                .small(),
            );
            ui.add_space(4.0);

            // Ctrl+scroll (or pinch) zooms the page view.
            if ui.ui_contains_pointer() {
                let zd = ctx.input(|i| i.zoom_delta());
                if (zd - 1.0).abs() > 0.001 {
                    let cur = match self.zoom {
                        Zoom::FitWidth => self.last_fit_zoom,
                        Zoom::Scale(z) => z,
                    };
                    self.zoom = Zoom::Scale((cur * zd).clamp(0.25, 5.0));
                }
            }

            // Leave room for the vertical scrollbar so fit-width never
            // triggers a horizontal one.
            let avail = (ui.available_width() - 14.0).max(200.0);
            let (pw_sel, _) = open.page_points.get(&page).copied().unwrap_or((595.0, 842.0));
            self.last_fit_zoom = avail / pw_sel.max(1.0);

            // At most one page rasterization per frame keeps scrolling fluid;
            // pending pages request another frame.
            let mut render_budget = 1usize;
            let mut pending_render = false;
            let mut keep_textures: HashSet<u32> = HashSet::new();
            let mut topmost: Option<usize> = None;
            let scroll_to = open.scroll_to.take();
            let unburned_fill = theme::ACCENT.gamma_multiply(0.30);

            egui::ScrollArea::both().show(ui, |ui| {
                ui.with_layout(egui::Layout::top_down(egui::Align::Center), |ui| {
                    let clip = ui.clip_rect();
                    // Pre-render one viewport-height around the visible band.
                    let near = clip.expand2(egui::vec2(0.0, clip.height().max(400.0)));

                    for i in 0..open.rows.len() {
                        let pg = open.rows[i].src_page;
                        let (pw, ph) = open.page_points.get(&pg).copied().unwrap_or((595.0, 842.0));
                        let view = open.view(pg);
                        let display_w = match self.zoom {
                            Zoom::FitWidth => avail,
                            Zoom::Scale(z) => pw * z,
                        };
                        let size = egui::vec2(display_w, display_w * ph / pw.max(1.0));
                        let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click_and_drag());
                        response.widget_info(|| {
                            egui::WidgetInfo::labeled(
                                egui::WidgetType::Other,
                                true,
                                format!("Page {} content", i + 1),
                            )
                        });

                        if scroll_to == Some(i) {
                            ui.scroll_to_rect(rect, Some(egui::Align::Min));
                        }
                        if topmost.is_none() && rect.bottom() > clip.top() + 4.0 {
                            topmost = Some(i);
                        }
                        if !rect.intersects(near) {
                            continue;
                        }
                        keep_textures.insert(pg);

                        let want_px = (((display_w * ctx.pixels_per_point() / RENDER_STEP_PX).ceil()
                            * RENDER_STEP_PX) as u32)
                            .clamp(MIN_RENDER_PX, MAX_RENDER_PX);
                        let has_current = open.textures.get(&pg).is_some_and(|(_, w)| *w == want_px);
                        if !has_current && !open.render_errors.contains_key(&pg) {
                            if render_budget > 0 {
                                render_budget -= 1;
                                match rasterize(ctx, format!("page-{pg}"), &open.bytes, pg, want_px) {
                                    Ok((tex, points)) => {
                                        open.textures.insert(pg, (tex, want_px));
                                        open.page_points.insert(pg, points);
                                    }
                                    Err(e) => {
                                        open.render_errors.insert(pg, format!("{e:#}"));
                                    }
                                }
                            } else {
                                pending_render = true;
                            }
                        }

                        if let Some((tex, _)) = open.textures.get(&pg) {
                            egui::Image::new(tex).corner_radius(2.0).paint_at(ui, rect);
                            // White paper on a near-white desk needs an edge.
                            ui.painter().rect_stroke(
                                rect,
                                2.0,
                                egui::Stroke::new(1.0, pal.border),
                                egui::StrokeKind::Outside,
                            );
                        } else if let Some(err) = open.render_errors.get(&pg) {
                            ui.painter().rect_filled(rect, 2.0, pal.page_bg);
                            ui.painter().rect_stroke(
                                rect,
                                2.0,
                                egui::Stroke::new(1.0, pal.border),
                                egui::StrokeKind::Outside,
                            );
                            ui.painter().text(
                                rect.center(),
                                egui::Align2::CENTER_CENTER,
                                format!("Couldn't render page {}: {err}", i + 1),
                                egui::FontId::proportional(12.0),
                                pal.error,
                            );
                        } else {
                            ui.painter().rect_filled(rect, 2.0, pal.page_bg);
                            ui.painter().rect_stroke(
                                rect,
                                2.0,
                                egui::Stroke::new(1.0, pal.border),
                                egui::StrokeKind::Outside,
                            );
                            ui.painter().text(
                                rect.center(),
                                egui::Align2::CENTER_CENTER,
                                format!("page {}", i + 1),
                                egui::FontId::proportional(12.0),
                                pal.text_weak,
                            );
                        }

                        // Screen ↔ display space (points from the displayed
                        // page's bottom-left). Text runs live in user space;
                        // `view` converts between the two.
                        let s = rect.width() / pw.max(1.0);
                        let to_display =
                            |pos: egui::Pos2| ((pos.x - rect.min.x) / s, ph - (pos.y - rect.min.y) / s);
                        let display_rect_to_screen = |dx: f32, dy: f32, dw: f32, dh: f32| {
                            egui::Rect::from_min_size(
                                egui::pos2(rect.min.x + dx * s, rect.min.y + (ph - dy - dh) * s),
                                egui::vec2(dw * s, dh * s),
                            )
                        };
                        let run_box = |run: &TextRun| -> (f32, f32, f32, f32) {
                            let ds = run.display_size.max(1.0);
                            let width_est = run
                                .width
                                .unwrap_or_else(|| run.text.chars().count() as f32 * ds * 0.55)
                                .max(12.0);
                            (run.x, run.y - ds * 0.25, width_est, ds * 1.3)
                        };

                        // Click text on any page to select it for editing.
                        if mode == Mode::EditText
                            && let (true, Some(pos)) = (response.clicked(), response.interact_pointer_pos())
                        {
                            let (dx, dy) = to_display(pos);
                            let (ux, uy) = view.from_display(dx, dy);
                            open.ensure_runs(pg);
                            if let Some(runs) = open.runs_cache.get(&pg) {
                                let mut best: Option<(usize, f32)> = None;
                                for (ri, run) in runs.iter().enumerate() {
                                    let (bx, by, bw, bh) = run_box(run);
                                    let within_x = ux >= bx - 4.0 && ux <= bx + bw + 8.0;
                                    let off = (uy - (by + bh * 0.5)).abs();
                                    if within_x && off < bh && best.is_none_or(|(_, d)| off < d) {
                                        best = Some((ri, off));
                                    }
                                }
                                if let Some((ri, _)) = best {
                                    open.selected = i;
                                    open.selected_run = Some(ri);
                                    open.edit_buffer = runs[ri].text.clone();
                                }
                            }
                        }

                        // Highlight the selected run (text edit or search jump).
                        if i == open.selected
                            && let Some(run) = open
                                .selected_run
                                .and_then(|ri| open.runs_cache.get(&pg).and_then(|r| r.get(ri)))
                        {
                            let (bx, by, bw, bh) = run_box(run);
                            let (dx, dy, dw, dh) = view.rect_to_display(bx, by, bw, bh);
                            ui.painter().rect_stroke(
                                display_rect_to_screen(dx, dy, dw, dh),
                                2.0,
                                egui::Stroke::new(2.0, theme::ACCENT_BRIGHT),
                                egui::StrokeKind::Outside,
                            );
                        }

                        // Drag boxes to redact. Until they are burned they
                        // are drawn see-through: what is under them is
                        // still there, and it should look that way.
                        if mode == Mode::Redact {
                            if response.drag_started() {
                                // The box starts where the button went down,
                                // not where the drag was recognised a few
                                // pixels later: a redaction box must cover
                                // what the user aimed at, to its edge.
                                let origin = ctx.input(|i| i.pointer.press_origin());
                                if let Some(pos) = origin.or_else(|| response.interact_pointer_pos()) {
                                    let p = to_display(pos);
                                    open.redact_drag = Some((pg, p, p));
                                }
                            }
                            if let Some((dpg, start, cur_prev)) = open.redact_drag
                                && dpg == pg
                            {
                                // Follow the pointer even when it leaves the
                                // page or the window; the last known point
                                // is what a release outside commits.
                                let cur = response
                                    .interact_pointer_pos()
                                    .or_else(|| ctx.pointer_latest_pos())
                                    .map(to_display)
                                    .unwrap_or(cur_prev);
                                open.redact_drag = Some((dpg, start, cur));
                                let (x0, x1) = (start.0.min(cur.0).max(0.0), start.0.max(cur.0).min(pw));
                                let (y0, y1) = (start.1.min(cur.1).max(0.0), start.1.max(cur.1).min(ph));
                                let scr =
                                    display_rect_to_screen(x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0));
                                ui.painter().rect_filled(scr, 0.0, unburned_fill);
                                ui.painter().rect_stroke(
                                    scr,
                                    0.0,
                                    egui::Stroke::new(1.5, theme::ACCENT),
                                    egui::StrokeKind::Outside,
                                );
                                if response.drag_stopped() {
                                    if x1 - x0 > 2.0 && y1 - y0 > 2.0 {
                                        open.redact_boxes
                                            .push((pg, RedactRect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 }));
                                    }
                                    open.redact_drag = None;
                                }
                            }
                        }
                        let geom = PageGeom { page: pg, rect, ph, s };
                        if mode == Mode::Form {
                            form_on_page(ui, &open.form, &geom, &view, &response, pal, &mut page_action);
                        }
                        if mode == Mode::Add {
                            add_on_page(ui, &mut self.add, &geom, &response, &mut page_action);
                        }

                        // Unburned boxes stay visible in every mode: they
                        // are unfinished work.
                        for (bp, r) in &open.redact_boxes {
                            if *bp == pg {
                                let scr = display_rect_to_screen(r.x, r.y, r.w, r.h);
                                ui.painter().rect_filled(scr, 0.0, unburned_fill);
                                ui.painter().rect_stroke(
                                    scr,
                                    0.0,
                                    egui::Stroke::new(1.5, theme::ACCENT),
                                    egui::StrokeKind::Outside,
                                );
                            }
                        }
                    }
                });
            });
            // A drag that ended on a frame where its page wasn't laid out
            // (scrolled away) must not linger forever.
            if open.redact_drag.is_some()
                && ctx.input(|i| !i.pointer.any_down())
                && let Some((dpg, start, cur)) = open.redact_drag.take()
            {
                let (pw, ph) = open.page_points.get(&dpg).copied().unwrap_or((595.0, 842.0));
                let (x0, x1) = (start.0.min(cur.0).max(0.0), start.0.max(cur.0).min(pw));
                let (y0, y1) = (start.1.min(cur.1).max(0.0), start.1.max(cur.1).min(ph));
                if x1 - x0 > 2.0 && y1 - y0 > 2.0 {
                    open.redact_boxes.push((dpg, RedactRect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 }));
                }
            }

            // The same for a stroke being drawn.
            if self.add.drawing() && page_action.is_none() && ctx.input(|i| !i.pointer.any_down()) {
                page_action = self.add.take_stray_stroke();
            }

            // Free textures far from the viewport so huge documents stay lean.
            open.textures.retain(|p, _| keep_textures.contains(p));
            if pending_render {
                ctx.request_repaint();
            }
            // Outside edit mode the page list follows the scroll position.
            if scroll_to.is_none()
                && mode != Mode::EditText
                && let Some(t) = topmost
            {
                open.selected = t;
            }
        });
        if let Some(action) = page_action {
            self.do_page_action(action);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_box_turns_with_its_page() {
        // A 600×800 page; a box hugging the bottom-left corner.
        let turned = rotate_box_cw(RedactRect { x: 10.0, y: 20.0, w: 100.0, h: 50.0 }, 600.0);
        // After a clockwise quarter turn the page is 800×600 and the old
        // bottom-left corner is the top-left one.
        assert_eq!(turned, RedactRect { x: 20.0, y: 490.0, w: 50.0, h: 100.0 });
        // Four turns bring it home (widths alternate 600, 800, 600, 800).
        let mut r = RedactRect { x: 10.0, y: 20.0, w: 100.0, h: 50.0 };
        for width in [600.0, 800.0, 600.0, 800.0] {
            r = rotate_box_cw(r, width);
        }
        assert_eq!(r, RedactRect { x: 10.0, y: 20.0, w: 100.0, h: 50.0 });
    }
}
