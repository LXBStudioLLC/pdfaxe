//! Headless tests that drive the real window: the same `PdfaxeApp`, the same
//! widgets and real PDFs — with simulated mouse and keyboard instead of a
//! person, and scripted answers instead of operating-system dialogs.
//!
//! These cover the flows where a wrong branch costs someone their work or
//! their privacy: save, close, opening over unsaved edits, redaction, text
//! editing on rotated and cropped pages, locked files, and recovery.

use std::path::{Path, PathBuf};

use eframe::egui;
use egui::accesskit::Role;
use egui_kittest::kittest::Queryable;
use egui_kittest::Harness;
use pdfaxe_core::lopdf::{Document, Object};
use pdfaxe_core::render::{render_page_png, render_page_rgba};
use pdfaxe_core::text::{text_runs, TextRun};
use pdfaxe_core::{
    extract_text, form_fields, info, load, open as open_pdf, page_views, rotate_pages, save as save_pdf,
    Protection,
};

use super::shell::scripted::ScriptedShell;
use super::shell::{Unburned, Unsaved};
use super::{Mode, OpenDoc, PdfaxeApp, RELEASES_URL};

type Window = Harness<'static, PdfaxeApp>;

/// Ctrl as Windows reports it: both `ctrl` and `command` are set.
const CTRL: egui::Modifiers =
    egui::Modifiers { alt: false, ctrl: true, shift: false, mac_cmd: false, command: true };
const CTRL_SHIFT: egui::Modifiers =
    egui::Modifiers { alt: false, ctrl: true, shift: true, mac_cmd: false, command: true };

const SECRET: &str = "SECRET-CODE-42";

fn fixture_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures").join(name)
}

/// A private folder per test, removed afterwards. Tests never write into
/// the fixtures.
struct Sandbox(PathBuf);

