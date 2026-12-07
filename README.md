<p align="center">
  <img src="assets/logo.png" width="200" alt="PDFAxe — the crossed axes">
</p>

<h1 align="center">PDFAxe</h1>

<p align="center"><b>Local, private PDF surgery.</b><br>
A native Windows PDF editor in 100% Rust — no uploads, no account, no telemetry.<br>
Architecturally incapable of seeing your files.</p>

<p align="center">
  <a href="https://pdfaxe.app"><b>pdfaxe.app</b></a>
</p>

<p align="center">
  <a href="https://github.com/LXBStudioLLC/pdfaxe/actions/workflows/ci.yml"><img src="https://github.com/LXBStudioLLC/pdfaxe/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://github.com/LXBStudioLLC/pdfaxe/releases/latest"><img src="https://img.shields.io/github/v/release/LXBStudioLLC/pdfaxe?color=e5311b&label=release" alt="Latest release"></a>
  <img src="https://img.shields.io/badge/rust-100%25%20%C2%B7%20no%20network%20code-b7410e" alt="100% Rust, no network code">
  <img src="https://img.shields.io/badge/license-AGPL--3.0-e5311b" alt="AGPL-3.0">
  <img src="https://img.shields.io/badge/platform-Windows%2010%2F11%20x64-17171a" alt="Windows 10/11 x64">
</p>

---

<p align="center">
  <img src="assets/readme/app-window.png" width="900" alt="PDFAxe with a five-page document open: page list on the left, menu bar and toolbar with Edit text, Fill form, Add / sign and Redact">
</p>

## Why

Every mainstream PDF tool wants your document on their server or your card on
their subscription. PDFAxe is the opposite bet:

- **Local only.** The app contains no network code. Files can't leave the
  machine because there is no road out.
- **Real text editing.** In-place edits keep the original font and position,
  with same-line reflow, paragraph re-wrap, and font re-embedding for glyphs
  the document never used.
- **Forms and signatures without the upload.** Fill in a form, draw your
  signature, place it, flatten the result — the jobs people paste private
  documents into websites for.
- **Hard to lose work in.** Every change can be undone, every operation is
  all-or-nothing, and nothing unsaved is dropped without asking.
- **Free forever.** AGPL-3.0 copyleft — the app and every fork stay open
  source. Businesses pay for deployment and update rollouts, never per seat.

## Operations

| # | Operation | Surface | Notes |
|---|---|---|---|
| 01 | `edit-text` | GUI · CLI | In-place: same font, same position; reflow + re-wrap + font re-embedding |
| 02 | `redact` | GUI · CLI | Raster burn — pixels destroyed. The burned page's original content, annotations, form fields and thumbnail leave the *file*, not just the page tree (object-level test); metadata and bookmarks to it go too |
| 03 | `fields` / `fill` / `flatten` | GUI · CLI | Fill text, check boxes, radio groups, drop-downs and lists; each field's appearance is redrawn so every viewer shows the value; flatten freezes it into the page |
| 04 | `add-text` / sign / draw | GUI · CLI | Typed text, a drawn signature, freehand ink — written into the page itself, upright on rotated pages |
| 05 | `add-image` | GUI · CLI | Place a PNG or JPEG; a PNG's transparency is kept, so a scanned signature sits on the page like ink |
| 06 | `merge` | GUI · CLI | Inheritable page attributes carried correctly; forms, bookmarks, attachments and metadata ride along |
| 07 | `extract` | GUI · CLI | Page ranges into new documents |
| 08 | `reorder` / `rotate` / delete | GUI · CLI | One `assemble()` primitive under all of them |
| 09 | `watermark` | GUI · CLI | Diagonal translucent stamp, alpha honored |
| 10 | `page-numbers` | GUI · CLI | Templated — `"{page} / {total}"` |
| 11 | `images` → PDF | GUI · CLI | JPEG embedded as-is (lossless), PNG Flate |
| 12 | PDF → PNG | GUI · CLI | Pure-Rust raster export, page ranges |
| 13 | `scrub` | GUI · CLI | Strip the Info dictionary, XMP and app-private metadata |
| 14 | password-protected files | GUI · CLI | Opened with the password (RC4, AES-128, AES-256); saved as an unprotected copy that never silently replaces the original |
| 15 | undo / redo | GUI | Every change, Ctrl+Z / Ctrl+Y, named in the Edit menu |
| 16 | search | GUI | Ctrl+F across all pages with match stepping |
| 17 | `info` / `runs` / `text` | CLI | Object-level inspection, positioned text runs |
| 18 | Open-with | shell | `.pdf` association, drag-and-drop files or images |

Everything above is covered by tests — see the
[verification log](docs/VERIFICATION.md) for exactly how, and the
[changelog](CHANGELOG.md) for what changed when.

