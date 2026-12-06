//! Damaged input must be an ordinary error - never a panic, a hang or a
//! crash.
//!
//! Every fixture is damaged a few hundred different ways (bytes flipped,
//! numbers changed, references pointed somewhere else, pieces cut out,
//! repeated or swapped, keywords broken, the file cut short), and each
//! damaged copy goes through the whole engine: open, read text, draw, save,
//! stamp, scrub, edit, fill, flatten, add, redact.
//!
//! The damage is seeded, so a failure names its case and can be replayed:
//!
//! ```text
//! PDFAXE_MUTATION_ONLY=sample-a.pdf:plain:17 cargo test --release -p pdfaxe-core --test damaged_input -- --nocapture
//! ```
//!
//! (that also writes the damaged file next to the system temp folder so it
//! can be opened by hand). `PDFAXE_MUTANTS=5000` runs more cases per fixture.
//!
//! The corpus runner (`examples/corpus.rs`) does the same job on real-world
//! files, one process per file; this test is the part that runs on every
//! commit.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pdfaxe_core::lopdf::Document;
use pdfaxe_core::render::render_page_rgba_within;
use pdfaxe_core::text::{edit_run, text_runs};
use pdfaxe_core::{
    add_ink, add_text, assemble, extract_text, flatten_form, form_fields, info, open_bytes, open_error,
    page_numbers, page_views, redact_pages, rotate_pages, set_field, strip_metadata, watermark, FieldKind,
    OpenError, PageSel, RedactOpts, RedactRect, StampOpts,
};

/// (file, password that opens it).
const FIXTURES: [(&str, Option<&str>); 5] = [
    ("sample-a.pdf", None),
    ("sample-b.pdf", None),
    ("sample-form.pdf", None),
    ("encrypted-owner-rc4.pdf", None),
    ("encrypted-user-aes256.pdf", Some("open-sesame")),
];

/// One damaged file may take this long to go through every stage.
const CASE_LIMIT: Duration = Duration::from_secs(60);
/// One page may take this long to draw; a damaged page that takes longer
/// counts as a hang.
const DRAW_LIMIT: Duration = Duration::from_secs(15);

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next() % n as u64) as usize
        }
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

/// Start and end of every run of ASCII digits.
fn numbers(bytes: &[u8]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            out.push((start, i));
        } else {
            i += 1;
        }
    }
    out
}

/// Start and end of the object number of every `N G R` reference.
fn references(bytes: &[u8]) -> Vec<(usize, usize)> {
    let runs = numbers(bytes);
    runs.windows(2)
        .filter(|pair| {
            let (first, second) = (pair[0], pair[1]);
            bytes.get(first.1) == Some(&b' ')
                && second.0 == first.1 + 1
                && bytes.get(second.1) == Some(&b' ')
                && bytes.get(second.1 + 1) == Some(&b'R')
        })
        .map(|pair| pair[0])
        .collect()
}

fn find_all(bytes: &[u8], needle: &[u8]) -> Vec<usize> {
    if needle.is_empty() || bytes.len() < needle.len() {
        return Vec::new();
    }
    (0..=bytes.len() - needle.len()).filter(|&i| &bytes[i..i + needle.len()] == needle).collect()
}

const KEYWORDS: [&[u8]; 22] = [
    b"/Kids",
    b"/Count",
    b"/Parent",
    b"/Type",
    b"/Pages",
    b"/Page",
    b"/Root",
    b"/Size",
    b"/Prev",
    b"/Length",
    b"/Filter",
    b"/Contents",
    b"/Resources",
    b"/MediaBox",
    b"/Rotate",
    b"/Font",
    b"/Annots",
    b"/AcroForm",
    b"/Fields",
    b"/Encrypt",
    b"endobj",
    b"stream",
];

const ODD_NUMBERS: [&[u8]; 10] = [
    b"0",
    b"-1",
    b"1",
    b"65535",
    b"65536",
    b"2147483648",
    b"4294967296",
    b"99999999999999999999",
    b"1e9",
    b"0.0001",
];