impl Sandbox {
    fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("pdfaxe-gui-{}-{test}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Sandbox(dir)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn copy(&self, fixture: &str) -> PathBuf {
        let to = self.path(fixture);
        std::fs::copy(fixture_path(fixture), &to).unwrap();
        to
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn arg(path: &Path) -> &str {
    path.to_str().unwrap()
}

/// Start the app as `main` does, with scripted dialogs, and let it settle.
fn launch(shell: &ScriptedShell, args: &[&str]) -> Window {
    launch_sized(shell, args, egui::vec2(1250.0, 800.0))
}

fn launch_sized(shell: &ScriptedShell, args: &[&str], size: egui::Vec2) -> Window {
    let shell = shell.clone();
    let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
    let builder = Harness::builder().with_size(size).with_max_steps(600);
    // Screenshots need a real renderer; everything else runs without one.
    #[cfg(pdfaxe_shots)]
    let builder = builder.wgpu();
    let mut window = builder.build_eframe(move |_cc| {
        let mut app = PdfaxeApp::new(Box::new(shell));
        app.apply_args(&args);
        app
    });
    window.run();
    window
}

fn doc(w: &Window) -> &OpenDoc {
    w.state().open.as_ref().expect("a document is open")
}

fn log(shell: &ScriptedShell) -> Vec<String> {
    shell.0.borrow().log.clone()
}

/// Click the one widget with this label, with the mouse.
fn click(w: &mut Window, label: &str) {
    w.get_by_label(label).click();
    w.run();
}

/// Click the n-th widget with this label (page-list buttons repeat per page).
fn click_nth(w: &mut Window, label: &str, n: usize) {
    w.get_all_by_label(label).nth(n).unwrap_or_else(|| panic!("no {label} #{n}")).click_accesskit();
    w.run();
}

/// Open a menu and pick an item. Items that show a shortcut carry it in
/// their accessible name, so the item is matched by the start of its label.
fn menu(w: &mut Window, menu: &str, item: &str) {
    click(w, menu);
    w.get_by(|n| {
        n.role() == Role::Button && n.label().is_some_and(|l| l == item || l.starts_with(&format!("{item} ")))
    })
    .click();
    w.run();
}

fn press(w: &mut Window, modifiers: egui::Modifiers, key: egui::Key) {
    w.key_press_modifiers(modifiers, key);
    w.run();
}

/// Ask the window to close, as the title-bar X does. True if the app refused.
fn request_close(w: &mut Window) -> bool {
    w.input_mut()
        .viewports
        .entry(egui::ViewportId::ROOT)
        .or_default()
        .events
        .push(egui::ViewportEvent::Close);
    w.step();
    w.output()
        .viewport_output
        .get(&egui::ViewportId::ROOT)
        .is_some_and(|v| v.commands.iter().any(|c| matches!(c, egui::ViewportCommand::CancelClose)))
}

/// Where the n-th page of the list is drawn on screen.
fn page_rect(w: &Window, list_pos: usize) -> egui::Rect {
    let label = format!("Page {list_pos} content");
    w.get_by_label(&label).rect()
}

/// Bring a page of the list to the top of the view.
fn show_page(w: &mut Window, list_pos: usize) {
    let open = w.state_mut().open.as_mut().unwrap();
    open.selected = list_pos - 1;
    open.scroll_to = Some(list_pos - 1);
    w.run();
}

/// A text run's box in display points (origin bottom-left of the page as shown).
fn run_display_box(open: &OpenDoc, src_page: u32, run: &TextRun) -> (f32, f32, f32, f32) {
    let size = run.display_size.max(1.0);
    let width = run.width.unwrap_or(run.text.chars().count() as f32 * size * 0.55).max(12.0);
    open.view(src_page).rect_to_display(run.x, run.y - size * 0.25, width, size * 1.3)
}

/// The same box on screen.
fn run_screen_rect(w: &Window, list_pos: usize, run: &TextRun) -> egui::Rect {
    let open = doc(w);
    let src = open.rows[list_pos - 1].src_page;
    let (pw, ph) = open.page_points[&src];
    let (dx, dy, dw, dh) = run_display_box(open, src, run);
    let page = page_rect(w, list_pos);
    let s = page.width() / pw;
    egui::Rect::from_min_size(
        egui::pos2(page.min.x + dx * s, page.min.y + (ph - dy - dh) * s),
        egui::vec2(dw * s, dh * s),
    )
}

fn secret_run(document: &Document, page: u32) -> (usize, TextRun) {
    let runs = text_runs(document, page).unwrap();
    let i = runs.iter().position(|r| r.text.contains(SECRET)).expect("the page has the secret line");
    (i, runs[i].clone())
}

fn drag(w: &mut Window, from: egui::Pos2, to: egui::Pos2) {
    w.hover_at(from);
    w.drag_at(from);
    w.hover_at(from.lerp(to, 0.5));
    w.hover_at(to);
    w.drop_at(to);
    w.run();
}

fn click_at(w: &mut Window, pos: egui::Pos2) {
    w.hover_at(pos);
    w.drag_at(pos);
    w.drop_at(pos);
    w.run();
}

/// Is the rendered page mostly `want` (r, g, b predicate) inside this
/// display-space box? Sampled on a grid, independent of the app's own maths.
fn share_of_pixels(
    bytes: &[u8],
    page: u32,
    display_box: (f32, f32, f32, f32),
    want: impl Fn(u8, u8, u8) -> bool,
) -> f32 {
    let r = render_page_rgba(bytes, page, 900).unwrap();
    let scale = r.width as f32 / r.point_width;
    let (dx, dy, dw, dh) = display_box;
    let (mut hits, mut total) = (0u32, 0u32);
    for iy in 1..10 {
        for ix in 1..40 {
            let x = ((dx + dw * ix as f32 / 40.0) * scale) as usize;
            let y = ((r.point_height - (dy + dh * iy as f32 / 10.0)) * scale) as usize;
            if x >= r.width as usize || y >= r.height as usize {
                continue;
            }
            let at = (y * r.width as usize + x) * 4;
            total += 1;
            if want(r.pixels[at], r.pixels[at + 1], r.pixels[at + 2]) {
                hits += 1;
            }
        }
    }
    hits as f32 / total.max(1) as f32
}

fn is_black(r: u8, g: u8, b: u8) -> bool {
    r < 24 && g < 24 && b < 24
}

fn is_red(r: u8, g: u8, b: u8) -> bool {
    r > 150 && g < 90 && b < 90
}

// ---------------------------------------------------------------- start-up

#[test]
fn the_embedded_icons_are_valid_images() {
    for png in [super::WINDOW_ICON_PNG, super::APP_ICON_PNG] {
        let icon = eframe::icon_data::from_png_bytes(png).expect("embedded icon decodes");
        assert_eq!(icon.rgba.len(), (icon.width * icon.height * 4) as usize);
    }
}

#[test]
fn the_welcome_screen_opens_a_file_through_the_picker() {
    let sb = Sandbox::new("welcome");
    let file = sb.copy("sample-a.pdf");
    let shell = ScriptedShell::default();
    let mut w = launch(&shell, &[]);
    assert!(w.state().open.is_none());
    assert_eq!(w.state().title_shown, super::BASE_TITLE);

    click(&mut w, "Open a PDF…");
    assert!(w.state().open.is_none(), "cancelling the picker opens nothing");

    shell.0.borrow_mut().open.push_back(file);
    click(&mut w, "Open a PDF…");
    assert_eq!(doc(&w).rows.len(), 5);
    assert_eq!(w.state().title_shown, "sample-a.pdf — PDFAxe");
    assert!(!doc(&w).edited());
}

#[test]
fn deep_link_flags_work_in_any_order() {
    let sb = Sandbox::new("flags");
    let file = sb.copy("sample-a.pdf");
    let w = launch(&ScriptedShell::default(), &["--page", "3", "--edit", arg(&file)]);
    assert_eq!(doc(&w).selected, 2);
    assert_eq!(w.state().mode, Mode::EditText);

    let w = launch(&ScriptedShell::default(), &[arg(&file), "--find", "secret-code", "--dark"]);
    assert_eq!(w.state().search_results.len(), 5, "one hit per page, case-insensitive");
    assert!(w.state().dark);

    let w = launch(&ScriptedShell::default(), &["--page", "2"]);
    assert!(w.state().open.is_none());
    assert!(w.state().status.contains("ignored"), "{}", w.state().status);
}

#[test]
fn a_file_that_is_not_a_pdf_is_reported_not_opened() {
    let sb = Sandbox::new("garbage");
    let bad = sb.path("notes.pdf");
    std::fs::write(&bad, b"this is not a pdf at all").unwrap();
    let w = launch(&ScriptedShell::default(), &[arg(&bad)]);
    assert!(w.state().open.is_none());
    assert!(w.state().status.starts_with("Couldn't open"), "{}", w.state().status);
}

// ------------------------------------------------------------ save & close

#[test]
fn save_overwrites_the_file_and_clears_the_edited_mark() {
    let sb = Sandbox::new("save");
    let file = sb.copy("sample-a.pdf");
    let shell = ScriptedShell::default();
    let mut w = launch(&shell, &[arg(&file)]);

    w.get_all_by_label("Delete").next().unwrap().click();
    w.run();
    assert_eq!(doc(&w).rows.len(), 4);
    assert!(doc(&w).edited());
    assert_eq!(w.state().title_shown, "sample-a.pdf • — PDFAxe");
    assert_eq!(info(&load(&file).unwrap()).pages, 5, "nothing reaches the disk before Save");

    click(&mut w, "Save");
    assert!(!doc(&w).edited());
    assert_eq!(w.state().title_shown, "sample-a.pdf — PDFAxe");
    let saved = load(&file).unwrap();
    assert_eq!(info(&saved).pages, 4);
    assert!(extract_text(&saved, 1).unwrap().contains("page 2 of 5"), "the first page was the one removed");
    assert_eq!(doc(&w).rows.len(), 4);

    // Ctrl+S after a rotation.
    w.get_all_by_label("Rotate").next().unwrap().click();
    w.run();
    assert!(doc(&w).edited());
    press(&mut w, CTRL, egui::Key::S);
    assert!(!doc(&w).edited());
    assert_eq!(page_views(&load(&file).unwrap())[0].rotate, 90);

    assert!(log(&shell).is_empty(), "saving an ordinary file in place asks nothing: {:?}", log(&shell));
}

#[test]
fn save_as_writes_a_new_file_and_follows_it() {
    let sb = Sandbox::new("saveas");
    let file = sb.copy("sample-a.pdf");
    let original = std::fs::read(&file).unwrap();
    let copy = sb.path("copy.pdf");
    let shell = ScriptedShell::default();
    let mut w = launch(&shell, &[arg(&file)]);
    click_nth(&mut w, "Delete", 4);

    // Cancelled picker: nothing happens.
    press(&mut w, CTRL_SHIFT, egui::Key::S);
    assert!(doc(&w).edited());
    assert_eq!(doc(&w).path, file);

    shell.0.borrow_mut().save.push_back(copy.clone());
    menu(&mut w, "File", "Save as…");
    assert_eq!(doc(&w).path, copy);
    assert!(!doc(&w).edited());
    assert_eq!(info(&load(&copy).unwrap()).pages, 4);
    assert_eq!(std::fs::read(&file).unwrap(), original, "Save as leaves the original alone");
    assert_eq!(w.state().title_shown, "copy.pdf — PDFAxe");
    assert_eq!(log(&shell), ["pick_save_pdf(sample-a.pdf)", "pick_save_pdf(sample-a.pdf)"]);
}

#[test]
fn closing_with_unsaved_work_asks_first() {
    let sb = Sandbox::new("close");
    let file = sb.copy("sample-a.pdf");
    let shell = ScriptedShell::default();

    // Nothing changed: closes without a question.
    let mut w = launch(&shell, &[arg(&file)]);
    assert!(!request_close(&mut w));
    assert!(log(&shell).is_empty());

    // Changed, answer Cancel: stays open, work intact.
    let mut w = launch(&shell, &[arg(&file)]);
    click_nth(&mut w, "Delete", 0);
    shell.0.borrow_mut().unsaved.push_back(Unsaved::Cancel);
    assert!(request_close(&mut w), "Cancel must stop the window closing");
    assert!(doc(&w).edited());
    assert_eq!(doc(&w).rows.len(), 4);

    // Answer "don't save": closes, disk untouched.
    shell.0.borrow_mut().unsaved.push_back(Unsaved::Discard);
    assert!(!request_close(&mut w));
    assert_eq!(info(&load(&file).unwrap()).pages, 5);

    // Answer Save: writes, then closes.
    let mut w = launch(&shell, &[arg(&file)]);
    click_nth(&mut w, "Delete", 0);
    shell.0.borrow_mut().unsaved.push_back(Unsaved::Save);
    assert!(!request_close(&mut w));
    assert_eq!(info(&load(&file).unwrap()).pages, 4);

    assert_eq!(log(&shell), vec!["ask_unsaved(sample-a.pdf, closing)"; 3]);
}

#[test]
fn opening_another_file_never_silently_drops_unsaved_work() {
    let sb = Sandbox::new("reopen");
    let a = sb.copy("sample-a.pdf");
    let b = sb.copy("sample-b.pdf");
    let shell = ScriptedShell::default();
    let mut w = launch(&shell, &[arg(&a)]);
    click_nth(&mut w, "Delete", 0);

    // Open… then Cancel at the question: still on A, edits intact.
    shell.0.borrow_mut().open.push_back(b.clone());
    shell.0.borrow_mut().unsaved.push_back(Unsaved::Cancel);
    click(&mut w, "Open…");
    assert_eq!(doc(&w).path, a);
    assert_eq!(doc(&w).rows.len(), 4);
    assert!(doc(&w).edited());

    // Dropping a file asks too; Save writes A first, then B opens.
    shell.0.borrow_mut().unsaved.push_back(Unsaved::Save);
    w.input_mut().dropped_files.push(egui::DroppedFile { path: Some(b.clone()), ..Default::default() });
    w.run();
    assert_eq!(doc(&w).path, b);
    assert_eq!(doc(&w).rows.len(), 3);
    assert_eq!(info(&load(&a).unwrap()).pages, 4, "A was saved before it was replaced");

    // Ctrl+O with a clean document: no question at all.
    shell.0.borrow_mut().open.push_back(a.clone());
    press(&mut w, CTRL, egui::Key::O);
    assert_eq!(doc(&w).path, a);
    let asked = log(&shell).iter().filter(|l| l.starts_with("ask_unsaved")).count();
    assert_eq!(asked, 2, "{:?}", log(&shell));
}

#[test]
fn a_pdf_built_from_images_is_unsaved_work() {
    let sb = Sandbox::new("images");
    let picture = sb.path("scan.png");
    let source = std::fs::read(fixture_path("sample-a.pdf")).unwrap();
    std::fs::write(&picture, render_page_png(&source, 1, 300).unwrap()).unwrap();
    let out = sb.path("built.pdf");
    let shell = ScriptedShell::default();
    let mut w = launch(&shell, &[arg(&picture)]);
    assert_eq!(doc(&w).rows.len(), 1);
    assert!(!doc(&w).on_disk);
    assert!(doc(&w).edited(), "a document that exists nowhere on disk is unsaved");

    shell.0.borrow_mut().unsaved.push_back(Unsaved::Cancel);
    assert!(request_close(&mut w));

    shell.0.borrow_mut().save.push_back(out.clone());
    click(&mut w, "Save");
    assert!(doc(&w).on_disk && !doc(&w).edited());
    assert_eq!(info(&load(&out).unwrap()).pages, 1);
    assert!(log(&shell).contains(&"pick_save_pdf(pdfaxe-output.pdf)".to_owned()), "{:?}", log(&shell));
}

// ------------------------------------------------------------------- merge

#[test]
fn pages_from_another_pdf_join_the_end_and_can_be_undone() {
    let sb = Sandbox::new("merge");
    let file = sb.copy("sample-a.pdf");
    let other = sb.copy("sample-b.pdf");
    let locked = sb.copy("encrypted-user-aes256.pdf");
    let shell = ScriptedShell::default();
    let mut w = launch(&shell, &[arg(&file)]);

    // The list was changed first: page 1 removed. It must stay removed.
    click_nth(&mut w, "Delete", 0);
    assert_eq!(doc(&w).rows.len(), 4);

    menu(&mut w, "File", "Add pages from another PDF…");
    assert_eq!(doc(&w).rows.len(), 4, "cancelling the picker adds nothing");

    shell.0.borrow_mut().open.push_back(locked);
    menu(&mut w, "File", "Add pages from another PDF…");
    assert_eq!(doc(&w).rows.len(), 4);
    assert!(w.state().status.contains("password-protected"), "{}", w.state().status);

    shell.0.borrow_mut().open.push_back(other.clone());
    menu(&mut w, "File", "Add pages from another PDF…");
    assert_eq!(doc(&w).rows.len(), 7, "{}", w.state().status);
    assert_eq!(doc(&w).selected, 4, "the first new page is shown");
    let new_page = doc(&w).rows[4].src_page;
    assert!(extract_text(&doc(&w).doc, new_page).unwrap().contains("sample-b — page 1 of 3"));
    assert_eq!(w.state().undo_redo_labels().0.as_deref(), Some("add pages"));

    click(&mut w, "Undo");
    assert_eq!(doc(&w).rows.len(), 4);
    click(&mut w, "Redo");
    assert_eq!(doc(&w).rows.len(), 7);

    click(&mut w, "Save");
    let saved = load(&file).unwrap();
    assert_eq!(info(&saved).pages, 7);
    assert!(extract_text(&saved, 1).unwrap().contains("sample-a — page 2 of 5"), "page 1 stayed deleted");
    assert!(extract_text(&saved, 7).unwrap().contains("sample-b — page 3 of 3"));
    assert_eq!(info(&load(&other).unwrap()).pages, 3, "the other file is only read");
}

// ------------------------------------------------------------- undo / redo

#[test]
fn undo_and_redo_walk_the_page_list_and_the_edited_mark() {
    let sb = Sandbox::new("undo");
    let file = sb.copy("sample-a.pdf");
    let mut w = launch(&ScriptedShell::default(), &[arg(&file)]);

    click_nth(&mut w, "Delete", 1);
    click_nth(&mut w, "Down", 0);
    let after: Vec<u32> = doc(&w).rows.iter().map(|r| r.src_page).collect();
    assert_eq!(after, [3, 1, 4, 5]);

    click(&mut w, "Undo");
    assert_eq!(doc(&w).rows.iter().map(|r| r.src_page).collect::<Vec<_>>(), [1, 3, 4, 5]);
    press(&mut w, CTRL, egui::Key::Z);
    assert_eq!(doc(&w).rows.len(), 5);
    assert!(!doc(&w).edited(), "undoing everything is the saved state again");
    assert_eq!(w.state().title_shown, "sample-a.pdf — PDFAxe");

    press(&mut w, CTRL, egui::Key::Y);
    click(&mut w, "Redo");
    assert_eq!(doc(&w).rows.iter().map(|r| r.src_page).collect::<Vec<_>>(), after);
    assert!(doc(&w).edited());

    // History survives a save, and stepping back from the saved state is unsaved work.
    click(&mut w, "Save");
    assert!(!doc(&w).edited());
    click(&mut w, "Undo");
    assert!(doc(&w).edited());
    assert_eq!(doc(&w).rows.iter().map(|r| r.src_page).collect::<Vec<_>>(), [1, 3, 4, 5]);
    click(&mut w, "Redo");
    assert!(!doc(&w).edited(), "redoing back to what was saved is clean again");
}

#[test]
fn deleting_every_page_can_be_undone() {
    let sb = Sandbox::new("empty");
    let file = sb.copy("sample-form.pdf");
    let mut w = launch(&ScriptedShell::default(), &[arg(&file)]);
    click_nth(&mut w, "Delete", 0);
    assert!(doc(&w).rows.is_empty());
    w.get_by_label("Every page is deleted.");

    press(&mut w, CTRL, egui::Key::S);
    assert!(w.state().status.contains("nothing to save"), "{}", w.state().status);
    assert_eq!(info(&load(&file).unwrap()).pages, 1);

    // Two "Undo" buttons are on screen now (toolbar and the empty view): use the keyboard.
    press(&mut w, CTRL, egui::Key::Z);
    assert_eq!(doc(&w).rows.len(), 1);
}

#[test]
fn a_failed_or_panicking_operation_leaves_no_trace() {
    let sb = Sandbox::new("atomic");
    let file = sb.copy("sample-a.pdf");
    let mut w = launch(&ScriptedShell::default(), &[arg(&file)]);
    let before = doc(&w).bytes.clone();

    let open = w.state_mut().open.as_mut().unwrap();
    let failed: anyhow::Result<()> = open.edit_doc("break it", |d| {
        d.objects.clear();
        anyhow::bail!("gave up half-way")
    });
    assert_eq!(failed.unwrap_err().to_string(), "gave up half-way");
    let panicked: anyhow::Result<()> = open.edit_doc("break it harder", |d| {
        d.objects.clear();
        panic!("index out of bounds")
    });
    assert!(panicked.unwrap_err().to_string().contains("index out of bounds"));

    w.run();
    let open = doc(&w);
    assert_eq!(info(&open.doc).pages, 5, "the document is whole again");
    assert!(std::sync::Arc::ptr_eq(&open.bytes, &before));
    assert!(!open.edited());
    assert_eq!(open.history.depth(), (0, 0));
    assert!(extract_text(&open.doc, 1).unwrap().contains(SECRET));
}

// --------------------------------------------------------------- redaction

#[test]
fn a_dragged_box_burns_exactly_what_it_covers() {
    let sb = Sandbox::new("redact");
    let file = sb.copy("sample-a.pdf");
    let shell = ScriptedShell::default();
    let mut w = launch(&shell, &[arg(&file), "--redact"]);

    let (_, run) = secret_run(&doc(&w).doc, 1);
    let secret_box = run_display_box(doc(&w), 1, &run);
    assert!(
        share_of_pixels(&doc(&w).bytes, 1, secret_box, is_red) > 0.05,
        "the secret is red text before the burn"
    );
    let target = run_screen_rect(&w, 1, &run).expand(6.0);
    drag(&mut w, target.min, target.max);

    let boxes = doc(&w).redact_boxes.clone();
    assert_eq!(boxes.len(), 1, "one drag, one box");
    let (page, drawn) = boxes[0];
    assert_eq!(page, 1);
    let scale = doc(&w).page_points[&1].0 / page_rect(&w, 1).width();
    assert!(
        (drawn.x - (secret_box.0 - 6.0 * scale)).abs() < 1.0
            && (drawn.w - (secret_box.2 + 12.0 * scale)).abs() < 1.0,
        "the box runs from where the button went down to where it came up: {drawn:?} vs {secret_box:?}"
    );
    assert!(!doc(&w).edited(), "a drawn box is not a change to the document");

    click(&mut w, "Burn 1 box(es)");
    let open = doc(&w);
    assert!(open.redact_boxes.is_empty());
    assert!(open.edited());
    assert!(text_runs(&open.doc, 1).unwrap().is_empty(), "a burned page has no text layer left");
    assert!(share_of_pixels(&open.bytes, 1, secret_box, is_black) > 0.95, "the covered area is black");
    assert!(share_of_pixels(&open.bytes, 1, secret_box, is_red) < 0.01);
    let below = (secret_box.0, secret_box.1 - 3.0 * secret_box.3, secret_box.2, secret_box.3);
    assert!(
        share_of_pixels(&open.bytes, 1, below, is_black) < 0.2,
        "nothing outside the box was blacked out"
    );
    assert!(open.doc.trailer.get(b"Info").is_err(), "metadata is stripped with the burn by default");
    assert!(extract_text(&open.doc, 2).unwrap().contains(SECRET), "other pages are untouched");

    click(&mut w, "Save");
    let saved = load(&file).unwrap();
    assert!(text_runs(&saved, 1).unwrap().is_empty());
    assert!(extract_text(&saved, 2).unwrap().contains(SECRET));
    let raw = std::fs::read(&file).unwrap();
    assert!(share_of_pixels(&raw, 1, secret_box, is_black) > 0.95);
    assert!(log(&shell).is_empty(), "{:?}", log(&shell));

    // Undo brings the page back in memory; the file on disk stays redacted.
    click(&mut w, "Undo");
    assert!(extract_text(&doc(&w).doc, 1).unwrap().contains(SECRET));
    assert!(doc(&w).edited());
    assert!(text_runs(&load(&file).unwrap(), 1).unwrap().is_empty());
}

#[test]
fn burn_options_are_honoured() {
    let sb = Sandbox::new("redact-opts");
    let file = sb.copy("sample-a.pdf");
    let mut w = launch(&ScriptedShell::default(), &[arg(&file), "--redact"]);
    assert!(doc(&w).doc.trailer.get(b"Info").is_ok(), "the sample carries an Info dictionary");

    click(&mut w, "Also strip document metadata");
    assert!(!w.state().redact_strip_metadata);
    let page = page_rect(&w, 1);
    drag(&mut w, page.min + egui::vec2(30.0, 30.0), page.min + egui::vec2(200.0, 90.0));
    click(&mut w, "Burn 1 box(es)");
    assert!(doc(&w).doc.trailer.get(b"Info").is_ok(), "unticked means the metadata stays");
    assert!(text_runs(&doc(&w).doc, 1).unwrap().is_empty());

    // Boxes can be removed one by one, and cleared.
    let page = page_rect(&w, 1);
    drag(&mut w, page.min + egui::vec2(30.0, 30.0), page.min + egui::vec2(200.0, 90.0));
    drag(&mut w, page.min + egui::vec2(30.0, 120.0), page.min + egui::vec2(200.0, 180.0));
    assert_eq!(doc(&w).redact_boxes.len(), 2);
    click_nth(&mut w, "Remove", 0);
    assert_eq!(doc(&w).redact_boxes.len(), 1);
    click(&mut w, "Clear all");
    assert!(doc(&w).redact_boxes.is_empty());
}

#[test]
fn saving_with_unburned_boxes_asks_and_never_pretends() {
    let sb = Sandbox::new("unburned");
    let file = sb.copy("sample-a.pdf");
    let original = std::fs::read(&file).unwrap();
    let shell = ScriptedShell::default();
    let mut w = launch(&shell, &[arg(&file), "--redact"]);
    let (_, run) = secret_run(&doc(&w).doc, 1);
    let target = run_screen_rect(&w, 1, &run).expand(6.0);
    drag(&mut w, target.min, target.max);
    assert_eq!(doc(&w).redact_boxes.len(), 1);

    // Cancel: nothing written, the box is still there.
    shell.0.borrow_mut().unburned.push_back(Unburned::Cancel);
    click(&mut w, "Save");
    assert_eq!(std::fs::read(&file).unwrap(), original);
    assert_eq!(doc(&w).redact_boxes.len(), 1);

    // Save as it is: written unredacted, said so, box kept for later.
    shell.0.borrow_mut().unburned.push_back(Unburned::SaveAsIs);
    press(&mut w, CTRL, egui::Key::S);
    assert!(extract_text(&load(&file).unwrap(), 1).unwrap().contains(SECRET));
    assert!(w.state().status.contains("NOT redacted"), "{}", w.state().status);
    assert_eq!(doc(&w).redact_boxes.len(), 1, "the box survives the save");

    // Burn, then save.
    shell.0.borrow_mut().unburned.push_back(Unburned::Burn);
    click(&mut w, "Save");
    assert!(doc(&w).redact_boxes.is_empty());
    assert!(!doc(&w).edited());
    assert!(text_runs(&load(&file).unwrap(), 1).unwrap().is_empty());
    assert_eq!(log(&shell), vec!["ask_unburned(1)"; 3]);
}

#[test]
fn unburned_boxes_follow_their_page() {
    let sb = Sandbox::new("box-follow");
    let file = sb.copy("sample-a.pdf");
    let shell = ScriptedShell::default();
    let mut w = launch(&shell, &[arg(&file), "--redact"]);
    let page = page_rect(&w, 1);
    drag(&mut w, page.min + egui::vec2(30.0, 30.0), page.min + egui::vec2(200.0, 90.0));
    let (_, before) = doc(&w).redact_boxes[0];

    // Turning the page turns the box with it.
    let old_width = doc(&w).page_points[&1].0;
    click_nth(&mut w, "Rotate", 0);
    let (_, turned) = doc(&w).redact_boxes[0];
    assert_eq!(turned, super::pages::rotate_box_cw(before, old_width));

    // Moving the page down and saving: the box is on what is now page 2.
    click_nth(&mut w, "Down", 0);
    shell.0.borrow_mut().unburned.push_back(Unburned::SaveAsIs);
    click(&mut w, "Save");
    assert_eq!(doc(&w).redact_boxes, vec![(2, turned)]);

    // Deleting the page drops its box.
    click_nth(&mut w, "Delete", 1);
    assert!(doc(&w).redact_boxes.is_empty());
}

// ------------------------------------------------------------ text editing

/// sample-a with page 2 turned 90°, page 3 cropped, page 4 turned 270° and cropped.
fn rotated_and_cropped(sb: &Sandbox) -> PathBuf {
    let mut d = load(fixture_path("sample-a.pdf")).unwrap();
    rotate_pages(&mut d, &[2], 90).unwrap();
    rotate_pages(&mut d, &[4], 270).unwrap();
    let pages = d.get_pages();
    for n in [3u32, 4] {
        let crop: Vec<Object> = [40, 60, 560, 800].into_iter().map(Object::Integer).collect();
        d.get_object_mut(pages[&n]).unwrap().as_dict_mut().unwrap().set("CropBox", Object::Array(crop));
    }
    let out = sb.path("turned.pdf");
    save_pdf(&mut d, &out).unwrap();
    out
}

#[test]
fn clicking_text_selects_it_and_apply_edit_rewrites_it_on_any_page_geometry() {
    let sb = Sandbox::new("edit");
    let file = rotated_and_cropped(&sb);
    let mut w = launch(&ScriptedShell::default(), &[arg(&file), "--edit"]);
    let views = page_views(&doc(&w).doc);
    assert_eq!((views[1].rotate, views[3].rotate), (90, 270));
    assert_eq!((views[2].x0, views[2].y0), (40.0, 60.0));

    for n in 1..=4usize {
        show_page(&mut w, n);
        let (index, run) = secret_run(&doc(&w).doc, n as u32);
        let on_page = run_display_box(doc(&w), n as u32, &run);
        assert!(
            share_of_pixels(&doc(&w).bytes, n as u32, on_page, is_red) > 0.05,
            "page {n}: the mapped box is where the renderer draws the red line"
        );

        let on_screen = run_screen_rect(&w, n, &run);
        let window = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1250.0, 800.0));
        assert!(window.contains(on_screen.center()), "page {n}: the line is on screen");
        click_at(&mut w, on_screen.center());
        assert_eq!(doc(&w).selected_run, Some(index), "page {n}: the click found the line under it");
        assert_eq!(doc(&w).edit_buffer, run.text);

        let replacement = format!("PUBLIC-CODE-{n}{n}");
        let editor = |n: &egui_kittest::kittest::AccessKitNode<'_>| {
            n.role() == Role::TextInput && n.value().as_deref() == Some(run.text.as_str())
        };
        w.get_by(editor).focus();
        w.run();
        w.key_press_modifiers(CTRL, egui::Key::A);
        w.run();
        w.get_by(editor).type_text(&replacement);
        w.run();
        assert_eq!(doc(&w).edit_buffer, replacement, "page {n}: typing replaced the selected text");
        click(&mut w, "Apply edit");

