//! Corpus runner: push a folder of real-world PDFs through the engine and
//! report everything that panics, hangs, crashes, or comes out worse than it
//! went in.
//!
//! ```text
//! cargo run --release -p pdfaxe-core --example corpus -- <folder> [--jobs N] [--timeout SECS] [--report FILE]
//! ```
//!
//! Each file runs in its own child process (this same program with
//! `--one <file>`), so a stack overflow or an endless loop costs one file,
//! not the run. A file passes when every stage either succeeds or fails with
//! an ordinary error; what the run is hunting for is:
//!
//! - `PANIC`   — a stage panicked (the app would survive it, but it is a bug),
//! - `CRASH`   — the process died (stack overflow, abort),
//! - `TIMEOUT` — a stage did not finish,
//! - `WORSE`   — the input opened and rendered, but what PDFAxe wrote from it
//!   no longer opens, lost pages, or no longer renders.
//!
//! Good public corpora: the pdf.js test suite (`test/pdfs`), the qpdf and
//! poppler test files, and the veraPDF corpus.

use std::collections::BTreeMap;
use std::io::Write;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pdfaxe_core::lopdf::Document;
use pdfaxe_core::render::render_page_rgba;
use pdfaxe_core::text::{edit_run, text_runs};
use pdfaxe_core::{
    assemble, extract_text, flatten_form, form_fields, info, open_bytes, open_error, page_numbers,
    redact_pages, set_field, strip_metadata, watermark, FieldKind, OpenError, PageSel, RedactOpts,
    RedactRect, StampOpts,
};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--one") {
        let path = args.get(1).expect("--one needs a file");
        one_file(Path::new(path));
        return;
    }
    let mut folder: Option<PathBuf> = None;
    let mut jobs = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    let mut timeout = Duration::from_secs(60);
    let mut report: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--jobs" => {
                jobs = args.get(i + 1).and_then(|v| v.parse().ok()).expect("--jobs N");
                i += 1;
            }
            "--timeout" => {
                timeout = Duration::from_secs(
                    args.get(i + 1).and_then(|v| v.parse().ok()).expect("--timeout SECS"),
                );
                i += 1;
            }
            "--report" => {
                report = Some(PathBuf::from(args.get(i + 1).expect("--report FILE")));
                i += 1;
            }
            other => folder = Some(PathBuf::from(other)),
        }
        i += 1;
    }
    let Some(folder) = folder else {
        eprintln!("usage: corpus <folder> [--jobs N] [--timeout SECS] [--report FILE]");
        std::process::exit(2);
    };
    let failed = whole_folder(&folder, jobs.max(1), timeout, report.as_deref());
    std::process::exit(if failed { 1 } else { 0 });
}

// ------------------------------------------------------------------ child