/// Damage `bytes` in one to three ways.
fn damage(original: &[u8], rng: &mut Rng) -> Vec<u8> {
    let mut bytes = original.to_vec();
    for _ in 0..1 + rng.below(3) {
        if bytes.len() < 16 {
            break;
        }
        match rng.below(10) {
            0 => {
                for _ in 0..1 + rng.below(8) {
                    let at = rng.below(bytes.len());
                    bytes[at] ^= 1 << rng.below(8);
                }
            }
            1 => {
                let at = rng.below(bytes.len());
                bytes.truncate(at.max(8));
            }
            2 => {
                let at = rng.below(bytes.len());
                let len = (1 + rng.below(200)).min(bytes.len() - at);
                bytes.drain(at..at + len);
            }
            3 => {
                let at = rng.below(bytes.len());
                let len = (1 + rng.below(300)).min(bytes.len() - at);
                let piece = bytes[at..at + len].to_vec();
                let to = rng.below(bytes.len());
                bytes.splice(to..to, piece);
            }
            4 | 5 => {
                let runs = numbers(&bytes);
                if !runs.is_empty() {
                    let (start, end) = *rng.pick(&runs);
                    let new: Vec<u8> = if rng.below(2) == 0 {
                        rng.pick(&ODD_NUMBERS).to_vec()
                    } else {
                        rng.below(400).to_string().into_bytes()
                    };
                    bytes.splice(start..end, new);
                }
            }
            6 | 7 => {
                // Point one reference at whatever another one points to:
                // this is how page trees and field trees get loops.
                let refs = references(&bytes);
                if refs.len() >= 2 {
                    let (from_start, from_end) = *rng.pick(&refs);
                    let (to_start, to_end) = *rng.pick(&refs);
                    let target = bytes[to_start..to_end].to_vec();
                    bytes.splice(from_start..from_end, target);
                }
            }
            8 => {
                let keyword = *rng.pick(&KEYWORDS);
                let found = find_all(&bytes, keyword);
                if !found.is_empty() {
                    let at = *rng.pick(&found);
                    let other = if rng.below(3) == 0 { &b""[..] } else { *rng.pick(&KEYWORDS) };
                    bytes.splice(at..at + keyword.len(), other.to_vec());
                }
            }
            _ => {
                let a = rng.below(bytes.len());
                let b = rng.below(bytes.len());
                let len = (1 + rng.below(120)).min(bytes.len() - a.max(b));
                for i in 0..len {
                    bytes.swap(a + i, b + i);
                }
            }
        }
    }
    bytes
}

static LAST_PANIC: Mutex<String> = Mutex::new(String::new());

fn last_panic() -> String {
    LAST_PANIC.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Run one stage. An error is fine; a panic is recorded.
fn stage<T>(name: &str, problems: &mut Vec<String>, f: impl FnOnce() -> anyhow::Result<T>) -> Option<T> {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(Ok(value)) => Some(value),
        Ok(Err(_)) => None,
        Err(_) => {
            problems.push(format!("{name} panicked: {}", last_panic()));
            None
        }
    }
}

fn written(doc: &mut Document) -> anyhow::Result<Arc<Vec<u8>>> {
    let mut out = Vec::new();
    doc.save_to(&mut out)?;
    Ok(Arc::new(out))
}

/// Draw page 1. A page that does not draw is fine; one that never finishes
/// is not.
fn draw(name: &str, bytes: &Arc<Vec<u8>>, problems: &mut Vec<String>) {
    let outcome = catch_unwind(AssertUnwindSafe(|| render_page_rgba_within(bytes, 1, 160, DRAW_LIMIT)));
    match outcome {
        Ok(Ok(_)) => {}
        Ok(Err(e)) => {
            let text = format!("{e:#}");
            if text.contains("took longer") {
                problems.push(format!("{name}: drawing did not finish in {} s", DRAW_LIMIT.as_secs()));
            }
        }
        Err(_) => problems.push(format!("{name}: drawing panicked: {}", last_panic())),
    }
}

/// Put one (damaged) file through every part of the engine and return what
/// went wrong in a way that is never acceptable, and whether the file
/// opened at all (so the later stages ran).
fn exercise(raw: Vec<u8>, password: Option<&str>) -> (Vec<String>, bool) {
    let mut problems = Vec::new();
    let opened = exercise_into(raw, password, &mut problems);
    (problems, opened)
}