        let text = extract_text(&doc(&w).doc, n as u32).unwrap();
        assert!(text.contains(&replacement) && !text.contains(SECRET), "page {n}: {text}");
        assert!(w.state().status.starts_with("Edited"), "{}", w.state().status);
        let (_, moved) = text_runs(&doc(&w).doc, n as u32)
            .unwrap()
            .into_iter()
            .enumerate()
            .find(|(_, r)| r.text.contains(&replacement))
            .expect("the new line is a text run");
        let still_there = run_display_box(doc(&w), n as u32, &moved);
        assert!(
            share_of_pixels(&doc(&w).bytes, n as u32, still_there, is_red) > 0.05,
            "page {n}: the edited line is drawn where it was, in its colour"
        );
    }

    // One step back restores the last edit only.
    click(&mut w, "Undo");
    assert!(extract_text(&doc(&w).doc, 4).unwrap().contains(SECRET));
    assert!(extract_text(&doc(&w).doc, 3).unwrap().contains("PUBLIC-CODE-33"));

    click(&mut w, "Save");
    let saved = load(&file).unwrap();
    assert!(extract_text(&saved, 2).unwrap().contains("PUBLIC-CODE-22"));
    assert!(extract_text(&saved, 4).unwrap().contains(SECRET));
}

#[test]
fn ctrl_z_in_a_text_box_belongs_to_the_text_box() {
    let sb = Sandbox::new("textundo");
    let file = sb.copy("sample-a.pdf");
    let mut w = launch(&ScriptedShell::default(), &[arg(&file)]);
    click_nth(&mut w, "Delete", 0);
    assert_eq!(doc(&w).rows.len(), 4);

    press(&mut w, CTRL, egui::Key::F);
    w.get_by_role(Role::TextInput).type_text("fox");
    w.run();
    assert_eq!(w.state().search_query, "fox");
    press(&mut w, CTRL, egui::Key::Z);
    assert_eq!(doc(&w).rows.len(), 4, "the page deletion was not undone from inside the search box");

    w.state_mut().search_query = "fox".into();
    w.key_press(egui::Key::Enter);
    w.run();
    assert_eq!(w.state().search_results.len(), 4, "the deleted page is not searched");
}