<p align="center">
  <img src="assets/readme/fill-form.png" width="440" alt="Fill form mode: the form's fields outlined on the page and listed in a panel">
  <img src="assets/readme/sign.png" width="440" alt="Add / sign mode: a signature drawn in the pad and placed on the page">
</p>

## Install

Signed installers (≈13 MB) from **[Releases](https://github.com/LXBStudioLLC/pdfaxe/releases)**:
`PDFAxeSetup-vX.Y.Z.exe` for a normal install, or the per-user MSI for
Intune / SCCM fleet deployment — same app, same signature, either way.

- Signed **LXB Studio LLC** via Azure Trusted Signing
- SHA-256 checksum published with every release
- Windows 10 / 11, 64-bit · no admin rights needed (per-user install)
- No account, no license key, no telemetry — install and cut

## The CLI

The full engine is scriptable — the GUI and CLI ride identical code paths:

```console
$ pdfaxe info report.pdf
$ pdfaxe merge -o out.pdf a.pdf b.pdf
$ pdfaxe extract in.pdf -o part.pdf --pages "2-5"
$ pdfaxe edit-text in.pdf -o out.pdf --find "DRAFT" --replace "FINAL"
$ pdfaxe fields form.pdf
$ pdfaxe fill form.pdf -o filled.pdf --set "applicant.name=Ada Lovelace" --set "applicant.agrees=yes" --flatten
$ pdfaxe add-text in.pdf -o out.pdf --page 2 --at "72,120" --text "Approved"
$ pdfaxe add-image in.pdf -o out.pdf --image signature.png --rect "350,80,160,50"
$ pdfaxe redact in.pdf -o out.pdf --page 1 --rect "38,635,130,22"
$ pdfaxe redact in.pdf -o out.pdf --pages "1-3" --rect "38,635,130,22" --keep-bookmarks
$ pdfaxe scrub in.pdf -o out.pdf
$ pdfaxe watermark in.pdf -o out.pdf --text "CONFIDENTIAL"
$ pdfaxe page-numbers in.pdf -o out.pdf --format "{page} / {total}"
$ pdfaxe images -o out.pdf scan1.jpg scan2.png
$ pdfaxe render in.pdf -o page.png --pages "1-3" --width 1200
$ pdfaxe info locked.pdf --password "…"       # or set PDFAXE_PASSWORD
```

## Built from — 100% Rust, dependencies included

| Layer | Crate | Duty |
|---|---|---|
| Document surgery | [`lopdf`](https://crates.io/crates/lopdf) | Parse and rebuild PDF object graphs |
| Rasterization | [`hayro`](https://github.com/LaurenzV/hayro) | Pure-Rust PDF renderer, incl. its own JPEG2000/JBIG2 decoders |
| Interface | [`egui`](https://github.com/emilk/egui)/`eframe` | Immediate-mode native GUI — no browser, no Electron |
| Dialogs | [`rfd`](https://crates.io/crates/rfd) | Native Windows file dialogs |
| CLI | [`clap`](https://crates.io/crates/clap) | Scriptable surface + test harness |

Every crate in the Windows build is Rust, and none of them compiles C or C++:
the parser, the renderer, font handling and the image codecs included. The one
piece of C in the shipped programs is Microsoft's own runtime, linked in
statically so there is nothing to install first.

Native on purpose: a signed binary with no network code can be checked, which
a web page never can. The check is part of the build — it fails if either
program names a Windows network library.

## Workspace

```
crates/pdfaxe-core   engine: assemble() (merge/extract/reorder/rotate in one primitive,
                     carrying forms/bookmarks/attachments/metadata), carry + scrub
                     (document-level structures), ranges, render (hayro behind a
                     swappable module boundary, time-limited), text (positioned runs
                     incl. form XObjects, in-place edit, find/replace, reflow,
                     re-wrap, font re-embedding), forms (list, fill, flatten),
                     markup (added text, ink, pictures), stamp (watermark, page
                     numbers), redact
                     tests/damaged_input.rs   every fixture damaged ~1,000 ways
                     examples/corpus.rs       the same on a folder of real files
crates/pdfaxe-cli    pdfaxe info|merge|extract|rotate|text|render|runs|edit-text|
                     fields|fill|flatten|add-text|add-image|redact|scrub|images|
                     watermark|page-numbers
crates/pdfaxe-app    the Windows GUI: page list (reorder/rotate/delete), continuous
                     scroll + zoom, Edit text, Fill form, Add / sign and Redact
                     modes, undo/redo, Ctrl+F search, Save / Save as with
                     unsaved-work guards, merge, extract, export, watermark,
                     page numbers, strip metadata, password prompt, recovery
                     screen. src/tests.rs drives the real window headlessly.
fixtures/            test PDFs
docs/                verification log
wix/                 MSI installer (WiX) — AGPL dialog, branded art
ci/                  signing scripts (Azure Trusted Signing)
```

## Build from source

```console
$ cargo test --workspace --release     # everything CI runs (engine, CLI, GUI)
$ cargo run -p pdfaxe-app              # the app
$ cargo run -p pdfaxe-cli -- info fixtures/sample-a.pdf
$ cargo build --release --workspace    # optimized binaries
$ ./build-msi.ps1                      # per-user MSI (WiX 3.14 + cargo-wix)
$ cargo run --release -p pdfaxe-core --example corpus -- <folder of PDFs>
```

The last one pushes a folder of real-world PDFs through every operation, one
process per file, and reports anything that panics, hangs, crashes or comes
out worse than it went in.

Signing runs through `ci/sign.ps1` (Azure Trusted Signing) when
`AZURE_TENANT_ID` / `AZURE_CLIENT_ID` / `AZURE_CLIENT_SECRET` are present;
without them the build completes unsigned with a warning.

CI checks formatting and lints, runs the test suite and packages an unsigned
MSI on every push. Pushing a `vX.Y.Z` tag (matching the workspace version)
runs the tests again, then produces a signed build, hard signature
verification, a SHA-256 checksum, and a **draft** GitHub release for human
review, with that version's [changelog](CHANGELOG.md) section as its notes.

## Engine notes

- `assemble()` copies inheritable page attributes (Resources/MediaBox/CropBox/Rotate)
  onto each page before re-parenting — the correctness detail naive merges miss.
  It also carries the AcroForm tree (filtered to kept pages), outlines (named
  destinations rewritten to explicit ones; entries to dropped pages go inert),
  attachments, Info/XMP, viewer preferences and optional-content config — and
  nulls every reference to a dropped page so its content can't ride along.
- Redaction guarantees are enforced at the object level: the page dictionary is
  rebuilt from scratch, form fields whose widgets lived on the page leave the
  AcroForm, the tag tree is dropped, and unreachable objects are pruned *inside*
  `redact_page()` — so no save path can ship the old content as an orphan.
- Geometry is display-space aware: `PageView` maps between user space (text
  runs) and the page as shown (CropBox ∩ MediaBox, /Rotate), so clicks,
  highlights, redaction boxes and stamps land where the viewer shows them.
- Every save is atomic (write to a sibling temp file, then rename).
- Filling a form field rewrites its appearance stream as well as its value —
  a viewer that trusts the stored picture would otherwise keep showing the
  old one. An existing background and border are kept; text the field's font
  cannot spell gets a subset-embedded system font.
- Added text, ink and pictures are written into the page content (wrapped so
  the page's own graphics state cannot displace them), not left as
  annotations a viewer may or may not show.
- A reference to an object the file never defines is made an explicit null on
  open. Left dangling, it gets captured by whichever object is later given
  that number.
- hayro sits behind `pdfaxe_core::render`, so a second render backend can be
  added without touching callers. Rendering runs on its own thread with a
  time limit, so one bad page costs an error tile, not the window.

## Known limits

A tool that hides its limits is hiding something:

- **No digital signatures.** PDFAxe draws a signature on the page; it does
  not create or check cryptographic signatures. Saving a digitally signed PDF
  from PDFAxe leaves that signature invalid (the app says so when it opens
  one).
- **Form scripts are not run.** Totals and checks a form computes for itself
  do not update. XFA-only forms are not supported, and filling a form that
  carries an XFA layer next to its regular fields removes that layer.
- **Everything saved is unprotected.** A password-protected PDF can be opened
  and edited, but PDFAxe cannot write an encrypted file; it saves a plain
  copy under a new name.
- **No OCR.** A scanned page is a picture: there is no text in it to edit or
  search. It can still be redacted, stamped, signed and rearranged.
- Text drawn through form XObjects is listed and searchable, but not editable
  in place yet.
- The tagged-PDF structure tree isn't carried through `assemble()`, and
  redaction drops it on purpose (it can hold text alternates).
- A page that takes longer than 20 seconds to draw is skipped with a message.
- Windows only, today. The engine is portable; the shell is not, yet.

## License

[AGPL-3.0-or-later](LICENSE). Free forever — copyleft guarantees every fork
and hosted derivative stays open source.

**Business:** fleet deployment, update waves, identity/policy integration, and
human support are paid **per deployment — never per seat, never per month**.
[Talk to us](https://lxb-studio.com/contact/).

---

<p align="center">
  <a href="https://pdfaxe.app">pdfaxe.app</a> ·
  © 2026 <a href="https://lxb-studio.com">LXB Studio LLC</a> · Elizabethtown, PA ·
  <a href="https://lxb-studio.com/contact/">Contact</a>
</p>
