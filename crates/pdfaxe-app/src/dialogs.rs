//! Modal dialogs, the page-export dialogs, and the recovery screen.

use std::path::PathBuf;

use anyhow::Context as _;
use eframe::egui;
use pdfaxe_core::render::{render_page_rgba_within, PATIENCE};
use pdfaxe_core::{assemble, parse_ranges, save, PageSel};

use super::history::Row;
use super::{guard, theme, PdfaxeApp, RELEASES_URL, SOURCE_URL};

/// A file that is waiting for its password.
pub struct PasswordPrompt {
    pub path: PathBuf,
    pub input: String,
    pub error: Option<String>,
    /// Put the keyboard focus in the password box on the next frame.
    pub focus: bool,
}

impl PasswordPrompt {
    pub fn new(path: PathBuf) -> Self {
        Self { path, input: String::new(), error: None, focus: true }
    }
}

fn file_name(path: &std::path::Path) -> String {
    path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "this PDF".to_owned())
}

fn file_stem(path: &std::path::Path) -> String {
    path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "pdfaxe".to_owned())
}

impl PdfaxeApp {
    /// Every dialog that can be up regardless of whether a document is open.
    pub(crate) fn modals(&mut self, ctx: &egui::Context, pal: &theme::Palette) {
        self.password_modal(ctx, pal);
        self.about_modal(ctx, pal);
        self.extract_dialog(ctx, pal);
        self.export_dialog(ctx, pal);
    }