// ------------------------------------------------------------------ stamps

#[test]
fn the_stamp_dialogs_apply_to_the_page_list_as_shown() {
    let sb = Sandbox::new("stamps");
    let file = sb.copy("sample-a.pdf");
    let mut w = launch(&ScriptedShell::default(), &[arg(&file), "--watermark"]);

    // Remove page 1; "1" now means the page that is first in the list.
    click_nth(&mut w, "Delete", 0);
    w.state_mut().wm_pages = "1".into();
    click(&mut w, "Stamp watermark");
    assert!(!w.state().wm_open);
    let open = doc(&w);
    assert!(extract_text(&open.doc, 2).unwrap().contains("CONFIDENTIAL"));
    assert!(!extract_text(&open.doc, 1).unwrap().contains("CONFIDENTIAL"));
    assert!(!extract_text(&open.doc, 3).unwrap().contains("CONFIDENTIAL"));

    // A range that isn't there is refused and changes nothing.
    menu(&mut w, "Tools", "Watermark…");
    w.state_mut().wm_pages = "9".into();
    let depth = doc(&w).history.depth();
    click(&mut w, "Stamp watermark");
    assert!(w.state().status.starts_with("Watermark failed"), "{}", w.state().status);
    assert_eq!(doc(&w).history.depth(), depth);
    w.state_mut().wm_open = false;

    // Page numbers count down the list: four pages, starting at the old page 2.
    menu(&mut w, "Tools", "Page numbers…");
    click(&mut w, "Stamp page numbers");
    let open = doc(&w);
    assert!(extract_text(&open.doc, 2).unwrap().contains("1 / 4"));
    assert!(extract_text(&open.doc, 5).unwrap().contains("4 / 4"));
    assert!(!extract_text(&open.doc, 1).unwrap().contains(" / 4"), "a removed page gets no number");

    click(&mut w, "Save");
    let saved = load(&file).unwrap();
    assert_eq!(info(&saved).pages, 4);
    assert!(extract_text(&saved, 1).unwrap().contains("1 / 4"));
    assert!(extract_text(&saved, 1).unwrap().contains("CONFIDENTIAL"));
}