/// Run every stage on one file, printing one line per stage.
fn one_file(path: &Path) {
    // Panic messages go to stdout as part of the stage line; keep stderr quiet.
    static LAST_PANIC: Mutex<String> = Mutex::new(String::new());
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

    /// Run a stage; print `STAGE name ok|err|PANIC detail`. Returns the value on success.
    fn stage<T>(name: &str, f: impl FnOnce() -> anyhow::Result<T>) -> Option<T> {
        println!("BEGIN {name}");
        let _ = std::io::stdout().flush();
        let started = Instant::now();
        let result = catch_unwind(AssertUnwindSafe(f));
        println!("TIME {name} {}", started.elapsed().as_millis());
        let out = match result {
            Ok(Ok(v)) => {
                println!("STAGE {name} ok");
                Some(v)
            }
            Ok(Err(e)) => {
                println!("STAGE {name} err {}", one_line(&format!("{e:#}")));
                None
            }
            Err(_) => {
                let what = LAST_PANIC.lock().unwrap_or_else(|e| e.into_inner()).clone();
                println!("STAGE {name} PANIC {}", one_line(&what));
                None
            }
        };
        let _ = std::io::stdout().flush();
        out
    }

    let Ok(raw) = std::fs::read(path) else {
        println!("STAGE read err unreadable file");
        return;
    };

    let opened = stage("open", || match open_bytes(raw.clone(), None) {
        Ok(o) => Ok(Some(o)),
        Err(e) if matches!(open_error(&e), Some(OpenError::PasswordRequired)) => {
            println!("NOTE locked");
            Ok(None)
        }
        Err(e) => Err(e),
    });
    // The renderer is independent of the parser: try it on the raw file even
    // when the document did not open, to tell "broken file" from "our gap".
    let raw_renders = stage("render-raw", || render_page_rgba(&raw, 1, 300).map(|_| ())).is_some();
    let Some(Some(opened)) = opened else {
        if raw_renders {
            println!("NOTE renders-but-does-not-open");
        }
        return;
    };
    let doc = opened.doc;
    let bytes = opened.bytes;
    let pages = info(&doc).pages;
    println!("NOTE pages {pages}");
    let sample: Vec<u32> = [1, 2, pages]
        .into_iter()
        .filter(|p| *p >= 1 && *p <= pages)
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();

    let rendered_before = stage("render", || render_page_rgba(&bytes, 1, 300).map(|_| ())).is_some();
    stage("text", || {
        for &p in &sample {
            text_runs(&doc, p)?;
            extract_text(&doc, p)?;
        }
        Ok(())
    });

    // Rewrite: what Save does. The result must still be the same document.
    let rewritten = stage("assemble", || {
        let sels: Vec<PageSel> = (1..=pages).map(PageSel::plain).collect();
        let mut out = assemble(vec![(doc.clone(), sels)])?;
        let mut buf = Vec::new();
        out.save_to(&mut buf)?;
        Ok(buf)
    });
    if let Some(buf) = rewritten {
        let reopened = stage("reopen", || {
            let again = open_bytes(buf.clone(), None)?;
            let got = info(&again.doc).pages;
            anyhow::ensure!(got == pages, "page count changed: {pages} -> {got}");
            Ok(())
        });
        if reopened.is_none() {
            println!("NOTE WORSE rewritten file does not reopen intact");
        }
        let renders_after =
            stage("render-rewritten", || render_page_rgba(&buf, 1, 300).map(|_| ())).is_some();
        if rendered_before && !renders_after {
            println!("NOTE WORSE rewritten file no longer renders");
        }
    }

    let serialize = |d: &mut Document| -> anyhow::Result<Vec<u8>> {
        let mut buf = Vec::new();
        d.save_to(&mut buf)?;
        Ok(buf)
    };

    stage("stamp", || {
        let mut d = doc.clone();
        watermark(&mut d, &[1], "CORPUS", &StampOpts::default())?;
        page_numbers(&mut d, "{page} / {total}", &StampOpts { size: 10.0, ..Default::default() })?;
        let buf = serialize(&mut d)?;
        if rendered_before {
            render_page_rgba(&buf, 1, 300)
                .map_err(|e| anyhow::anyhow!("stamped page no longer renders: {e:#}"))?;
        }
        Ok(())
    });

    stage("scrub", || {
        let mut d = doc.clone();
        strip_metadata(&mut d);
        serialize(&mut d).map(|_| ())
    });

    stage("edit", || {
        let runs = text_runs(&doc, 1)?;
        let Some(run) = runs.iter().find(|r| r.editable && r.text.trim().chars().count() >= 3) else {
            println!("NOTE no-editable-text");
            return Ok(());
        };
        let mut d = doc.clone();
        let new_text = format!("{} edited", run.text.trim_end());
        edit_run(&mut d, 1, run, &new_text)?;
        let buf = serialize(&mut d)?;
        let again = open_bytes(buf.clone(), None)?;
        text_runs(&again.doc, 1)?;
        if rendered_before {
            render_page_rgba(&buf, 1, 300)
                .map_err(|e| anyhow::anyhow!("edited page no longer renders: {e:#}"))?;
        }
        Ok(())
    });

    let fields = stage("fields", || Ok(form_fields(&doc))).unwrap_or_default();
    if !fields.is_empty() {
        println!("NOTE fields {}", fields.len());
        stage("fill", || {
            let mut d = doc.clone();
            let (mut set, mut refused) = (0usize, 0usize);
            for field in fields.iter().filter(|f| f.fillable()) {
                let value = match field.kind {
                    FieldKind::Text => match field.max_len {
                        Some(n) => "Corpus 42".chars().take(n).collect(),
                        None if field.multiline => {
                            "Corpus 42 fills this field with enough words to wrap.\nTwice.".to_owned()
                        }
                        None => "Corpus 42".to_owned(),
                    },
                    FieldKind::Checkbox => "yes".to_owned(),
                    _ => field.options.first().cloned().unwrap_or_default(),
                };
                match set_field(&mut d, &field.name, &value) {
                    Ok(()) => set += 1,
                    Err(e) => {
                        refused += 1;
                        if refused <= 2 {
                            println!(
                                "NOTE fill-refused {}",
                                one_line(&format!("{} = {value:?}: {e:#}", field.name))
                            );
                        }
                    }
                }
            }
            println!("NOTE filled {set} refused {refused}");
            // What was set must read back, survive a save, and still draw.
            let after = form_fields(&d);
            anyhow::ensure!(
                after.len() == fields.len(),
                "field count changed: {} -> {}",
                fields.len(),
                after.len()
            );
            let buf = serialize(&mut d)?;
            let again = open_bytes(buf.clone(), None)?;
            anyhow::ensure!(form_fields(&again.doc).len() == fields.len(), "fields lost on save");
            let page =
                fields.iter().flat_map(|f| f.widgets.iter()).map(|w| w.page).find(|p| *p >= 1).unwrap_or(1);
            if rendered_before {
                render_page_rgba(&buf, page, 300)
                    .map_err(|e| anyhow::anyhow!("filled page no longer renders: {e:#}"))?;
            }
            let sels: Vec<PageSel> = (1..=pages).map(PageSel::plain).collect();
            let mut saved = assemble(vec![(d.clone(), sels)])?;
            let through_save = serialize(&mut saved)?;
            let reopened = open_bytes(through_save, None)?;
            anyhow::ensure!(
                form_fields(&reopened.doc).len() == fields.len(),
                "fields lost through the save path: {} -> {}",
                fields.len(),
                form_fields(&reopened.doc).len()
            );
            Ok(())
        });
        stage("flatten", || {
            let mut d = doc.clone();
            flatten_form(&mut d)?;
            anyhow::ensure!(form_fields(&d).is_empty(), "fields remain after flattening");
            let buf = serialize(&mut d)?;
            open_bytes(buf.clone(), None)?;
            if rendered_before {
                render_page_rgba(&buf, 1, 300)
                    .map_err(|e| anyhow::anyhow!("flattened page no longer renders: {e:#}"))?;
            }
            Ok(())
        });
    }

    if rendered_before {
        stage("redact", || {
            let mut d = doc.clone();
            let jobs = vec![(1u32, vec![RedactRect { x: 20.0, y: 20.0, w: 80.0, h: 40.0 }])];
            let opts = RedactOpts { dpi: 72.0, strip_metadata: true, prune_bookmarks: true };
            redact_pages(&mut d, &jobs, &opts)?;
            let buf = serialize(&mut d)?;
            render_page_rgba(&buf, 1, 300)
                .map_err(|e| anyhow::anyhow!("redacted page no longer renders: {e:#}"))?;
            anyhow::ensure!(text_runs(&d, 1)?.is_empty(), "text survived on a burned page");
            Ok(())
        });
    }
    println!("DONE");
}