fn exercise_into(raw: Vec<u8>, password: Option<&str>, p: &mut Vec<String>) -> bool {
    let raw_shared = Arc::new(raw.clone());
    draw("the raw file", &raw_shared, p);

    let opened = stage("open", p, || match open_bytes(raw.clone(), None) {
        Err(e) if matches!(open_error(&e), Some(OpenError::PasswordRequired)) => {
            open_bytes(raw.clone(), password)
        }
        other => other,
    });
    let Some(opened) = opened else { return false };
    let doc = opened.doc;
    let bytes = Arc::new(opened.bytes);
    let pages = stage("info", p, || Ok(info(&doc).pages)).unwrap_or(0);
    if pages == 0 {
        return false;
    }
    draw("the opened file", &bytes, p);
    stage("page geometry", p, || Ok(page_views(&doc)));
    stage("text", p, || {
        for page in [1, pages] {
            text_runs(&doc, page)?;
            extract_text(&doc, page)?;
        }
        Ok(())
    });

    let saved = stage("save", p, || {
        // Only the first pages of a file whose damaged page count is absurd.
        let sels: Vec<PageSel> = (1..=pages.min(40)).map(PageSel::plain).collect();
        let mut out = assemble(vec![(doc.clone(), sels)])?;
        written(&mut out)
    });
    if let Some(saved) = saved {
        stage("reopen", p, || open_bytes(saved.to_vec(), None).map(|_| ()));
        draw("the saved file", &saved, p);
    }

    stage("stamp", p, || {
        let mut d = doc.clone();
        watermark(&mut d, &[1], "DAMAGED", &StampOpts::default())?;
        page_numbers(&mut d, "{page} / {total}", &StampOpts { size: 10.0, ..Default::default() })?;
        rotate_pages(&mut d, &[1], 90)?;
        written(&mut d).map(|_| ())
    });
    stage("scrub", p, || {
        let mut d = doc.clone();
        strip_metadata(&mut d);
        written(&mut d).map(|_| ())
    });
    stage("edit", p, || {
        let runs = text_runs(&doc, 1)?;
        let Some(run) = runs.iter().find(|r| r.editable && r.text.trim().chars().count() >= 3) else {
            return Ok(());
        };
        let mut d = doc.clone();
        edit_run(&mut d, 1, run, &format!("{} edited", run.text.trim_end()))?;
        written(&mut d).map(|_| ())
    });
    stage("add", p, || {
        let mut d = doc.clone();
        add_text(&mut d, 1, (72.0, 200.0), "Added\ntext", 12.0, [0.0, 0.0, 0.0])?;
        add_ink(&mut d, 1, &[vec![(60.0, 60.0), (90.0, 80.0), (120.0, 60.0)]], 1.5, [0.0, 0.0, 0.5])?;
        let out = written(&mut d)?;
        text_runs(&d, 1)?;
        Ok(out)
    });

    let fields = stage("fields", p, || Ok(form_fields(&doc))).unwrap_or_default();
    if !fields.is_empty() {
        stage("fill", p, || {
            let mut d = doc.clone();
            for field in fields.iter().filter(|f| f.fillable()).take(40) {
                let value = match field.kind {
                    FieldKind::Text => "Damaged 42".to_owned(),
                    FieldKind::Checkbox => "yes".to_owned(),
                    _ => field.options.first().cloned().unwrap_or_default(),
                };
                // A refusal is an answer; only a panic is a problem.
                let _ = set_field(&mut d, &field.name, &value);
            }
            form_fields(&d);
            written(&mut d).map(|_| ())
        });
        stage("flatten", p, || {
            let mut d = doc.clone();
            flatten_form(&mut d)?;
            written(&mut d).map(|_| ())
        });
    }

    stage("redact", p, || {
        let mut d = doc.clone();
        let jobs = vec![(1u32, vec![RedactRect { x: 20.0, y: 20.0, w: 80.0, h: 40.0 }])];
        redact_pages(&mut d, &jobs, &RedactOpts { dpi: 72.0, strip_metadata: true, prune_bookmarks: true })?;
        written(&mut d).map(|_| ())
    });
    true
}

/// The fixture with its streams stored uncompressed, so that damage reaches
/// page content and not only the wrapping around it.
fn unpacked(raw: &[u8]) -> Option<Vec<u8>> {
    let mut doc = Document::load_mem(raw).ok()?;
    if doc.is_encrypted() {
        return None;
    }
    doc.decompress();
    let mut out = Vec::new();
    doc.save_to(&mut out).ok()?;
    Some(out)
}