#[test]
fn strip_metadata_is_undoable_and_a_no_op_is_not_an_edit() {
    let sb = Sandbox::new("strip");
    let file = sb.copy("sample-a.pdf");
    let mut w = launch(&ScriptedShell::default(), &[arg(&file)]);
    menu(&mut w, "Tools", "Strip metadata");
    assert!(w.state().status.starts_with("Stripped"), "{}", w.state().status);
    assert!(doc(&w).doc.trailer.get(b"Info").is_err());
    assert!(doc(&w).edited());
    click(&mut w, "Save");

    menu(&mut w, "Tools", "Strip metadata");
    assert_eq!(w.state().status, "No document metadata to strip.");
    assert!(!doc(&w).edited(), "finding nothing to strip is not a change");
    let (undo, _) = w.state().undo_redo_labels();
    assert_eq!(undo.as_deref(), Some("strip metadata"), "only the real strip is in the history");
}

// ------------------------------------------------------------ locked files

#[test]
fn a_password_protected_file_prompts_and_is_never_overwritten_unprotected() {
    let sb = Sandbox::new("password");
    let file = sb.copy("encrypted-user-aes256.pdf");
    let original = std::fs::read(&file).unwrap();
    let out = sb.path("plain.pdf");
    let shell = ScriptedShell::default();
    let mut w = launch(&shell, &[arg(&file)]);
    assert!(w.state().open.is_none(), "nothing opens without the password");
    assert!(w.state().pw_prompt.is_some());

    w.get_by_role(Role::PasswordInput).type_text("not-the-password");
    w.run();
    click(&mut w, "Unlock");
    assert!(w.state().open.is_none());
    let prompt = w.state().pw_prompt.as_ref().expect("the prompt stays up after a wrong password");
    assert!(prompt.error.as_deref().is_some_and(|e| e.contains("does not open")), "{:?}", prompt.error);
    assert!(prompt.input.is_empty());

    w.get_by_role(Role::PasswordInput).type_text("open-sesame");
    w.run();
    w.key_press(egui::Key::Enter);
    w.run();
    assert!(w.state().pw_prompt.is_none());
    assert_eq!(doc(&w).protection, Protection::Password);
    assert_eq!(doc(&w).rows.len(), 5);
    assert!(extract_text(&doc(&w).doc, 1).unwrap().contains(SECRET));
    assert!(!doc(&w).edited());

    // Save does not touch the protected original: it becomes Save as, under another name.
    click(&mut w, "Save");
    assert_eq!(std::fs::read(&file).unwrap(), original, "a cancelled Save as leaves everything alone");
    shell.0.borrow_mut().save.push_back(out.clone());
    press(&mut w, CTRL, egui::Key::S);
    assert_eq!(std::fs::read(&file).unwrap(), original, "the protected original is untouched");
    let plain = open_pdf(&out, None).expect("the copy opens without a password");
    assert_eq!(plain.protection, Protection::None);
    assert_eq!(doc(&w).path, out);
    assert_eq!(doc(&w).protection, Protection::None);
    assert_eq!(
        log(&shell),
        [
            "pick_save_pdf(encrypted-user-aes256-unprotected.pdf)",
            "pick_save_pdf(encrypted-user-aes256-unprotected.pdf)"
        ]
    );

    // From here on it is an ordinary file: Save writes in place, no dialog.
    click_nth(&mut w, "Delete", 0);
    click(&mut w, "Save");
    assert_eq!(info(&load(&out).unwrap()).pages, 4);
    assert_eq!(log(&shell).len(), 2);
}

