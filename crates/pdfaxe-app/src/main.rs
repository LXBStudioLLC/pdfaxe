#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod chrome;
mod dialogs;
mod guard;
mod history;
mod marks;
mod pages;
mod shell;
#[cfg(test)]
mod tests;
mod theme;

use std::collections::{HashMap, HashSet};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use eframe::egui;
use pdfaxe_core::lopdf::Document;
use pdfaxe_core::render::{render_page_rgba_within, PATIENCE};
use pdfaxe_core::text::{text_runs, TextRun};
use pdfaxe_core::{
    assemble, images_to_pdf, info, open as open_pdf, open_error, page_views, save as save_pdf, OpenError,
    Opened, PageSel, PageView, Protection, RedactRect, StripReport,
};

use dialogs::PasswordPrompt;
use history::{Bytes, History, Restore, Row};
use shell::{NativeShell, Shell, Unburned, Unsaved};

pub(crate) const RELEASES_URL: &str = "https://github.com/LXBStudioLLC/pdfaxe/releases";
pub(crate) const ISSUES_URL: &str = "https://github.com/LXBStudioLLC/pdfaxe/issues";
pub(crate) const SOURCE_URL: &str = "https://github.com/LXBStudioLLC/pdfaxe";

const BASE_TITLE: &str = "PDFAxe — your files never leave this machine";
/// The window icon: the crossed axes, in the cut drawn for small sizes.
const WINDOW_ICON_PNG: &[u8] = include_bytes!("../../../assets/icon-48.png");
/// The full app icon, shown on the welcome screen and in About.
const APP_ICON_PNG: &[u8] = include_bytes!("../../../assets/icon-256.png");

/// Thumbnail raster width, pixels.
const THUMB_WIDTH: u32 = 150;
/// The main view re-rasterizes in steps of this many pixels as zoom/window
/// size change, so a resize drag doesn't re-render every frame.
const RENDER_STEP_PX: f32 = 300.0;
const MIN_RENDER_PX: u32 = 600;
const MAX_RENDER_PX: u32 = 3000;

fn main() -> eframe::Result {
    guard::install_crash_log();
    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([1250.0, 800.0])
        .with_min_inner_size([820.0, 520.0])
        .with_title(BASE_TITLE);
    if let Ok(icon) = eframe::icon_data::from_png_bytes(WINDOW_ICON_PNG) {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions { viewport, ..Default::default() };
    eframe::run_native(
        "PDFAxe",
        options,
        Box::new(|_cc| {
            let mut app = PdfaxeApp::new(Box::new(NativeShell));
            let args: Vec<String> = std::env::args().skip(1).collect();
            app.apply_args(&args);
            Ok(Box::new(app))
        }),
    )
}

struct SearchHit {
    page: u32,
    run: usize,
    preview: String,
}

pub(crate) fn search_box_id() -> egui::Id {
    egui::Id::new("pdfaxe-search")
}

/// What a click or drag on the page means.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Mode {
    View,
    EditText,
    /// Fill in the fields of a form.
    Form,
    /// Put text, a drawn signature, a picture or ink on a page.
    Add,
    Redact,
}

/// A box being dragged out: (src page, start, current) in display points.
type BoxDrag = (u32, (f32, f32), (f32, f32));

struct OpenDoc {
    /// Where the document lives — a real file when `on_disk`, otherwise a
    /// placeholder name for an unsaved build (images → PDF).
    path: PathBuf,
    on_disk: bool,
    /// How the file on disk was protected. The document in memory is always
    /// decrypted, and so is everything saved from it.
    protection: Protection,
    /// Serialized current state — feeds the renderer; replaced by every edit.
    bytes: Bytes,
    doc: Document,
    rows: Vec<Row>,
    selected: usize,
    /// Main-view texture per page, tagged with the pixel width it was rendered at.
    textures: HashMap<u32, (egui::TextureHandle, u32)>,
    thumbs: HashMap<u32, egui::TextureHandle>,
    /// Thumbnails the page list wants rendered (refilled every frame).
    thumb_wants: Vec<u32>,
    thumb_failed: HashSet<u32>,
    /// Display size (w, h) in points per source page — CropBox and /Rotate applied.
    page_points: HashMap<u32, (f32, f32)>,
    /// Display geometry per source page: maps between user space (text runs)
    /// and display space (mouse, redaction boxes).
    views: HashMap<u32, PageView>,
    render_errors: HashMap<u32, String>,
    runs_cache: HashMap<u32, Vec<TextRun>>,
    selected_run: Option<usize>,
    edit_buffer: String,
    /// Revision of the current state, and the revision that is on disk.
    /// They differ exactly when there is unsaved work.
    rev: u64,
    saved_rev: Option<u64>,
    history: History,
    /// Row the view should scroll to (set by thumbnail clicks, one frame).
    scroll_to: Option<usize>,
    /// Redaction boxes drawn but not burned: (src page, box in display
    /// points). They are marks on screen only — nothing is redacted yet.
    redact_boxes: Vec<(u32, RedactRect)>,
    /// In-progress box drag. The current point is tracked every frame so a
    /// release outside the window still commits the box where the pointer
    /// last was.
    redact_drag: Option<BoxDrag>,
    /// The document's form: its fields, and what is being typed into them.
    form: marks::FormUi,
}