fn seed_for(fixture: usize, variant: usize, case: usize) -> u64 {
    0x9E37_79B9_7F4A_7C15u64
        .wrapping_mul(case as u64 + 1)
        .wrapping_add(((fixture as u64) << 40) | ((variant as u64) << 32))
        | 1
}

#[test]
fn damaged_files_are_errors_never_crashes() {
    // Panic text is kept for the report instead of being printed 900 times.
    std::panic::set_hook(Box::new(|info| {
        let location = info.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
        let message = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_owned()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "panic".to_owned()
        };
        *LAST_PANIC.lock().unwrap_or_else(|e| e.into_inner()) = format!("{message} @ {location}");
    }));

    let per_variant: usize = std::env::var("PDFAXE_MUTANTS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(if cfg!(debug_assertions) { 12 } else { 120 });
    let only = std::env::var("PDFAXE_MUTATION_ONLY").ok();
    let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures");

    // Cases run on their own thread with a deep stack: a damaged file must
    // not be able to stall the test, and the main thread keeps watch.
    let (report, reports) = mpsc::channel::<(String, (Vec<String>, bool))>();
    let (ask, asks) = mpsc::channel::<(String, Vec<u8>, Option<&'static str>)>();
    std::thread::Builder::new()
        .name("damaged-input".into())
        .stack_size(256 * 1024 * 1024)
        .spawn(move || {
            for (name, bytes, password) in asks {
                let problems = exercise(bytes, password);
                if report.send((name, problems)).is_err() {
                    return;
                }
            }
        })
        .expect("worker thread");

    let mut failures: Vec<String> = Vec::new();
    let (mut ran, mut opened) = (0usize, 0usize);
    'all: for (fixture_no, (file, password)) in FIXTURES.iter().enumerate() {
        let raw = std::fs::read(fixtures.join(file)).unwrap_or_else(|e| panic!("fixture {file}: {e}"));
        let mut variants: Vec<(&str, Vec<u8>)> = vec![("plain", raw.clone())];
        if let Some(open) = unpacked(&raw) {
            variants.push(("unpacked", open));
        }
        for (variant_no, (variant, original)) in variants.iter().enumerate() {
            // The untouched file first: the pipeline itself must be clean.
            for case in 0..=per_variant {
                let name = format!("{file}:{variant}:{case}");
                if only.as_ref().is_some_and(|o| *o != name) {
                    continue;
                }
                let bytes = if case == 0 {
                    original.clone()
                } else {
                    damage(original, &mut Rng(seed_for(fixture_no, variant_no, case)))
                };
                if only.is_some() {
                    let dump = std::env::temp_dir().join("pdfaxe-damaged-case.pdf");
                    let _ = std::fs::write(&dump, &bytes);
                    println!("{name}: {} bytes, written to {}", bytes.len(), dump.display());
                }
                ask.send((name.clone(), bytes, *password)).expect("worker is alive");
                match reports.recv_timeout(CASE_LIMIT) {
                    Ok((_, (problems, did_open))) => {
                        ran += 1;
                        opened += usize::from(did_open);
                        failures.extend(problems.into_iter().map(|p| format!("{name}: {p}")));
                    }
                    Err(_) => {
                        failures.push(format!("{name}: did not finish in {} s", CASE_LIMIT.as_secs()));
                        // The worker is stuck in that case; nothing more can run.
                        break 'all;
                    }
                }
            }
        }
    }
    let _ = std::panic::take_hook();
    assert!(ran > 0, "no case ran (check PDFAXE_MUTATION_ONLY)");
    println!("{ran} damaged files, {opened} of them still opened and went through every stage");
    // Damage that only ever produces unopenable files would test nothing
    // past the parser.
    assert!(
        only.is_some() || opened * 5 >= ran,
        "only {opened} of {ran} damaged files opened - the damage is too crude"
    );
    assert!(
        failures.is_empty(),
        "{} problem(s) in {ran} damaged files:\n  {}\n\nreplay one with PDFAXE_MUTATION_ONLY=<file:variant:case>",
        failures.len(),
        failures.join("\n  ")
    );
}