    fn password_modal(&mut self, ctx: &egui::Context, pal: &theme::Palette) {
        let Some(prompt) = &mut self.pw_prompt else { return };
        let mut submit = false;
        let mut cancel = false;
        let response = egui::Modal::new(egui::Id::new("pdfaxe-password")).show(ctx, |ui| {
            ui.set_width(360.0);
            ui.heading("Password needed");
            ui.add_space(4.0);
            ui.label(format!("{} is password-protected.", file_name(&prompt.path)));
            ui.add_space(6.0);
            let field = ui.add(
                egui::TextEdit::singleline(&mut prompt.input)
                    .password(true)
                    .hint_text("Password")
                    .desired_width(f32::INFINITY),
            );
            if prompt.focus {
                field.request_focus();
                prompt.focus = false;
            }
            if field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                submit = true;
            }
            if let Some(err) = &prompt.error {
                ui.add_space(2.0);
                ui.label(egui::RichText::new(err).color(pal.error));
            }
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new(
                    "PDFAxe decrypts the file in memory only. The protected original is never \
                     changed; anything you save is an unprotected copy.",
                )
                .color(pal.text_weak)
                .small(),
            );
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.add(theme::primary_button("Unlock")).clicked() {
                    submit = true;
                }
                if ui.button("Cancel").clicked() {
                    cancel = true;
                }
            });
        });
        if response.should_close() {
            cancel = true;
        }
        if cancel {
            self.pw_prompt = None;
            self.status = "Cancelled — the file was not opened.".into();
        } else if submit {
            let (path, password) = (prompt.path.clone(), prompt.input.clone());
            self.open_path_with(path, Some(&password));
        }
    }

    fn about_modal(&mut self, ctx: &egui::Context, pal: &theme::Palette) {
        if !self.about_open {
            return;
        }
        let mut close = false;
        let mut url: Option<&'static str> = None;
        let icon = self.app_icon(ctx);
        let response = egui::Modal::new(egui::Id::new("pdfaxe-about")).show(ctx, |ui| {
            ui.set_width(420.0);
            if let Some(icon) = &icon {
                ui.add(egui::Image::new(icon).fit_to_exact_size(egui::vec2(72.0, 72.0)));
                ui.add_space(4.0);
            }
            ui.label(theme::wordmark(30.0, pal.text));
            ui.label(egui::RichText::new("Local, private PDF surgery.").color(pal.text_weak));
            ui.add_space(8.0);
            let built = guard::build_days().map(|d| {
                let (y, m, day) = guard::civil_from_days(d);
                format!(" · built {y:04}-{m:02}-{day:02}")
            });
            ui.label(format!("Version {}{}", env!("CARGO_PKG_VERSION"), built.unwrap_or_default()));
            ui.add_space(8.0);
            ui.label(
                "This app contains no network code. It cannot upload a file, report usage or \
                 look for updates. \"Check for updates\" asks your browser to open the releases \
                 page — PDFAxe itself connects to nothing.",
            );
            ui.add_space(8.0);
            ui.label(
                egui::RichText::new("Free software under AGPL-3.0-or-later · © 2026 LXB Studio LLC")
                    .color(pal.text_weak)
                    .small(),
            );
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if ui.button("Check for updates…").clicked() {
                    url = Some(RELEASES_URL);
                }
                if ui.button("Source code…").clicked() {
                    url = Some(SOURCE_URL);
                }
                if ui.add(theme::primary_button("Close")).clicked() {
                    close = true;
                }
            });
        });
        if let Some(url) = url {
            self.shell.open_url(ctx, url);
        }
        if close || response.should_close() {
            self.about_open = false;
        }
    }

    /// The rows a "1-3,5" expression picks out of the page list *as shown*
    /// (after any reordering and deleting), with their list positions.
    pub(crate) fn rows_for(&self, expr: &str) -> anyhow::Result<Vec<(u32, Row)>> {
        let open = self.open.as_ref().context("no document is open")?;
        let count = open.rows.len() as u32;
        anyhow::ensure!(count > 0, "every page is deleted");
        let positions: Vec<u32> =
            if expr.trim().is_empty() { (1..=count).collect() } else { parse_ranges(expr, count)? };
        Ok(positions.into_iter().map(|p| (p, open.rows[p as usize - 1].clone())).collect())
    }

    fn extract_dialog(&mut self, ctx: &egui::Context, pal: &theme::Palette) {
        if !self.extract_open {
            return;
        }
        let mut keep_open = true;
        let mut go = false;
        egui::Window::new("Extract pages")
            .open(&mut keep_open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label("Pages");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.extract_ranges).hint_text("all — or e.g. 1-3,5"),
                    );
                });
                ui.label(
                    egui::RichText::new(
                        "Positions in the page list as it is now. The open document is not changed.",
                    )
                    .color(pal.text_weak)
                    .small(),
                );
                ui.checkbox(&mut self.extract_single, "One file per page");
                ui.add_space(6.0);
                go = ui.add(theme::primary_button("Extract…")).clicked();
            });
        self.extract_open = keep_open;
        if go {
            match self.extract_pages() {
                Ok(Some(msg)) => {
                    self.status = msg;
                    self.extract_open = false;
                }
                Ok(None) => {}
                Err(e) => self.status = format!("Extract failed: {e:#}"),
            }
        }
    }

    /// `Ok(None)` when the user cancelled the file dialog.
    fn extract_pages(&mut self) -> anyhow::Result<Option<String>> {
        let picked = self.rows_for(&self.extract_ranges)?;
        let (stem, dir, doc) = {
            let open = self.open.as_ref().context("no document is open")?;
            let dir = if open.on_disk { open.path.parent().map(PathBuf::from) } else { None };
            (file_stem(&open.path), dir, open.doc.clone())
        };
        let sel = |row: &Row| PageSel::plain(row.src_page);
        if self.extract_single {
            let Some(folder) = self.shell.pick_folder() else { return Ok(None) };
            let digits = picked.iter().map(|(p, _)| p.to_string().len()).max().unwrap_or(1);
            for (pos, row) in &picked {
                let out = folder.join(format!("{stem}-page-{pos:0digits$}.pdf"));
                guard::catch("extracting a page", || {
                    let mut one = assemble(vec![(doc.clone(), vec![sel(row)])])?;
                    save(&mut one, &out)
                })?;
            }
            Ok(Some(format!(
                "Extracted {} page(s) as separate files into {}",
                picked.len(),
                folder.display()
            )))
        } else {
            let Some(out) = self.shell.pick_save_pdf(&format!("{stem}-pages.pdf"), dir.as_deref()) else {
                return Ok(None);
            };
            let sels: Vec<PageSel> = picked.iter().map(|(_, row)| sel(row)).collect();
            guard::catch("extracting pages", || {
                let mut part = assemble(vec![(doc, sels)])?;
                save(&mut part, &out)
            })?;
            Ok(Some(format!("Extracted {} page(s) to {}", picked.len(), out.display())))
        }
    }

    fn export_dialog(&mut self, ctx: &egui::Context, pal: &theme::Palette) {
        if !self.export_open {
            return;
        }
        let mut keep_open = true;
        let mut go = false;
        egui::Window::new("Export pages as images")
            .open(&mut keep_open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label("Pages");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.export_ranges).hint_text("all — or e.g. 1-3,5"),
                    );
                });
                ui.horizontal(|ui| {
                    ui.label("Resolution");
                    egui::ComboBox::from_id_salt("export_dpi")
                        .selected_text(format!("{} dpi", self.export_dpi as u32))
                        .show_ui(ui, |ui| {
                            for d in [72.0f32, 100.0, 150.0, 200.0, 300.0] {
                                ui.selectable_value(&mut self.export_dpi, d, format!("{} dpi", d as u32));
                            }
                        });
                });
                ui.label(
                    egui::RichText::new("One PNG per page, numbered by its position in the page list.")
                        .color(pal.text_weak)
                        .small(),
                );
                ui.add_space(6.0);
                go = ui.add(theme::primary_button("Export…")).clicked();
            });
        self.export_open = keep_open;
        if go {
            match self.export_images() {
                Ok(Some(msg)) => {
                    self.status = msg;
                    self.export_open = false;
                }
                Ok(None) => {}
                Err(e) => self.status = format!("Export failed: {e:#}"),
            }
        }
    }

    fn export_images(&mut self) -> anyhow::Result<Option<String>> {
        let picked = self.rows_for(&self.export_ranges)?;
        let (stem, bytes, widths) = {
            let open = self.open.as_ref().context("no document is open")?;
            let widths: Vec<f32> = picked
                .iter()
                .map(|(_, row)| open.page_points.get(&row.src_page).map_or(612.0, |s| s.0))
                .collect();
            (file_stem(&open.path), open.bytes.clone(), widths)
        };
        let Some(folder) = self.shell.pick_folder() else { return Ok(None) };
        let dpi = self.export_dpi;
        let digits = picked.iter().map(|(p, _)| p.to_string().len()).max().unwrap_or(1);
        guard::catch("exporting images", || {
            for ((pos, row), points) in picked.iter().zip(&widths) {
                let px = ((points * dpi / 72.0).round() as u32).clamp(32, 16_000);
                let png = render_page_rgba_within(&bytes, row.src_page, px, PATIENCE * 3)?.to_png()?;
                let out = folder.join(format!("{stem}-{pos:0digits$}.png"));
                std::fs::write(&out, png).with_context(|| format!("couldn't write {}", out.display()))?;
            }
            Ok(())
        })?;
        Ok(Some(format!("Exported {} page(s) as PNG into {}", picked.len(), folder.display())))
    }

    /// Shown instead of the normal window after a frame panicked. It draws
    /// nothing but labels and buttons, so whatever broke cannot break it
    /// again, and it can still save the document.
    pub(crate) fn recovery_screen(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let pal = theme::palette(self.dark);
        self.guard_close(&ctx);
        let what = self.fatal.clone().unwrap_or_default();
        let has_doc = self.open.as_ref().is_some_and(|o| !o.rows.is_empty());
        let mut save_copy = false;
        let mut resume = false;
        let mut quit = false;
        egui::CentralPanel::default().show(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(90.0);
                ui.label(theme::wordmark(30.0, pal.text));
                ui.add_space(12.0);
                ui.heading("PDFAxe hit an internal error");
                ui.add_space(6.0);
                ui.label(egui::RichText::new(what).color(pal.text_weak));
                ui.add_space(12.0);
                if has_doc {
                    ui.label("Your document is still in memory. Save a copy before doing anything else.");
                    ui.add_space(8.0);
                    save_copy = ui.add(theme::primary_button("Save a copy…")).clicked();
                    ui.add_space(4.0);
                }
                resume = ui.button("Try to continue").clicked();
                ui.add_space(4.0);
                quit = ui.button("Quit").clicked();
                ui.add_space(14.0);
                if !self.status.is_empty() {
                    ui.label(egui::RichText::new(self.status.clone()).color(pal.text));
                }
                if let Some(log) = guard::crash_log_path() {
                    ui.label(
                        egui::RichText::new(format!(
                            "Details were written to {} (this machine only — no document content).",
                            log.display()
                        ))
                        .color(pal.text_weak)
                        .small(),
                    );
                }
            });
        });
        if save_copy {
            self.save_recovery_copy();
        }
        if resume {
            self.fatal = None;
        }
        if quit {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    /// Write the in-memory document somewhere new. The normal save path runs
    /// first; if that is what broke, the raw document is written as it is.
    fn save_recovery_copy(&mut self) {
        let Some(open) = &self.open else { return };
        let suggested = format!("{}-recovered.pdf", file_stem(&open.path));
        let dir = if open.on_disk { open.path.parent().map(PathBuf::from) } else { None };
        let sels: Vec<PageSel> = open.rows.iter().map(|r| PageSel::plain(r.src_page)).collect();
        let doc = open.doc.clone();
        let Some(out) = self.shell.pick_save_pdf(&suggested, dir.as_deref()) else { return };
        let normal = guard::catch("saving a recovery copy", || {
            let mut built = assemble(vec![(doc.clone(), sels)])?;
            save(&mut built, &out)
        });
        let result = normal.or_else(|_| {
            guard::catch("saving the raw document", || {
                let mut raw = doc.clone();
                save(&mut raw, &out)
            })
        });
        self.status = match result {
            Ok(()) => format!("Saved a copy to {}", out.display()),
            Err(e) => format!("Couldn't save a copy: {e:#}"),
        };
    }
}