#[test]
fn cancelling_the_password_prompt_keeps_the_current_document() {
    let sb = Sandbox::new("password-cancel");
    let plain = sb.copy("sample-b.pdf");
    let locked = sb.copy("encrypted-user-rc4.pdf");
    let shell = ScriptedShell::default();
    let mut w = launch(&shell, &[arg(&plain)]);

    shell.0.borrow_mut().open.push_back(locked);
    click(&mut w, "Open…");
    assert!(w.state().pw_prompt.is_some());
    assert_eq!(doc(&w).path, plain, "the open document stays until the new one really opens");

    // A wrong password is said to be wrong, and the prompt stays up.
    w.get_by_role(Role::PasswordInput).type_text("not-the-password");
    w.run();
    click(&mut w, "Unlock");
    let error = w.state().pw_prompt.as_ref().and_then(|p| p.error.clone()).unwrap_or_default();
    assert!(error.contains("does not open"), "{error}");
    assert_eq!(doc(&w).path, plain);

    click(&mut w, "Cancel");
    assert!(w.state().pw_prompt.is_none());
    assert_eq!(doc(&w).path, plain);
    assert_eq!(doc(&w).rows.len(), 3);
}

#[test]
fn a_restricted_file_opens_and_says_what_saving_means() {
    let sb = Sandbox::new("restricted");
    let file = sb.copy("encrypted-owner-aes256.pdf");
    let original = std::fs::read(&file).unwrap();
    let shell = ScriptedShell::default();
    let mut w = launch(&shell, &[arg(&file)]);
    assert_eq!(doc(&w).protection, Protection::Restricted);
    assert!(w.state().status.contains("restrictions"), "{}", w.state().status);

    click(&mut w, "Save");
    assert_eq!(log(&shell), ["pick_save_pdf(encrypted-owner-aes256-unprotected.pdf)"]);
    assert_eq!(std::fs::read(&file).unwrap(), original);
}

// ------------------------------------------------------- extract & export

#[test]
fn extract_and_export_write_what_the_list_shows_without_touching_the_document() {
    let sb = Sandbox::new("extract");
    let file = sb.copy("sample-a.pdf");
    let part = sb.path("part.pdf");
    let folder = sb.path("out");
    std::fs::create_dir_all(&folder).unwrap();
    let shell = ScriptedShell::default();
    let mut w = launch(&shell, &[arg(&file)]);
    click_nth(&mut w, "Delete", 0);
    let rev = doc(&w).rev;

    menu(&mut w, "File", "Extract pages…");
    w.state_mut().extract_ranges = "1-2".into();
    shell.0.borrow_mut().save.push_back(part.clone());
    click(&mut w, "Extract…");
    let extracted = load(&part).unwrap();
    assert_eq!(info(&extracted).pages, 2);
    assert!(
        extract_text(&extracted, 1).unwrap().contains("page 2 of 5"),
        "positions count the list as shown"
    );
    assert!(!w.state().extract_open);

    menu(&mut w, "File", "Extract pages…");
    w.state_mut().extract_ranges = "3-4".into();
    w.state_mut().extract_single = true;
    shell.0.borrow_mut().folder.push_back(folder.clone());
    click(&mut w, "Extract…");
    for (name, wanted) in [("sample-a-page-3.pdf", "page 4 of 5"), ("sample-a-page-4.pdf", "page 5 of 5")] {
        let one = load(folder.join(name)).unwrap();
        assert_eq!(info(&one).pages, 1);
        assert!(extract_text(&one, 1).unwrap().contains(wanted), "{name}");
    }

    menu(&mut w, "File", "Export pages as images…");
    w.state_mut().export_ranges = "2".into();
    w.state_mut().export_dpi = 72.0;
    shell.0.borrow_mut().folder.push_back(folder.clone());
    click(&mut w, "Export…");
    let png = std::fs::read(folder.join("sample-a-2.png")).unwrap();
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));

    // A bad range is an error message, not a crash or a file.
    menu(&mut w, "File", "Export pages as images…");
    w.state_mut().export_ranges = "7".into();
    click(&mut w, "Export…");
    assert!(w.state().status.starts_with("Export failed"), "{}", w.state().status);

    assert_eq!(doc(&w).rev, rev, "extracting and exporting never change the open document");
    assert_eq!(doc(&w).rows.len(), 4);
}

// ----------------------------------------------------------------- recovery

#[test]
fn a_panic_while_drawing_shows_recovery_and_the_document_can_still_be_saved() {
    let sb = Sandbox::new("panic");
    let file = sb.copy("sample-a.pdf");
    let rescued = sb.path("rescued.pdf");
    let shell = ScriptedShell::default();
    let mut w = launch(&shell, &[arg(&file)]);
    click_nth(&mut w, "Delete", 0);

    w.state_mut().panic_next_frame = true;
    w.step();
    assert_eq!(w.state().fatal.as_deref(), Some("simulated widget failure"));
    w.run();
    w.get_by_label("PDFAxe hit an internal error");
    assert_eq!(doc(&w).rows.len(), 4, "the unsaved work is still in memory");

    shell.0.borrow_mut().save.push_back(rescued.clone());
    click(&mut w, "Save a copy…");
    assert_eq!(info(&load(&rescued).unwrap()).pages, 4);
    assert_eq!(info(&load(&file).unwrap()).pages, 5, "recovery never writes over the original");

    // Closing from the recovery screen still asks about the unsaved work.
    shell.0.borrow_mut().unsaved.push_back(Unsaved::Cancel);
    assert!(request_close(&mut w));

    click(&mut w, "Try to continue");
    assert!(w.state().fatal.is_none());
    w.get_by_label("Save");
    assert_eq!(doc(&w).rows.len(), 4);
}

// --------------------------------------------------------------------- help

#[test]
fn help_hands_urls_to_the_browser_and_about_states_the_no_network_rule() {
    let shell = ScriptedShell::default();
    let mut w = launch(&shell, &[]);
    menu(&mut w, "Help", "Check for updates…");
    assert_eq!(shell.0.borrow().urls, [RELEASES_URL]);

    menu(&mut w, "Help", "About PDFAxe");
    assert!(w.state().about_open);
    w.get_by_label_contains("contains no network code");
    let version = format!("Version {}", env!("CARGO_PKG_VERSION"));
    w.get_by_label_contains(&version);
    click(&mut w, "Close");
    assert!(!w.state().about_open);
}

#[test]
fn view_menu_switches_theme_and_zoom() {
    let sb = Sandbox::new("view");
    let file = sb.copy("sample-b.pdf");
    let mut w = launch(&ScriptedShell::default(), &[arg(&file)]);
    menu(&mut w, "View", "Dark mode");
    assert!(w.state().dark);
    menu(&mut w, "View", "Zoom in");
    assert!(matches!(w.state().zoom, super::Zoom::Scale(_)));
    menu(&mut w, "View", "Fit width");
    assert!(w.state().zoom == super::Zoom::FitWidth);
    menu(&mut w, "File", "Close document");
    assert!(w.state().open.is_none());
}

// ------------------------------------------------------ forms and additions

/// Where a form field's first widget is drawn on screen.
fn field_screen_rect(w: &Window, name: &str) -> egui::Rect {
    let open = doc(w);
    let field =
        open.form.fields().iter().find(|f| f.name == name).unwrap_or_else(|| panic!("no field {name}"));
    let widget = &field.widgets[0];
    let list_pos = open.rows.iter().position(|r| r.src_page == widget.page).unwrap() + 1;
    let (pw, ph) = open.page_points[&widget.page];
    let [left, bottom, right, top] = widget.rect;
    let (dx, dy, dw, dh) = open.view(widget.page).rect_to_display(left, bottom, right - left, top - bottom);
    let page = page_rect(w, list_pos);
    let s = page.width() / pw;
    egui::Rect::from_min_size(
        egui::pos2(page.min.x + dx * s, page.min.y + (ph - dy - dh) * s),
        egui::vec2(dw * s, dh * s),
    )
}

fn field_value(document: &Document, name: &str) -> String {
    form_fields(document)
        .into_iter()
        .find(|f| f.name == name)
        .unwrap_or_else(|| panic!("no field {name}"))
        .value
}

/// The panel's text box for the field titled `title`.
fn field_editor(title: &'static str) -> impl Fn(&egui_kittest::kittest::AccessKitNode<'_>) -> bool {
    move |n| n.role() == Role::TextInput && n.label().as_deref() == Some(title)
}

fn is_dark(r: u8, g: u8, b: u8) -> bool {
    r < 150 && g < 150 && b < 150
}

