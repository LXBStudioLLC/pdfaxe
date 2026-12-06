//! The window's chrome: the menu bar and the toolbar under it.

use eframe::egui;

use super::{
    search_box_id, theme, zoom_in, zoom_out, Mode, PdfaxeApp, Zoom, ISSUES_URL, RELEASES_URL, SOURCE_URL,
};

impl PdfaxeApp {
    pub(crate) fn menus(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let has_doc = self.open.is_some();
        let can_save = self.open.as_ref().is_some_and(|o| !o.rows.is_empty());

        ui.menu_button("File", |ui| {
            if ui.add(egui::Button::new("Open…").shortcut_text("Ctrl+O")).clicked() {
                ui.close();
                self.open_dialog();
            }
            if ui.add_enabled(can_save, egui::Button::new("Save").shortcut_text("Ctrl+S")).clicked() {
                ui.close();
                self.save();
            }
            if ui.add_enabled(can_save, egui::Button::new("Save as…").shortcut_text("Ctrl+Shift+S")).clicked()
            {
                ui.close();
                self.save_as();
            }
            ui.separator();
            if ui
                .add_enabled(has_doc, egui::Button::new("Add pages from another PDF…"))
                .on_hover_text("Put another PDF's pages at the end of this one (merge)")
                .clicked()
            {
                ui.close();
                self.add_pages_dialog();
            }
            if ui.add_enabled(can_save, egui::Button::new("Extract pages…")).clicked() {
                ui.close();
                self.extract_open = true;
            }
            if ui.add_enabled(can_save, egui::Button::new("Export pages as images…")).clicked() {
                ui.close();
                self.export_open = true;
            }
            ui.separator();
            if ui.add_enabled(has_doc, egui::Button::new("Close document")).clicked() {
                ui.close();
                self.close_document();
            }
            if ui.button("Quit").clicked() {
                ui.close();
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        });

        ui.menu_button("Edit", |ui| {
            let (undo, redo) = self.undo_redo_labels();
            let undo_text = undo.as_deref().map_or("Undo".to_owned(), |l| format!("Undo {l}"));
            if ui.add_enabled(undo.is_some(), egui::Button::new(undo_text).shortcut_text("Ctrl+Z")).clicked()
            {
                ui.close();
                self.undo();
            }
            let redo_text = redo.as_deref().map_or("Redo".to_owned(), |l| format!("Redo {l}"));
            if ui.add_enabled(redo.is_some(), egui::Button::new(redo_text).shortcut_text("Ctrl+Y")).clicked()
            {
                ui.close();
                self.redo();
            }
            ui.separator();
            if ui.add_enabled(has_doc, egui::Button::new("Find…").shortcut_text("Ctrl+F")).clicked() {
                ui.close();
                ctx.memory_mut(|m| m.request_focus(search_box_id()));
            }
        });

        ui.menu_button("View", |ui| {
            let cur = match self.zoom {
                Zoom::FitWidth => self.last_fit_zoom,
                Zoom::Scale(z) => z,
            };
            if ui.add_enabled(has_doc, egui::Button::new("Zoom in")).clicked() {
                ui.close();
                self.zoom = Zoom::Scale(zoom_in(cur));
            }
            if ui.add_enabled(has_doc, egui::Button::new("Zoom out")).clicked() {
                ui.close();
                self.zoom = Zoom::Scale(zoom_out(cur));
            }
            if ui.add_enabled(has_doc, egui::Button::new("Fit width")).clicked() {
                ui.close();
                self.zoom = Zoom::FitWidth;
            }
            ui.separator();
            if ui.button(if self.dark { "Light mode" } else { "Dark mode" }).clicked() {
                ui.close();
                self.dark = !self.dark;
            }
        });

        ui.menu_button("Tools", |ui| {
            if ui.add_enabled(has_doc, egui::Button::new("Watermark…")).clicked() {
                ui.close();
                self.wm_open = true;
            }
            if ui.add_enabled(has_doc, egui::Button::new("Page numbers…")).clicked() {
                ui.close();
                self.pn_open = true;
            }
            if ui
                .add_enabled(has_doc, egui::Button::new("Strip metadata"))
                .on_hover_text("Remove the Info dictionary (title, author, producer…), XMP and app-private data")
                .clicked()
            {
                ui.close();
                self.strip_metadata_now();
            }
            ui.separator();
            if ui
                .add_enabled(self.has_form(), egui::Button::new("Flatten form"))
                .on_hover_text(
                    "Make the form's fields part of the page: what they show stays, and nobody can change it afterwards",
                )
                .clicked()
            {
                ui.close();
                self.flatten_form_now();
            }
        });

        ui.menu_button("Help", |ui| {
            if ui
                .button("Check for updates…")
                .on_hover_text("Opens the releases page in your browser. PDFAxe itself connects to nothing.")
                .clicked()
            {
                ui.close();
                self.shell.open_url(ctx, RELEASES_URL);
            }
            if ui.button("Report a problem…").clicked() {
                ui.close();
                self.shell.open_url(ctx, ISSUES_URL);
            }
            if ui.button("Source code…").clicked() {
                ui.close();
                self.shell.open_url(ctx, SOURCE_URL);
            }
            ui.separator();
            if ui.button("About PDFAxe").clicked() {
                ui.close();
                self.about_open = true;
            }
        });
    }

    pub(crate) fn toolbar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, pal: &theme::Palette) {
        if ui.add(theme::primary_button("Open…")).clicked() {
            self.open_dialog();
        }
        let can_save = self.open.as_ref().is_some_and(|o| !o.rows.is_empty());
        let save_tip = match &self.open {
            Some(o) if o.on_disk && o.protection == pdfaxe_core::Protection::None => {
                format!("Save over {} (Ctrl+S)", o.path.display())
            }
            Some(o) if o.protection != pdfaxe_core::Protection::None => {
                "Save an unprotected copy — the protected original stays untouched (Ctrl+S)".to_owned()
            }
            _ => "Save (Ctrl+S)".to_owned(),
        };
        if ui.add_enabled(can_save, egui::Button::new("Save")).on_hover_text(save_tip).clicked() {
            self.save();
        }

        let (undo, redo) = self.undo_redo_labels();
        let undo_tip = undo.as_deref().map_or("Nothing to undo".to_owned(), |l| format!("Undo {l} (Ctrl+Z)"));
        if ui.add_enabled(undo.is_some(), egui::Button::new("Undo")).on_hover_text(undo_tip).clicked() {
            self.undo();
        }
        let redo_tip = redo.as_deref().map_or("Nothing to redo".to_owned(), |l| format!("Redo {l} (Ctrl+Y)"));
        if ui.add_enabled(redo.is_some(), egui::Button::new("Redo")).on_hover_text(redo_tip).clicked() {
            self.redo();
        }

        if self.open.is_none() {
            return;
        }
        ui.separator();
        for (mode, idle, active, tip) in [
            (Mode::EditText, "Edit text", "Editing text", "Click text on the page to change it in place"),
            (Mode::Form, "Fill form", "Filling form", "Fill in the fields of a PDF form"),
            (Mode::Add, "Add / sign", "Adding", "Put text, a drawn signature or a picture on a page"),
            (Mode::Redact, "Redact", "Redacting", "Drag boxes over content, then burn it out of the file"),
        ] {
            let on = self.mode == mode;
            if ui.selectable_label(on, if on { active } else { idle }).on_hover_text(tip).clicked() {
                self.mode = if on { Mode::View } else { mode };
            }
        }

        ui.separator();
        let cur = match self.zoom {
            Zoom::FitWidth => self.last_fit_zoom,
            Zoom::Scale(z) => z,
        };
        if ui.small_button("−").on_hover_text("Zoom out (or Ctrl+scroll)").clicked() {
            self.zoom = Zoom::Scale(zoom_out(cur));
        }
        let zoom_label = match self.zoom {
            Zoom::FitWidth => format!("Fit · {:.0}%", cur * 100.0),
            Zoom::Scale(z) => format!("{:.0}%", z * 100.0),
        };
        if ui
            .selectable_label(self.zoom == Zoom::FitWidth, zoom_label)
            .on_hover_text("Click to fit the page to the window")
            .clicked()
        {
            self.zoom = Zoom::FitWidth;
        }
        if ui.small_button("+").on_hover_text("Zoom in (or Ctrl+scroll)").clicked() {
            self.zoom = Zoom::Scale(zoom_in(cur));
        }

        ui.separator();
        let resp = ui.add(
            egui::TextEdit::singleline(&mut self.search_query)
                .id(search_box_id())
                .desired_width(150.0)
                .hint_text("Find… (Ctrl+F)"),
        );
        if resp.lost_focus() && ctx.input(|i| i.key_pressed(egui::Key::Enter)) {
            self.run_search();
            self.jump_to_hit();
        }
        if !self.search_results.is_empty() {
            let n = self.search_results.len();
            if ui.small_button("◀").on_hover_text("Previous match").clicked() {
                self.search_pos = (self.search_pos + n - 1) % n;
                self.jump_to_hit();
            }
            ui.label(
                egui::RichText::new(format!("{}/{n}", self.search_pos + 1)).color(pal.text_weak).small(),
            );
            if ui.small_button("▶").on_hover_text("Next match").clicked() {
                self.search_pos = (self.search_pos + 1) % n;
                self.jump_to_hit();
            }
        }
    }
}