impl OpenDoc {
    fn new(path: PathBuf, on_disk: bool, doc: Document, bytes: Vec<u8>, protection: Protection) -> Self {
        let pages = info(&doc).pages;
        let mut history = History::default();
        let rev = history.fresh_rev();
        let mut open = OpenDoc {
            path,
            on_disk,
            protection,
            bytes: Arc::new(bytes),
            doc,
            rows: (1..=pages).map(|p| Row { src_page: p }).collect(),
            selected: 0,
            textures: HashMap::new(),
            thumbs: HashMap::new(),
            thumb_wants: Vec::new(),
            thumb_failed: HashSet::new(),
            page_points: HashMap::new(),
            views: HashMap::new(),
            render_errors: HashMap::new(),
            runs_cache: HashMap::new(),
            selected_run: None,
            edit_buffer: String::new(),
            rev,
            // A document that was never written anywhere is unsaved work.
            saved_rev: on_disk.then_some(rev),
            history,
            scroll_to: None,
            redact_boxes: Vec::new(),
            redact_drag: None,
            form: marks::FormUi::default(),
        };
        // Display geometry up front so the scroll layout is stable before
        // any page has rendered.
        open.recompute_geometry();
        open
    }

    /// Is there work here that is not on disk?
    fn edited(&self) -> bool {
        self.saved_rev != Some(self.rev)
    }