#[test]
fn a_form_is_filled_in_the_window_and_what_is_typed_is_what_is_saved() {
    let sb = Sandbox::new("form");
    let file = sb.copy("sample-form.pdf");
    let shell = ScriptedShell::default();
    let mut w = launch(&shell, &[arg(&file), "--form"]);
    assert_eq!(w.state().mode, Mode::Form);
    assert_eq!(doc(&w).form.fields().len(), 3);

    // Clicking a text field on the page hands the keyboard to its box.
    let on_page = field_screen_rect(&w, "applicant.name");
    click_at(&mut w, on_page.center());
    assert_eq!(doc(&w).form.selected.as_deref(), Some("applicant.name"));
    assert!(w.get_by(field_editor("name")).is_focused(), "the field's box has the keyboard");
    w.get_by(field_editor("name")).type_text("Ada Lovelace");
    w.run();
    assert_eq!(field_value(&doc(&w).doc, "applicant.name"), "", "typing alone has not changed the document");
    w.key_press(egui::Key::Enter);
    w.run();
    assert_eq!(field_value(&doc(&w).doc, "applicant.name"), "Ada Lovelace");
    assert!(doc(&w).edited());
    assert_eq!(w.state().undo_redo_labels().0.as_deref(), Some("form field"));

    // A check box is ticked by clicking it on the page, and unticked the same way.
    let tick = field_screen_rect(&w, "applicant.agrees");
    click_at(&mut w, tick.center());
    assert_eq!(field_value(&doc(&w).doc, "applicant.agrees"), "Yes");
    click_at(&mut w, tick.center());
    assert_eq!(field_value(&doc(&w).doc, "applicant.agrees"), "Off");
    click(&mut w, "Undo");
    assert_eq!(field_value(&doc(&w).doc, "applicant.agrees"), "Yes");

    // A choice is made in the panel.
    w.get_by_role(Role::ComboBox).click();
    w.run();
    click(&mut w, "Blue");
    assert_eq!(field_value(&doc(&w).doc, "applicant.color"), "Blue");

    // Text that is still being typed when Save is pressed is saved too.
    w.get_by(field_editor("name")).focus();
    w.run();
    w.key_press_modifiers(CTRL, egui::Key::A);
    w.run();
    w.get_by(field_editor("name")).type_text("Grace Hopper");
    w.run();
    press(&mut w, CTRL, egui::Key::S);
    assert!(!doc(&w).edited(), "{}", w.state().status);
    let saved = load(&file).unwrap();
    assert_eq!(field_value(&saved, "applicant.name"), "Grace Hopper");
    assert_eq!(field_value(&saved, "applicant.agrees"), "Yes");
    assert_eq!(field_value(&saved, "applicant.color"), "Blue");

    // And it is drawn, not only stored: a viewer that trusts the field's
    // stored picture shows the new value.
    let name = &form_fields(&saved)[0].widgets[0];
    let [left, bottom, right, top] = name.rect;
    let bytes = std::fs::read(&file).unwrap();
    let inside = (left + 2.0, bottom + 2.0, (right - left) * 0.4, top - bottom - 4.0);
    assert!(share_of_pixels(&bytes, 1, inside, is_dark) > 0.03, "the name is drawn in its field");
}

#[test]
fn text_typed_into_a_form_field_counts_as_unsaved_work() {
    let sb = Sandbox::new("formclose");
    let file = sb.copy("sample-form.pdf");
    let shell = ScriptedShell::default();
    let mut w = launch(&shell, &[arg(&file), "--form"]);
    let on_page = field_screen_rect(&w, "applicant.name");
    click_at(&mut w, on_page.center());
    w.get_by(field_editor("name")).type_text("Ada");
    w.run();
    assert!(!doc(&w).edited(), "nothing is written while typing");

    shell.0.borrow_mut().unsaved.push_back(Unsaved::Cancel);
    assert!(request_close(&mut w), "closing waits for an answer about the typed text");
    assert!(log(&shell).iter().any(|l| l.starts_with("ask_unsaved")), "{:?}", log(&shell));
    assert_eq!(field_value(&doc(&w).doc, "applicant.name"), "Ada");
    assert_eq!(field_value(&load(&file).unwrap(), "applicant.name"), "", "the file was not touched");
}

#[test]
fn flattening_a_form_freezes_what_it_shows_and_can_be_undone() {
    let sb = Sandbox::new("flatten");
    let file = sb.copy("sample-form.pdf");
    let mut w = launch(&ScriptedShell::default(), &[arg(&file), "--form"]);
    w.state_mut().set_form_values(vec![("applicant.name".to_owned(), "Ada Lovelace".to_owned())]);
    w.run();
    let name = doc(&w).form.fields()[0].widgets[0].clone();
    let [left, bottom, right, top] = name.rect;
    let inside = (left + 2.0, bottom + 2.0, (right - left) * 0.4, top - bottom - 4.0);

    // The button in the form panel…
    click(&mut w, "Flatten form");
    assert!(w.state().status.starts_with("Flattened 3 field(s)"), "{}", w.state().status);
    assert!(form_fields(&doc(&w).doc).is_empty());
    assert!(
        share_of_pixels(&doc(&w).bytes, 1, inside, is_dark) > 0.03,
        "what the field showed is still on the page"
    );
    w.get_by_label("This PDF has no form fields.");

    click(&mut w, "Undo");
    assert_eq!(field_value(&doc(&w).doc, "applicant.name"), "Ada Lovelace");
    assert_eq!(doc(&w).form.fields().len(), 3);

    // …and the same thing from the Tools menu, in any mode.
    click(&mut w, "Filling form");
    assert_eq!(w.state().mode, Mode::View);
    menu(&mut w, "Tools", "Flatten form");
    assert!(form_fields(&doc(&w).doc).is_empty());
    assert_eq!(w.state().undo_redo_labels().0.as_deref(), Some("flatten form"));

    // A PDF without a form has nothing to flatten, and says so by being disabled.
    let plain = sb.copy("sample-a.pdf");
    let mut w = launch(&ScriptedShell::default(), &[arg(&plain)]);
    click(&mut w, "Tools");
    w.get_by(|n| n.label().as_deref() == Some("Flatten form") && n.is_disabled());
}