fn one_line(s: &str) -> String {
    let flat: String = s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    flat.chars().take(300).collect()
}

// ----------------------------------------------------------------- parent

#[derive(Default)]
struct Outcome {
    /// (stage, kind, detail) for every stage that did not end `ok`.
    problems: Vec<(String, String, String)>,
    notes: Vec<String>,
    finished: bool,
    /// Milliseconds per finished stage.
    times: Vec<(String, u128)>,
    timed_out_in: Option<String>,
    crashed_in: Option<(String, String)>,
    millis: u128,
}

fn run_child(exe: &Path, file: &Path, timeout: Duration) -> Outcome {
    let started = Instant::now();
    let mut out = Outcome::default();
    let tmp = std::env::temp_dir().join(format!(
        "pdfaxe-corpus-{}-{:?}.out",
        std::process::id(),
        std::thread::current().id()
    ));
    let Ok(sink) = std::fs::File::create(&tmp) else {
        out.crashed_in = Some(("spawn".into(), "no temp file".into()));
        return out;
    };
    let child =
        Command::new(exe).arg("--one").arg(file).stdout(Stdio::from(sink)).stderr(Stdio::null()).spawn();
    let Ok(mut child) = child else {
        out.crashed_in = Some(("spawn".into(), "could not start".into()));
        return out;
    };
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if started.elapsed() > timeout => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(15)),
            Err(_) => break None,
        }
    };
    let text = std::fs::read_to_string(&tmp).unwrap_or_default();
    let _ = std::fs::remove_file(&tmp);
    let mut current = String::from("start");
    for line in text.lines() {
        if let Some(name) = line.strip_prefix("BEGIN ") {
            current = name.to_owned();
        } else if let Some(rest) = line.strip_prefix("STAGE ") {
            let mut parts = rest.splitn(3, ' ');
            let (name, kind, detail) =
                (parts.next().unwrap_or(""), parts.next().unwrap_or(""), parts.next().unwrap_or(""));
            if kind != "ok" {
                out.problems.push((name.to_owned(), kind.to_owned(), detail.to_owned()));
            }
            current = format!("after {name}");
        } else if let Some(rest) = line.strip_prefix("TIME ") {
            if let Some((name, ms)) = rest.split_once(' ') {
                out.times.push((name.to_owned(), ms.parse().unwrap_or(0)));
            }
        } else if let Some(note) = line.strip_prefix("NOTE ") {
            out.notes.push(note.to_owned());
        } else if line == "DONE" {
            out.finished = true;
        }
    }
    match status {
        None => out.timed_out_in = Some(current),
        Some(s) if !s.success() => out.crashed_in = Some((current, format!("{s}"))),
        Some(_) => {}
    }
    out.millis = started.elapsed().as_millis();
    out
}