    fn file_name(&self) -> String {
        self.path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "this PDF".into())
    }

    fn invalidate_page(&mut self, page: u32) {
        self.textures.remove(&page);
        self.thumbs.remove(&page);
        self.thumb_failed.remove(&page);
        self.render_errors.remove(&page);
        self.runs_cache.remove(&page);
    }

    /// Drop every cached raster/run — for operations that touch many pages.
    fn invalidate_all(&mut self) {
        self.textures.clear();
        self.thumbs.clear();
        self.thumb_failed.clear();
        self.render_errors.clear();
        self.runs_cache.clear();
    }

    /// Recompute per-page display geometry (after anything that can change
    /// a page's box or rotation).
    fn recompute_geometry(&mut self) {
        self.page_points.clear();
        self.views.clear();
        for (i, v) in page_views(&self.doc).into_iter().enumerate() {
            let p = i as u32 + 1;
            self.page_points.insert(p, v.display_size());
            self.views.insert(p, v);
        }
    }

    fn view(&self, page: u32) -> PageView {
        self.views.get(&page).copied().unwrap_or_else(|| {
            let (w, h) = self.page_points.get(&page).copied().unwrap_or((595.0, 842.0));
            PageView { x0: 0.0, y0: 0.0, w, h, rotate: 0 }
        })
    }

    /// The text runs of a page, read once and cached. A page whose text
    /// cannot be read has none, and the reason is returned the first time.
    fn ensure_runs(&mut self, page: u32) -> Option<String> {
        if self.runs_cache.contains_key(&page) {
            return None;
        }
        let doc = &self.doc;
        let (runs, problem) = match guard::catch("reading the page's text", || text_runs(doc, page)) {
            Ok(runs) => (runs, None),
            Err(e) => (Vec::new(), Some(format!("{e:#}"))),
        };
        self.runs_cache.insert(page, runs);
        problem
    }

    /// Change the document as one undoable step that either happens
    /// completely or not at all: if `f` fails, panics, or leaves a document
    /// that cannot be written out, the document is put back exactly as it
    /// was and the error is returned.
    fn edit_doc<T>(
        &mut self,
        label: &str,
        f: impl FnOnce(&mut Document) -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        self.edit_doc_if(label, f, |_| true)
    }

    /// [`OpenDoc::edit_doc`] for an operation that may find nothing to do:
    /// when `changed` says so, no undo step is recorded and the document
    /// does not count as edited.
    fn edit_doc_if<T>(
        &mut self,
        label: &str,
        f: impl FnOnce(&mut Document) -> anyhow::Result<T>,
        changed: impl FnOnce(&T) -> bool,
    ) -> anyhow::Result<T> {
        self.history.checkpoint(&self.doc, &self.bytes, &self.rows, self.rev, label);
        self.history.doc_changed();
        let doc = &mut self.doc;
        let outcome = guard::catch(label, || {
            let value = f(doc)?;
            if !changed(&value) {
                return Ok((value, None));
            }
            let mut bytes = Vec::new();
            doc.save_to(&mut bytes)
                .map_err(|e| anyhow::anyhow!("the result could not be written out ({e})"))?;
            Ok((value, Some(bytes)))
        });
        match outcome {
            Ok((value, Some(bytes))) => {
                self.bytes = Arc::new(bytes);
                self.rev = self.history.fresh_rev();
                self.history.commit();
                Ok(value)
            }
            Ok((value, None)) => {
                self.history.forget_last();
                Ok(value)
            }
            Err(e) => {
                if let Some(back) = self.history.rollback() {
                    if let Some((doc, bytes)) = back.doc {
                        self.doc = doc;
                        self.bytes = bytes;
                    }
                    self.rows = back.rows;
                    self.rev = back.rev;
                }
                Err(e)
            }
        }
    }

    /// Change the page list (order, removals) as one undoable step.
    fn edit_rows(&mut self, label: &str, f: impl FnOnce(&mut Vec<Row>)) {
        self.history.checkpoint(&self.doc, &self.bytes, &self.rows, self.rev, label);
        f(&mut self.rows);
        self.rev = self.history.fresh_rev();
        self.history.commit();
    }

    /// Put an earlier (or later) state back. Returns how many unburned
    /// redaction boxes had to be dropped because the pages under them are
    /// no longer the pages they were drawn on.
    fn put_back(&mut self, back: Restore) -> usize {
        let mut dropped = 0;
        if let Some((doc, bytes)) = back.doc {
            self.doc = doc;
            self.bytes = bytes;
            self.invalidate_all();
            self.recompute_geometry();
            dropped = self.redact_boxes.len();
            self.redact_boxes.clear();
        }
        self.rows = back.rows;
        self.rev = back.rev;
        let listed: HashSet<u32> = self.rows.iter().map(|r| r.src_page).collect();
        let before = self.redact_boxes.len();
        self.redact_boxes.retain(|(p, _)| listed.contains(p));
        dropped += before - self.redact_boxes.len();
        self.selected = self.selected.min(self.rows.len().saturating_sub(1));
        self.scroll_to = Some(self.selected);
        self.selected_run = None;
        self.edit_buffer.clear();
        self.redact_drag = None;
        dropped
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Zoom {
    /// Track the viewport width (the default).
    FitWidth,
    /// Fixed scale — 1.0 shows one PDF point per egui point.
    Scale(f32),
}

const ZOOM_LEVELS: [f32; 10] = [0.5, 0.67, 0.8, 1.0, 1.25, 1.5, 2.0, 2.5, 3.0, 4.0];

pub(crate) fn zoom_in(cur: f32) -> f32 {
    ZOOM_LEVELS.iter().copied().find(|&z| z > cur * 1.01).unwrap_or(4.0)
}

pub(crate) fn zoom_out(cur: f32) -> f32 {
    ZOOM_LEVELS.iter().rev().copied().find(|&z| z < cur * 0.99).unwrap_or(0.5)
}

fn describe_strip(rep: &StripReport) -> String {
    let mut parts = Vec::new();
    if rep.info {
        parts.push("Info dictionary".to_owned());
    }
    if rep.xmp {
        parts.push("XMP metadata".to_owned());
    }
    if rep.piece_info > 0 {
        parts.push(format!("{} app-private dict(s)", rep.piece_info));
    }
    if rep.page_metadata > 0 {
        parts.push(format!("{} page metadata stream(s)", rep.page_metadata));
    }
    parts.join(", ")
}

fn has_extension(path: &Path, wanted: &[&str]) -> bool {
    path.extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .is_some_and(|e| wanted.contains(&e.as_str()))
}

/// Render one page into a texture. A renderer panic is an error for this
/// page, like any other failure to draw it - and so is a page that takes
/// longer than anyone would wait: the window must never hang on one.
fn rasterize(
    ctx: &egui::Context,
    name: String,
    bytes: &Bytes,
    page: u32,
    width_px: u32,
) -> anyhow::Result<(egui::TextureHandle, (f32, f32))> {
    let r = guard::catch("rendering a page", || render_page_rgba_within(bytes, page, width_px, PATIENCE))?;
    let image = egui::ColorImage::from_rgba_premultiplied([r.width as usize, r.height as usize], &r.pixels);
    Ok((ctx.load_texture(name, image, egui::TextureOptions::LINEAR), (r.point_width, r.point_height)))
}

struct PdfaxeApp {
    /// File pickers, questions and the browser hand-off (scripted in tests).
    shell: Box<dyn Shell>,
    open: Option<OpenDoc>,
    status: String,
    dark: bool,
    theme_applied: Option<bool>,
    mode: Mode,
    zoom: Zoom,
    /// Effective scale of fit-width as of the last frame — the anchor when
    /// stepping from Fit to an explicit zoom level.
    last_fit_zoom: f32,
    /// Selection as of the last frame — the page list scrolls to follow changes.
    last_selected: Option<usize>,
    search_query: String,
    search_results: Vec<SearchHit>,
    search_pos: usize,
    /// Set after an edit so the search re-runs against the new text (runs
    /// and indices shift under reflow / re-wrap / redaction).
    search_dirty: bool,
    /// The user chose to close without saving; don't ask again.
    allow_close: bool,
    /// A frame panicked: what it said. The recovery screen is shown instead
    /// of the normal window until the user decides what to do.
    fatal: Option<String>,
    /// A file that is waiting for its password.
    pw_prompt: Option<PasswordPrompt>,
    about_open: bool,
    app_icon: Option<egui::TextureHandle>,
    /// The window title as last sent to the OS.
    title_shown: String,
    // Watermark dialog state.
    wm_open: bool,
    wm_text: String,
    wm_pages: String,
    wm_size: f32,
    wm_gray: f32,
    wm_alpha: f32,
    wm_angle: f32,
    // Page-numbers dialog state.
    pn_open: bool,
    pn_template: String,
    pn_size: f32,
    pn_gray: f32,
    // Redaction options.
    redact_dpi: f32,
    redact_strip_metadata: bool,
    redact_prune_bookmarks: bool,
    /// The Add panel: the text, signature and picture waiting to be placed.
    add: marks::AddUi,
    // Extract-pages dialog state.
    extract_open: bool,
    extract_ranges: String,
    extract_single: bool,
    // Export-as-images dialog state.
    export_open: bool,
    export_ranges: String,
    export_dpi: f32,
    /// Test hook: panic inside the next frame, as a broken widget would.
    #[cfg(test)]
    panic_next_frame: bool,
}

impl PdfaxeApp {
    fn new(shell: Box<dyn Shell>) -> Self {
        Self {
            shell,
            open: None,
            status: String::new(),
            dark: false,
            theme_applied: None,
            mode: Mode::View,
            zoom: Zoom::FitWidth,
            last_fit_zoom: 1.0,
            last_selected: None,
            search_query: String::new(),
            search_results: Vec::new(),
            search_pos: 0,
            search_dirty: false,
            allow_close: false,
            fatal: None,
            pw_prompt: None,
            about_open: false,
            app_icon: None,
            title_shown: BASE_TITLE.to_owned(),
            wm_open: false,
            wm_text: "CONFIDENTIAL".into(),
            wm_pages: String::new(),
            wm_size: 48.0,
            wm_gray: 0.6,
            wm_alpha: 0.35,
            wm_angle: 45.0,
            pn_open: false,
            pn_template: "{page} / {total}".into(),
            pn_size: 10.0,
            pn_gray: 0.35,
            redact_dpi: 200.0,
            redact_strip_metadata: true,
            redact_prune_bookmarks: true,
            add: marks::AddUi::default(),
            extract_open: false,
            extract_ranges: String::new(),
            extract_single: false,
            export_open: false,
            export_ranges: String::new(),
            export_dpi: 150.0,
            #[cfg(test)]
            panic_next_frame: false,
        }
    }

    /// Command-line flags: a file to open, and deep links into the UI
    /// (`--dark --edit --form --add --redact --watermark --page-numbers --page N --find TEXT`).
    fn apply_args(&mut self, args: &[String]) {
        let has = |flag: &str| args.iter().any(|a| a == flag);
        self.dark = has("--dark");
        if has("--edit") {
            self.mode = Mode::EditText;
        }
        if has("--form") {
            self.mode = Mode::Form;
        }
        if has("--add") {
            self.mode = Mode::Add;
        }
        if has("--redact") {
            self.mode = Mode::Redact;
        }
        self.wm_open = has("--watermark");
        self.pn_open = has("--page-numbers");

        let mut file: Option<PathBuf> = None;
        let mut page: Option<usize> = None;
        let mut find: Option<String> = None;
        let mut i = 0;
        while i < args.len() {
            match args[i].as_str() {
                "--page" => {
                    page = args.get(i + 1).and_then(|v| v.parse().ok());
                    i += 1;
                }
                "--find" => {
                    find = args.get(i + 1).cloned();
                    i += 1;
                }
                a if !a.starts_with("--") && file.is_none() => file = Some(PathBuf::from(a)),
                _ => {}
            }
            i += 1;
        }

        if let Some(path) = file {
            if has_extension(&path, &["png", "jpg", "jpeg"]) {
                self.open_images(&[path]);
            } else {
                self.open_path(path);
            }
        }
        if self.open.is_none() && self.pw_prompt.is_none() && (page.is_some() || find.is_some()) {
            let msg = "--page / --find ignored: no PDF was opened";
            eprintln!("pdfaxe: {msg}");
            if self.status.is_empty() {
                self.status = msg.to_owned();
            }
        }
        if let (Some(n), Some(open)) = (page, self.open.as_mut()) {
            let i = n.saturating_sub(1).min(open.rows.len().saturating_sub(1));
            open.selected = i;
            open.scroll_to = Some(i);
        }
        if let Some(q) = find
            && self.open.is_some()
        {
            self.search_query = q;
            self.run_search();
            self.jump_to_hit();
        }
    }

    fn install_doc(
        &mut self,
        path: PathBuf,
        on_disk: bool,
        doc: Document,
        bytes: Vec<u8>,
        protection: Protection,
    ) {
        self.open = Some(OpenDoc::new(path, on_disk, doc, bytes, protection));
        self.search_results.clear();
        self.search_pos = 0;
    }

    fn open_path(&mut self, path: PathBuf) {
        self.open_path_with(path, None);
    }

    /// Open a PDF, asking for its password if it needs one. The document
    /// that is open now stays open until the new one has actually loaded.
    pub(crate) fn open_path_with(&mut self, path: PathBuf, password: Option<&str>) {
        match guard::catch("opening the file", || open_pdf(&path, password)) {
            Ok(Opened { doc, protection, bytes }) => {
                self.pw_prompt = None;
                let note = match protection {
                    Protection::None => "",
                    Protection::Restricted => {
                        " — the file carries editing restrictions; copies saved from PDFAxe will not"
                    }
                    Protection::Password => {
                        " — unlocked in memory only; anything you save is an unprotected copy"
                    }
                };
                self.status = format!("Opened {} ({} pages){note}", path.display(), info(&doc).pages);
                self.install_doc(path, true, doc, bytes, protection);
            }
            Err(e) => match (open_error(&e).cloned(), &mut self.pw_prompt) {
                (Some(OpenError::PasswordRequired), _) => {
                    self.status = format!("{} is password-protected.", path.display());
                    self.pw_prompt = Some(PasswordPrompt::new(path));
                }
                (Some(reason @ (OpenError::WrongPassword | OpenError::NeedsOpenPassword)), Some(prompt)) => {
                    prompt.error = Some(match reason {
                        OpenError::WrongPassword => "That password does not open this file.".to_owned(),
                        _ => "That is the owner (permissions) password. This file needs the password that opens it."
                            .to_owned(),
                    });
                    prompt.input.clear();
                    prompt.focus = true;
                }
                _ => {
                    self.pw_prompt = None;
                    self.status = format!("Couldn't open {}: {e:#}", path.display());
                }
            },
        }
    }

    /// Case-insensitive search across every page's text runs.
    pub(crate) fn run_search(&mut self) {
        self.search_results.clear();
        self.search_pos = 0;
        let Some(open) = &mut self.open else { return };
        let q = self.search_query.trim().to_lowercase();
        if q.is_empty() {
            return;
        }
        for p in 1..=info(&open.doc).pages {
            open.ensure_runs(p);
            let Some(runs) = open.runs_cache.get(&p) else { continue };
            for (i, run) in runs.iter().enumerate() {
                if run.text.to_lowercase().contains(&q) {
                    let mut preview = run.text.trim().to_owned();
                    if preview.chars().count() > 48 {
                        preview = preview.chars().take(48).collect();
                        preview.push('…');
                    }
                    self.search_results.push(SearchHit { page: p, run: i, preview });
                }
            }
        }
        // Only pages still in the list can be jumped to.
        let listed: HashSet<u32> = open.rows.iter().map(|r| r.src_page).collect();
        self.search_results.retain(|hit| listed.contains(&hit.page));
        self.status = match self.search_results.len() {
            0 => format!("No matches for {:?}", self.search_query.trim()),
            n => format!("{n} match(es) for {:?}", self.search_query.trim()),
        };
    }

    /// Re-run the current search after the document changed, keeping the
    /// user's place in the result list where possible.
    fn rerun_search(&mut self) {
        if self.search_query.trim().is_empty() {
            self.search_results.clear();
            self.search_pos = 0;
            return;
        }
        let keep = self.search_pos;
        let old_status = std::mem::take(&mut self.status);
        self.run_search();
        self.status = old_status;
        self.search_pos = keep.min(self.search_results.len().saturating_sub(1));
    }

    /// Scroll to and highlight the current search hit.
    pub(crate) fn jump_to_hit(&mut self) {
        let Some(open) = &mut self.open else { return };
        let Some(hit) = self.search_results.get(self.search_pos) else { return };
        let Some(row) = open.rows.iter().position(|r| r.src_page == hit.page) else { return };
        open.selected = row;
        open.scroll_to = Some(row);
        open.selected_run = Some(hit.run);
        open.edit_buffer = open
            .runs_cache
            .get(&hit.page)
            .and_then(|r| r.get(hit.run))
            .map(|r| r.text.clone())
            .unwrap_or_default();
        self.status = format!(
            "Match {}/{} · page {} · {}",
            self.search_pos + 1,
            self.search_results.len(),
            row + 1,
            hit.preview
        );
    }

    /// Build a PDF from image files and open it, unsaved.
    fn open_images(&mut self, imgs: &[PathBuf]) {
        let built = guard::catch("building a PDF from images", || {
            let mut doc = images_to_pdf(imgs)?;
            let mut bytes = Vec::new();
            doc.save_to(&mut bytes)?;
            Ok((doc, bytes))
        });
        match built {
            Ok((doc, bytes)) => {
                self.status = format!(
                    "Built a {}-page PDF from {} image(s) — Save as… to keep it",
                    info(&doc).pages,
                    imgs.len()
                );
                self.install_doc(PathBuf::from("images.pdf"), false, doc, bytes, Protection::None);
            }
            Err(e) => self.status = format!("Couldn't build PDF from images: {e:#}"),
        }
    }

    /// Files handed to the app (dropped on the window): a PDF opens, and
    /// wins over images given alongside it; images alone become a new PDF.
    fn open_files(&mut self, files: &[PathBuf]) {
        let pdfs: Vec<&PathBuf> = files.iter().filter(|p| has_extension(p, &["pdf"])).collect();
        let imgs: Vec<PathBuf> =
            files.iter().filter(|p| has_extension(p, &["png", "jpg", "jpeg"])).cloned().collect();
        if let Some(first) = pdfs.first() {
            if !self.confirm_discard("opening another file") {
                return;
            }
            self.open_path((*first).clone());
            let ignored = pdfs.len() - 1 + imgs.len();
            if ignored > 0 {
                self.status = format!(
                    "{} — {ignored} other dropped file(s) ignored (one PDF at a time; drop images on their own to build a PDF)",
                    self.status
                );
            }
        } else if !imgs.is_empty() {
            if !self.confirm_discard("building a PDF from the images") {
                return;
            }
            self.open_images(&imgs);
        } else {
            self.status = "Dropped files weren't PDFs or PNG/JPEG images.".into();
        }
    }

    pub(crate) fn open_dialog(&mut self) {
        let Some(path) = self.shell.pick_pdf() else { return };
        if self.confirm_discard("opening another file") {
            self.open_path(path);
        }
    }

    /// File -> Add pages from another PDF: its pages join the end of the
    /// page list, as one undoable step.
    pub(crate) fn add_pages_dialog(&mut self) {
        if self.open.is_none() {
            return;
        }
        let Some(path) = self.shell.pick_pdf() else { return };
        self.commit_typing();
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let other = match guard::catch("opening the other PDF", || open_pdf(&path, None)) {
            Ok(other) => other,
            Err(e) => {
                self.status = match open_error(&e) {
                    Some(OpenError::PasswordRequired) => format!(
                        "{name} is password-protected. Open it on its own, save an unprotected copy, then add that."
                    ),
                    _ => format!("Couldn't add {name}: {e:#}"),
                };
                return;
            }
        };
        let Some(open) = &mut self.open else { return };
        let before = info(&open.doc).pages;
        let added = info(&other.doc).pages;
        let other_doc = other.doc;
        let joined = open.edit_doc("add pages", move |doc| {
            let all = |n: u32| (1..=n).map(PageSel::plain).collect::<Vec<_>>();
            *doc = assemble(vec![(doc.clone(), all(before)), (other_doc, all(added))])?;
            Ok(())
        });
        match joined {
            Ok(()) => {
                // The pages already here keep their numbers; the new ones follow.
                let first_new = open.rows.len();
                open.rows.extend((before + 1..=before + added).map(|p| Row { src_page: p }));
                open.invalidate_all();
                open.recompute_geometry();
                open.selected = first_new;
                open.scroll_to = Some(first_new);
                self.search_dirty = true;
                self.status = format!(
                    "Added {added} page(s) from {name} at the end — move them with Up and Down · Ctrl+Z takes it back"
                );
            }
            Err(e) => self.status = format!("Couldn't add {name} — nothing was changed: {e:#}"),
        }
    }

    pub(crate) fn close_document(&mut self) {
        if self.open.is_none() || !self.confirm_discard("closing it") {
            return;
        }
        self.open = None;
        self.search_results.clear();
        self.search_pos = 0;
        self.extract_open = false;
        self.export_open = false;
        self.status = "Closed.".into();
    }

    /// Before the open document is replaced or dropped: if it has unsaved
    /// work, ask. True means go ahead.
    fn confirm_discard(&mut self, doing: &str) -> bool {
        // What is typed into a form field is work too.
        self.commit_typing();
        let Some(open) = &self.open else { return true };
        if !open.edited() {
            return true;
        }
        let name = open.file_name();
        match self.shell.ask_unsaved(&name, doing) {
            Unsaved::Save => self.save() && !self.open.as_ref().is_some_and(|o| o.edited()),
            Unsaved::Discard => true,
            Unsaved::Cancel => false,
        }
    }

    /// Ask about unsaved work when the window is being closed.
    pub(crate) fn guard_close(&mut self, ctx: &egui::Context) {
        if !ctx.input(|i| i.viewport().close_requested()) || self.allow_close {
            return;
        }
        if self.confirm_discard("closing") {
            self.allow_close = true;
        } else {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        }
    }

    /// A box on screen is not a redaction. Before anything is written, make
    /// the user decide what happens to boxes that were never burned.
    fn settle_unburned(&mut self) -> bool {
        let boxes = self.open.as_ref().map_or(0, |o| o.redact_boxes.len());
        if boxes == 0 {
            return true;
        }
        match self.shell.ask_unburned(boxes) {
            Unburned::Burn => self.burn_redactions(),
            Unburned::SaveAsIs => true,
            Unburned::Cancel => {
                self.status = "Save cancelled — the redaction boxes are still not burned.".into();
                false
            }
        }
    }

    /// Assemble the current state (page order, removals, every edit) and
    /// write it to `out`, then show exactly what was written.
    fn write_document(&mut self, out: PathBuf) -> bool {
        let Some(open) = &self.open else { return false };
        if open.rows.is_empty() {
            self.status = "All pages are deleted — nothing to save.".into();
            return false;
        }
        let sels: Vec<PageSel> = open.rows.iter().map(|r| PageSel::plain(r.src_page)).collect();
        let doc = open.doc.clone();
        let written = guard::catch("saving", || {
            let mut built = assemble(vec![(doc, sels)])?;
            save_pdf(&mut built, &out)?;
            Ok(info(&built).pages)
        });
        let pages = match written {
            Ok(pages) => pages,
            Err(e) => {
                self.status = format!("Save failed — the file on disk was not touched: {e:#}");
                return false;
            }
        };
        self.status = match guard::catch("re-reading the saved file", || open_pdf(&out, None)) {
            Ok(saved) => {
                self.adopt_saved(out.clone(), saved);
                format!("Saved {} ({pages} pages)", out.display())
            }
            Err(e) => {
                // Written fine but unreadable back: keep working on the
                // in-memory state, which is what the file holds.
                if let Some(o) = &mut self.open {
                    o.saved_rev = Some(o.rev);
                    o.path = out.clone();
                    o.on_disk = true;
                    o.protection = Protection::None;
                }
                format!("Saved {} but couldn't re-open it: {e:#}", out.display())
            }
        };
        let unburned = self.open.as_ref().map_or(0, |o| o.redact_boxes.len());
        if unburned > 0 {
            self.status.push_str(&format!(
                " — NOT redacted: {unburned} box(es) are still unburned, and the saved file contains what they cover"
            ));
        }
        self.rerun_search();
        true
    }

    /// Switch the view to the file that was just written. Undo history and
    /// unburned redaction boxes come along.
    fn adopt_saved(&mut self, out: PathBuf, saved: Opened) {
        let Some(old) = self.open.take() else { return };
        // Source page of the old document -> its page number in the saved file.
        let new_page: HashMap<u32, u32> =
            old.rows.iter().enumerate().map(|(i, r)| (r.src_page, i as u32 + 1)).collect();
        let mut open = OpenDoc::new(out, true, saved.doc, saved.bytes, saved.protection);
        open.history = old.history;
        open.history.doc_changed();
        open.rev = old.rev;
        open.saved_rev = Some(old.rev);
        open.selected = old.selected.min(open.rows.len().saturating_sub(1));
        open.scroll_to = Some(open.selected);
        open.redact_boxes =
            old.redact_boxes.into_iter().filter_map(|(p, r)| new_page.get(&p).map(|&n| (n, r))).collect();
        self.open = Some(open);
    }

    pub(crate) fn save_as(&mut self) -> bool {
        self.commit_typing();
        if !self.settle_unburned() {
            return false;
        }
        let Some(open) = &self.open else { return false };
        let stem = open.path.file_stem().map(|s| s.to_string_lossy().into_owned());
        let suggested = match (&stem, open.on_disk, open.protection) {
            (Some(stem), true, Protection::None) => format!("{stem}.pdf"),
            // Never offer the protected original's own name: the copy is not protected.
            (Some(stem), true, _) => format!("{stem}-unprotected.pdf"),
            _ => "pdfaxe-output.pdf".to_owned(),
        };
        let dir = if open.on_disk { open.path.parent().map(PathBuf::from) } else { None };
        let Some(out) = self.shell.pick_save_pdf(&suggested, dir.as_deref()) else { return false };
        self.write_document(out)
    }

    /// Save (Ctrl+S): overwrite the opened file in place. A document that
    /// isn't on disk yet, or whose file is protected, goes through Save as…
    /// instead — a protected original is never silently replaced by an
    /// unprotected copy.
    pub(crate) fn save(&mut self) -> bool {
        self.commit_typing();
        match &self.open {
            Some(open) if open.on_disk && open.protection == Protection::None => {
                if !self.settle_unburned() {
                    return false;
                }
                let Some(path) = self.open.as_ref().map(|o| o.path.clone()) else { return false };
                self.write_document(path)
            }
            Some(_) => self.save_as(),
            None => false,
        }
    }

    pub(crate) fn undo_redo_labels(&self) -> (Option<String>, Option<String>) {
        match &self.open {
            Some(o) => (o.history.undo_label().map(str::to_owned), o.history.redo_label().map(str::to_owned)),
            None => (None, None),
        }
    }

    pub(crate) fn undo(&mut self) {
        let Some(open) = &mut self.open else { return };
        let Some(back) = open.history.undo(&open.doc, &open.bytes, &open.rows, open.rev) else { return };
        let label = back.label.clone();
        let dropped = open.put_back(back);
        self.after_time_travel(format!("Undid {label}"), dropped);
    }

    pub(crate) fn redo(&mut self) {
        let Some(open) = &mut self.open else { return };
        let Some(forward) = open.history.redo(&open.doc, &open.bytes, &open.rows, open.rev) else { return };
        let label = forward.label.clone();
        let dropped = open.put_back(forward);
        self.after_time_travel(format!("Redid {label}"), dropped);
    }

    fn after_time_travel(&mut self, mut msg: String, dropped_boxes: usize) {
        if dropped_boxes > 0 {
            msg.push_str(&format!(
                " — {dropped_boxes} unburned redaction box(es) were cleared; draw them again"
            ));
        }
        self.status = msg;
        self.search_dirty = true;
    }

    fn sync_title(&mut self, ctx: &egui::Context) {
        let title = match &self.open {
            Some(o) => format!("{}{} — PDFAxe", o.file_name(), if o.edited() { " •" } else { "" }),
            None => BASE_TITLE.to_owned(),
        };
        if title != self.title_shown {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.title_shown = title;
        }
    }

    pub(crate) fn app_icon(&mut self, ctx: &egui::Context) -> Option<egui::TextureHandle> {
        if self.app_icon.is_none() {
            let icon = eframe::icon_data::from_png_bytes(APP_ICON_PNG).ok()?;
            let image = egui::ColorImage::from_rgba_unmultiplied(
                [icon.width as usize, icon.height as usize],
                &icon.rgba,
            );
            self.app_icon = Some(ctx.load_texture("pdfaxe-icon", image, egui::TextureOptions::LINEAR));
        }
        self.app_icon.clone()
    }

    fn shortcuts(&mut self, ctx: &egui::Context) {
        if self.pw_prompt.is_some() || self.about_open {
            return;
        }
        let ctrl = egui::Modifiers::CTRL;
        let ctrl_shift = egui::Modifiers::CTRL | egui::Modifiers::SHIFT;
        let pressed = |m: egui::Modifiers, k: egui::Key| ctx.input_mut(|i| i.consume_key(m, k));

        if pressed(ctrl, egui::Key::O) {
            self.open_dialog();
        }
        // The more specific chord first: Ctrl+S also matches Ctrl+Shift+S.
        if pressed(ctrl_shift, egui::Key::S) {
            self.save_as();
        } else if pressed(ctrl, egui::Key::S) {
            self.save();
        }
        if pressed(ctrl, egui::Key::F) {
            ctx.memory_mut(|m| m.request_focus(search_box_id()));
        }
        // In a text box, Ctrl+Z belongs to the text box.
        if !ctx.text_edit_focused() {
            if pressed(ctrl_shift, egui::Key::Z) || pressed(ctrl, egui::Key::Y) {
                self.redo();
            } else if pressed(ctrl, egui::Key::Z) {
                self.undo();
            }
        }

        // Keyboard page navigation (when nothing else wants the keys).
        if !ctx.egui_wants_keyboard_input()
            && let Some(open) = &mut self.open
            && !open.rows.is_empty()
        {
            let (pgdn, pgup, home, end) = ctx.input(|i| {
                (
                    i.key_pressed(egui::Key::PageDown),
                    i.key_pressed(egui::Key::PageUp),
                    i.key_pressed(egui::Key::Home),
                    i.key_pressed(egui::Key::End),
                )
            });
            let last = open.rows.len() - 1;
            let target = if pgdn {
                Some((open.selected + 1).min(last))
            } else if pgup {
                Some(open.selected.saturating_sub(1))
            } else if home {
                Some(0)
            } else if end {
                Some(last)
            } else {
                None
            };
            if let Some(t) = target {
                open.selected = t;
                open.scroll_to = Some(t);
            }
        }
    }

    /// One frame of the normal window.
    fn frame(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        if self.theme_applied != Some(self.dark) {
            theme::apply(&ctx, self.dark);
            self.theme_applied = Some(self.dark);
        }
        let pal = theme::palette(self.dark);

        self.guard_close(&ctx);
        #[cfg(test)]
        if std::mem::take(&mut self.panic_next_frame) {
            panic!("simulated widget failure");
        }
        if self.search_dirty {
            self.search_dirty = false;
            self.rerun_search();
        }

        let dropped: Vec<PathBuf> =
            ctx.input(|i| i.raw.dropped_files.iter().filter_map(|f| f.path.clone()).collect());
        if !dropped.is_empty() {
            self.open_files(&dropped);
        }
        self.shortcuts(&ctx);
        if let Some(open) = &mut self.open {
            open.form.refresh(&open.doc, open.rev);
        }

        let card_frame = egui::Frame::new().fill(pal.card_bg).inner_margin(egui::Margin::symmetric(12, 8));

        egui::Panel::top("top").resizable(false).frame(card_frame).show(ui, |ui| {
            egui::MenuBar::new().ui(ui, |ui| {
                ui.label(theme::wordmark(20.0, pal.text));
                ui.add_space(8.0);
                self.menus(ui, &ctx);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        egui::RichText::new("local-only · no uploads · free forever").color(pal.text_weak),
                    );
                });
            });
            ui.add_space(4.0);
            ui.horizontal(|ui| self.toolbar(ui, &ctx, &pal));
        });

        egui::Panel::bottom("status").resizable(false).frame(card_frame).show(ui, |ui| {
            ui.horizontal(|ui| {
                let text = if self.status.is_empty() {
                    "Drop a PDF anywhere, or click Open…".to_owned()
                } else {
                    self.status.clone()
                };
                ui.label(egui::RichText::new(text).color(pal.text_weak).small());
                if let Some(age) = guard::build_age_days().filter(|&d| d > guard::STALE_AFTER_DAYS) {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            egui::RichText::new(format!(
                                "This build is {} months old — Help → Check for updates",
                                age / 30
                            ))
                            .color(pal.text_weak)
                            .small(),
                        );
                    });
                }
            });
        });

        self.modals(&ctx, &pal);

        if self.open.is_none() {
            self.welcome(ui, &ctx, &pal);
            self.sync_title(&ctx);
            return;
        }

        self.stamp_dialogs(&ctx, &pal);
        self.render_thumbnails(&ctx);
        self.page_list(ui, &ctx, &pal, card_frame);

        if self.open.as_ref().is_some_and(|o| o.rows.is_empty()) {
            egui::CentralPanel::default().show(ui, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(120.0);
                    ui.label(egui::RichText::new("Every page is deleted.").color(pal.text_weak));
                    ui.add_space(6.0);
                    if ui.button("Undo").clicked() {
                        self.undo();
                    }
                });
            });
        } else {
            match self.mode {
                Mode::EditText => self.editor_panel(ui, &pal, card_frame),
                Mode::Form => self.form_panel(ui, &pal, card_frame),
                Mode::Add => self.add_panel(ui, &pal, card_frame),
                Mode::Redact => self.redact_panel(ui, &pal, card_frame),
                Mode::View => {}
            }
            self.page_view(ui, &ctx, &pal);
        }

        self.last_selected = self.open.as_ref().map(|o| o.selected);
        self.sync_title(&ctx);
    }

    fn welcome(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, pal: &theme::Palette) {
        let icon = self.app_icon(ctx);
        let mut open_clicked = false;
        egui::CentralPanel::default().show(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(90.0);
                if let Some(icon) = &icon {
                    ui.add(egui::Image::new(icon).fit_to_exact_size(egui::vec2(112.0, 112.0)));
                    ui.add_space(10.0);
                }
                ui.label(theme::wordmark(34.0, pal.text));
                ui.add_space(10.0);
                ui.heading("The PDF app that doesn't upload your files");
                ui.label(
                    egui::RichText::new("No accounts. No cloud. No watermarks. Free forever — in writing.")
                        .color(pal.text_weak),
                );
                ui.add_space(16.0);
                open_clicked = ui.add(theme::primary_button("Open a PDF…")).clicked();
                ui.add_space(8.0);
                ui.label(
                    egui::RichText::new("…or drop a PDF anywhere. Drop images to build a PDF from them.")
                        .color(pal.text_weak)
                        .small(),
                );
            });
        });
        if open_clicked {
            self.open_dialog();
        }
    }
}

impl eframe::App for PdfaxeApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if self.fatal.is_some() {
            self.recovery_screen(ui);
            return;
        }
        // Last line of defence: whatever breaks while drawing a frame must
        // not take the window — and the unsaved document in it — down.
        if let Err(payload) = catch_unwind(AssertUnwindSafe(|| self.frame(ui))) {
            self.fatal = Some(guard::panic_text(payload.as_ref()));
            ui.ctx().request_repaint();
        }
    }

    /// What shows through the one-pixel seams between panels: a hairline in
    /// the theme's own border colour, not the toolkit's dark default.
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        theme::palette(self.dark).border.to_normalized_gamma_f32()
    }
}