#[test]
fn text_a_signature_a_picture_and_ink_go_where_the_mouse_puts_them() {
    let sb = Sandbox::new("add");
    let file = sb.copy("sample-a.pdf");
    let shell = ScriptedShell::default();
    let mut w = launch(&shell, &[arg(&file), "--add"]);
    assert_eq!(w.state().mode, Mode::Add);
    let page = page_rect(&w, 1);
    let (pw, ph) = doc(&w).page_points[&1];
    let s = page.width() / pw;
    // A display-space point (from the bottom-left of the page) on screen.
    let at = |dx: f32, dy: f32| egui::pos2(page.min.x + dx * s, page.min.y + (ph - dy) * s);

    // With nothing typed, a click only explains what to do.
    click_at(&mut w, at(100.0, 500.0));
    assert!(w.state().status.starts_with("Type the text"), "{}", w.state().status);
    assert!(!doc(&w).edited());

    w.get_by_role(Role::MultilineTextInput).focus();
    w.run();
    w.get_by_role(Role::MultilineTextInput).type_text("Approved");
    w.run();
    assert_eq!(w.state().add.text, "Approved");
    click_at(&mut w, at(100.0, 500.0));
    let runs = text_runs(&doc(&w).doc, 1).unwrap();
    let added = runs.iter().find(|r| r.text == "Approved").expect("the text is real text on the page");
    // The click is the middle of the line: 12 pt text, top 6 pt above it,
    // baseline 0.8 of the size below the top.
    assert!((added.x - 100.0).abs() < 1.5 && (added.y - (506.0 - 9.6)).abs() < 1.5, "{added:?}");
    assert!(w.state().status.starts_with("Text added on page 1"), "{}", w.state().status);
    assert_eq!(w.state().undo_redo_labels().0.as_deref(), Some("added text"));

    // A signature is drawn in the pad, then placed with a click.
    click(&mut w, "Signature");
    w.state_mut().add.pen = 3.0;
    let pad = w.get_by_label("Signature pad").rect();
    drag(&mut w, pad.left_center() + egui::vec2(20.0, 0.0), pad.right_center() - egui::vec2(20.0, 0.0));
    assert_eq!(w.state().add.signature.len(), 1, "one stroke in the pad");
    assert!(!doc(&w).edited() || w.state().undo_redo_labels().0.as_deref() == Some("added text"));
    click_at(&mut w, at(300.0, 440.0));
    assert_eq!(w.state().undo_redo_labels().0.as_deref(), Some("signature"));
    // The stroke was a level line; placed 160 pt wide and centred on the click.
    assert!(
        share_of_pixels(&doc(&w).bytes, 1, (225.0, 439.5, 150.0, 1.0), is_dark) > 0.9,
        "the ink is on the page"
    );
    assert!(
        share_of_pixels(&doc(&w).bytes, 1, (225.0, 450.0, 150.0, 10.0), is_dark) < 0.01,
        "and only there"
    );

    // A picture is chosen from disk, then placed with a click.
    click(&mut w, "Picture");
    click(&mut w, "Choose picture…");
    assert!(w.state().add.picture.is_none(), "cancelling the picker chooses nothing");
    shell
        .0
        .borrow_mut()
        .image
        .push_back(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets/icon-256.png"));
    click(&mut w, "Choose picture…");
    assert_eq!(w.state().add.picture.as_ref().map(|(_, size)| *size), Some((256, 256)));
    w.state_mut().add.picture_width = 100.0;
    click_at(&mut w, at(450.0, 520.0));
    assert_eq!(w.state().undo_redo_labels().0.as_deref(), Some("picture"));
    let not_paper = |r: u8, g: u8, b: u8| r < 235 || g < 235 || b < 235;
    assert!(
        share_of_pixels(&doc(&w).bytes, 1, (410.0, 480.0, 80.0, 80.0), not_paper) > 0.3,
        "the picture is drawn"
    );

    // Freehand ink follows a drag.
    click(&mut w, "Draw");
    drag(&mut w, at(100.0, 430.0), at(200.0, 430.0));
    assert_eq!(w.state().undo_redo_labels().0.as_deref(), Some("drawing"));
    assert!(
        share_of_pixels(&doc(&w).bytes, 1, (105.0, 429.5, 90.0, 1.0), is_dark) > 0.9,
        "the stroke is on the page"
    );

    // Each addition is one step back.
    for _ in 0..4 {
        click(&mut w, "Undo");
    }
    assert!(!doc(&w).edited());
    assert!(!text_runs(&doc(&w).doc, 1).unwrap().iter().any(|r| r.text == "Approved"));

    // And everything comes back, then reaches the file.
    for _ in 0..4 {
        click(&mut w, "Redo");
    }
    click(&mut w, "Save");
    let saved = load(&file).unwrap();
    assert!(text_runs(&saved, 1).unwrap().iter().any(|r| r.text == "Approved"));
    let bytes = std::fs::read(&file).unwrap();
    assert!(share_of_pixels(&bytes, 1, (225.0, 439.5, 150.0, 1.0), is_dark) > 0.9);
}

// -------------------------------------------------------------- screenshots

/// Renders the window off-screen into PNG files — how the README screenshot
/// is made, and a way to look at every state of the UI without touching a
/// desktop. Not part of the normal test run: it needs a GPU-backed renderer
/// that the project does not otherwise depend on.
///
/// To run it, temporarily change the dev-dependency in this crate's
/// `Cargo.toml` to
/// `egui_kittest = { version = "0.35", features = ["eframe", "wgpu", "snapshot"] }`,
/// then (in a scratch target directory, so the normal build cache survives):
///
/// ```text
/// RUSTFLAGS="--cfg pdfaxe_shots" PDFAXE_SHOTS_DIR=<folder> ///     cargo test --release -p pdfaxe-app --target-dir <scratch> -- screenshots
/// ```
///
/// and do not commit the `Cargo.toml` / `Cargo.lock` change.
#[cfg(pdfaxe_shots)]
#[test]
fn screenshots() {
    let out =
        PathBuf::from(std::env::var("PDFAXE_SHOTS_DIR").expect("set PDFAXE_SHOTS_DIR to an output folder"));
    std::fs::create_dir_all(&out).unwrap();
    let shot = |w: &mut Window, name: &str| {
        w.run();
        w.render().expect("the window renders").save(out.join(format!("{name}.png"))).unwrap();
    };
    let sb = Sandbox::new("shots");
    let file = sb.copy("sample-a.pdf");
    let locked = sb.copy("encrypted-user-aes256.pdf");
    let shell = ScriptedShell::default();
    let large = egui::vec2(1440.0, 900.0);

    let mut w = launch_sized(&shell, &[], large);
    shot(&mut w, "welcome");
    menu(&mut w, "Help", "About PDFAxe");
    shot(&mut w, "about");

    let mut w = launch_sized(&shell, &["--dark"], large);
    shot(&mut w, "welcome-dark");

    let mut w = launch_sized(&shell, &[arg(&file)], large);
    shot(&mut w, "document");
    click(&mut w, "File");
    shot(&mut w, "menu-file");
    click(&mut w, "File");
    click(&mut w, "Edit");
    shot(&mut w, "menu-edit");

    let mut w = launch_sized(&shell, &[arg(&file), "--edit"], large);
    let (_, run) = secret_run(&doc(&w).doc, 1);
    let at = run_screen_rect(&w, 1, &run).center();
    click_at(&mut w, at);
    shot(&mut w, "edit-text");

    let mut w = launch_sized(&shell, &[arg(&file), "--redact"], large);
    let target = run_screen_rect(&w, 1, &run).expand(6.0);
    drag(&mut w, target.min, target.max);
    shot(&mut w, "redact-unburned");
    click(&mut w, "Burn 1 box(es)");
    shot(&mut w, "redact-burned");

    let mut w = launch_sized(&shell, &[arg(&file), "--dark", "--edit"], large);
    click_at(&mut w, at);
    shot(&mut w, "edit-text-dark");

    let mut w = launch_sized(&shell, &[arg(&file), "--watermark"], large);
    shot(&mut w, "watermark-dialog");

    let form = sb.copy("sample-form.pdf");
    let mut w = launch_sized(&shell, &[arg(&form), "--form"], large);
    w.state_mut().set_form_values(vec![
        ("applicant.agrees".to_owned(), "Yes".to_owned()),
        ("applicant.color".to_owned(), "Green".to_owned()),
    ]);
    w.run();
    let name = field_screen_rect(&w, "applicant.name");
    click_at(&mut w, name.center());
    w.get_by(field_editor("name")).type_text("Ada Lovelace");
    shot(&mut w, "form");
    let mut w = launch_sized(&shell, &[arg(&form), "--form", "--dark"], large);
    shot(&mut w, "form-dark");
    let mut w = launch_sized(&shell, &[arg(&file), "--form"], large);
    shot(&mut w, "form-none");

    let mut w = launch_sized(&shell, &[arg(&file), "--add"], large);
    w.state_mut().add.text = "Approved 6 Dec 2026
A. Lovelace"
        .to_owned();
    w.run();
    let page = page_rect(&w, 1);
    w.hover_at(page.left_top() + egui::vec2(180.0, 420.0));
    shot(&mut w, "add-text");
    click(&mut w, "Signature");
    let pad = w.get_by_label("Signature pad").rect();
    // A loop and a tail, as a pen would leave them.
    let pen: Vec<egui::Pos2> = (0..=40)
        .map(|i| {
            let t = i as f32 / 40.0;
            let swing = (t * std::f32::consts::TAU * 2.0).sin();
            pad.left_center() + egui::vec2(30.0 + t * (pad.width() - 60.0), swing * 28.0 * (1.0 - t * 0.6))
        })
        .collect();
    w.hover_at(pen[0]);
    w.drag_at(pen[0]);
    for point in &pen[1..] {
        w.hover_at(*point);
        w.step();
    }
    w.drop_at(pen[40]);
    w.run();
    click_at(&mut w, page.left_top() + egui::vec2(260.0, 520.0));
    w.hover_at(page.left_top() + egui::vec2(520.0, 600.0));
    shot(&mut w, "add-signature");
    let mut w = launch_sized(&shell, &[arg(&file), "--add", "--dark"], large);
    click(&mut w, "Picture");
    shot(&mut w, "add-picture-dark");

    let mut w = launch_sized(&shell, &[arg(&locked)], large);
    shot(&mut w, "password");

    let mut w = launch_sized(&shell, &[arg(&file)], large);
    click_nth(&mut w, "Delete", 0);
    w.state_mut().panic_next_frame = true;
    w.step();
    shot(&mut w, "recovery");

    // The smallest window the app allows: everything must still fit.
    let mut w = launch_sized(&shell, &[arg(&file), "--redact"], egui::vec2(820.0, 520.0));
    shot(&mut w, "minimum-size");
    let mut w = launch_sized(&shell, &[arg(&file), "--add"], egui::vec2(820.0, 520.0));
    click(&mut w, "Signature");
    shot(&mut w, "minimum-size-add");
}