/// Returns true when anything in the hunted categories was found.
fn whole_folder(folder: &Path, jobs: usize, timeout: Duration, report: Option<&Path>) -> bool {
    let mut files: Vec<PathBuf> = Vec::new();
    let mut stack = vec![folder.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("pdf")) {
                files.push(p);
            }
        }
    }
    files.sort();
    let exe = std::env::current_exe().expect("own path");
    let total = files.len();
    eprintln!("{total} PDFs, {jobs} at a time, {}s each at most", timeout.as_secs());

    let files = Arc::new(files);
    let next = Arc::new(AtomicUsize::new(0));
    let results: Arc<Mutex<Vec<(PathBuf, Outcome)>>> = Arc::new(Mutex::new(Vec::new()));
    let workers: Vec<_> = (0..jobs)
        .map(|_| {
            let (files, next, results, exe) = (files.clone(), next.clone(), results.clone(), exe.clone());
            std::thread::spawn(move || loop {
                let i = next.fetch_add(1, Ordering::SeqCst);
                let Some(file) = files.get(i) else { break };
                let outcome = run_child(&exe, file, timeout);
                let mut all = results.lock().unwrap();
                all.push((file.clone(), outcome));
                if all.len() % 100 == 0 {
                    eprintln!("  {}/{}", all.len(), files.len());
                }
            })
        })
        .collect();
    for w in workers {
        let _ = w.join();
    }
    let mut results = std::mem::take(&mut *results.lock().unwrap());
    results.sort_by(|a, b| a.0.cmp(&b.0));

    let name = |p: &Path| p.strip_prefix(folder).unwrap_or(p).display().to_string();
    let mut lines: Vec<String> = Vec::new();
    let mut hunted = 0usize;
    let (mut opened, mut locked, mut gap, mut clean) = (0usize, 0usize, 0usize, 0usize);
    let (mut with_forms, mut fields_total, mut filled_total, mut refused_total) =
        (0usize, 0usize, 0usize, 0usize);
    let mut refusals: Vec<String> = Vec::new();
    let mut open_errors: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut slow_stages: Vec<(u128, String)> = Vec::new();
    let mut stage_errors: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut slowest: Vec<(u128, String)> = Vec::new();

    for (file, o) in &results {
        let file = name(file);
        slowest.push((o.millis, file.clone()));
        for (stage, ms) in &o.times {
            if *ms >= 2000 {
                slow_stages.push((*ms, format!("{file} [{stage}]")));
            }
        }
        if let Some(stage) = &o.timed_out_in {
            hunted += 1;
            lines.push(format!("TIMEOUT  {file}  (in {stage})"));
        }
        if let Some((stage, status)) = &o.crashed_in {
            hunted += 1;
            lines.push(format!("CRASH    {file}  (in {stage}; {status})"));
        }
        for (stage, kind, detail) in &o.problems {
            if kind == "PANIC" {
                hunted += 1;
                lines.push(format!("PANIC    {file}  [{stage}] {detail}"));
            } else if stage == "open" {
                let key: String = detail.chars().take(70).collect();
                open_errors.entry(key).or_default().push(file.clone());
            } else if stage != "render-raw" {
                stage_errors.entry(stage.clone()).or_default().push(format!("{file}: {detail}"));
            }
        }
        for note in &o.notes {
            if let Some(what) = note.strip_prefix("WORSE ") {
                hunted += 1;
                lines.push(format!("WORSE    {file}  {what}"));
            } else if let Some(n) = note.strip_prefix("fields ") {
                with_forms += 1;
                fields_total += n.parse::<usize>().unwrap_or(0);
            } else if let Some(rest) = note.strip_prefix("filled ") {
                let mut parts = rest.split(' ');
                filled_total += parts.next().and_then(|n| n.parse::<usize>().ok()).unwrap_or(0);
                refused_total += parts.nth(1).and_then(|n| n.parse::<usize>().ok()).unwrap_or(0);
            } else if let Some(what) = note.strip_prefix("fill-refused ") {
                refusals.push(format!("{file}: {what}"));
            }
        }
        let has = |n: &str| o.notes.iter().any(|x| x == n);
        if has("locked") {
            locked += 1;
        } else if has("renders-but-does-not-open") {
            gap += 1;
        }
        if o.notes.iter().any(|n| n.starts_with("pages ")) {
            opened += 1;
        }
        if o.finished && o.problems.is_empty() {
            clean += 1;
        }
    }

    let mut text = String::new();
    text.push_str(&format!("corpus: {}\nfiles: {total}\n", folder.display()));
    text.push_str(&format!("opened: {opened}   every stage clean: {clean}   locked (password): {locked}\n"));
    text.push_str(&format!("renders but does not open (parser gap): {gap}\n"));
    text.push_str(&format!(
        "forms: {with_forms} files, {fields_total} fields; filled {filled_total}, refused {refused_total}\n"
    ));
    text.push_str(&format!("\n== hunted: {hunted} (PANIC / CRASH / TIMEOUT / WORSE) ==\n"));
    lines.sort();
    for l in &lines {
        text.push_str(l);
        text.push('\n');
    }
    text.push_str("\n== ordinary errors after a successful open, by stage ==\n");
    for (stage, list) in &stage_errors {
        text.push_str(&format!("{stage}: {}\n", list.len()));
        for l in list.iter().take(40) {
            text.push_str(&format!("    {l}\n"));
        }
        if list.len() > 40 {
            text.push_str(&format!("    … and {} more\n", list.len() - 40));
        }
    }
    text.push_str("\n== form fields that refused a value (first two per file) ==\n");
    for line in refusals.iter().take(60) {
        text.push_str(&format!("    {line}\n"));
    }
    text.push_str("\n== files that did not open, by reason ==\n");
    let mut reasons: Vec<_> = open_errors.into_iter().collect();
    reasons.sort_by_key(|r| std::cmp::Reverse(r.1.len()));
    for (reason, files) in reasons {
        text.push_str(&format!("{:5}  {reason}\n", files.len()));
        text.push_str(&format!("       {}\n", files.iter().take(8).cloned().collect::<Vec<_>>().join(", ")));
    }
    slowest.sort_by_key(|s| std::cmp::Reverse(s.0));
    text.push_str("\n== slowest files ==\n");
    for (ms, file) in slowest.iter().take(10) {
        text.push_str(&format!("{:6.1}s  {file}\n", *ms as f64 / 1000.0));
    }
    slow_stages.sort_by_key(|s| std::cmp::Reverse(s.0));
    text.push_str("\n== stages over 2 s ==\n");
    for (ms, what) in slow_stages.iter().take(40) {
        text.push_str(&format!("{:6.1}s  {what}\n", *ms as f64 / 1000.0));
    }

    print!("{text}");
    if let Some(report) = report
        && let Err(e) = std::fs::write(report, &text)
    {
        eprintln!("couldn't write {}: {e}", report.display());
    }
    hunted > 0
}
