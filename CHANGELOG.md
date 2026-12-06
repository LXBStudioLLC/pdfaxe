# Changelog

What changed in each release of PDFAxe, written for the people who use it.
Entries marked **Security** say what was exposed and what to do about files
made with an affected version.

## [0.3.0] - not yet released

The work-safety release: nothing you do in the app can be lost by a slip, a
crash or a bad file any more, and PDFAxe now fills forms, signs, and merges
in the window.

### Added

- **Fill in forms.** A *Fill form* mode outlines the form's fields on the
  page and lists them in a panel. Text, check boxes, radio groups, drop-downs
  and lists are supported; what a field shows is redrawn, so every viewer
  displays the new value. *Flatten form* makes the fields part of the page so
  they can no longer be changed. Command line: `fields`, `fill`, `flatten`.
- **Add text, sign, place pictures, draw.** An *Add / sign* mode: type text
  and click where it goes; draw your signature once and click to place it as
  often as needed; place a PNG or JPEG (a scanned signature keeps its
  transparent background); or draw freehand. Command line: `add-text`,
  `add-image`. A drawn signature is a picture of handwriting - PDFAxe says so
  in the app, and does not claim it is a digital signature.
- **Undo and redo** for every change (Ctrl+Z / Ctrl+Y), with the step named in
  the Edit menu.
- **Password-protected PDFs open.** The app asks for the password; the
  command line takes `--password`. What is saved is an unprotected copy under
  a new name - a protected original is never silently replaced.
- **Merge in the app.** *File → Add pages from another PDF* puts another
  file's pages at the end of the page list.
- **Extract pages** and **Export pages as images** in the app (they were
  command-line only).
- A menu bar, an About window, and *Help → Check for updates*, which opens the
  releases page in your browser. PDFAxe itself still connects to nothing; a
  build that is many months old says so in the status bar instead.
- If part of the window ever fails, a recovery screen offers *Save a copy*
  instead of closing with your work. Details go to a local log that never
  contains document content.

### Changed

- Opening, dropping or closing a file with unsaved work asks first, and the
  window title shows the file name and an unsaved mark.
- Redaction boxes that have not been burned yet are drawn see-through, and
  saving while some are still unburned asks what to do. A box on screen is
  not a redaction, and the app no longer lets that go unnoticed.
- Every operation is all-or-nothing: if it fails part-way, the document is
  exactly as it was.
- One page that is slow or impossible to draw can no longer freeze the
  window. Drawing a page is given 20 seconds and then skipped with a message.
- Pages are drawn on white paper. Black text on a transparent page used to
  vanish in dark mode.
- The app is drawn in the PDFAxe colours, with the crossed axes as its window
  icon.
- Newer PDF reading and rendering libraries (lopdf 0.48, hayro 0.9). Measured
  on 1,118 difficult public test files: 1,092 now open (was 1,056), 1,087 pass
  every operation (was 1,032), and none hangs (three did).
- The installers no longer depend on the Visual C++ runtime being present.

### Fixed

- **Security - data loss.** In 0.2.0 and earlier, a PDF that needed a password
  was read as an empty document. The command line then reported success and
  wrote a broken output file, and when given the same path for input and
  output it destroyed the original. A locked PDF is now an error unless its
  password is supplied. If you ran the 0.2.0 command line over
  password-protected files, check its outputs.
- **Security - redaction.** A form field that belongs to a page without being
  listed among its annotations (an invisible field) kept its value when the
  page was redacted. It is now removed with the page.
- A damaged file with references to missing objects could open normally and
  then fail to save. Such references are now treated as empty, as the PDF
  standard says they should be.
- The owner (permissions) password of an RC4 or AES-128 file now opens the
  file; it used to be refused.
- Page numbers and watermark page ranges follow the page list as it is shown,
  including after reordering and deleting.
- A form field that is on no page (an invisible signature, a value only a
  script reads) is kept when the document is saved.
- Rotating a page shows immediately; a redaction box starts exactly where the
  mouse was pressed; the welcome screen fills the window.
- The app could refuse to start on a clean Windows install that lacked the
  Visual C++ runtime.

### Under the hood

- The build fails if either program names a Windows network library or if a
  network-client crate enters the dependency list. "No road out" is checked on
  every commit instead of asserted.
- 40 tests drive the real window with a simulated mouse and keyboard: open,
  save, close, undo, redact, text edits on rotated and cropped pages,
  passwords, forms, signing, merging and recovery.
- Every commit runs each test file damaged about a thousand different ways
  through the whole engine; a panic, a hang or a crash fails the build. A
  longer run of 48,000 damaged files found none.
- Formatting and lints are enforced in CI; releases run the tests before
  anything is signed.
- The compiler version is pinned in the repository, so local builds, CI and
  signed releases all use the same one.

### Known limits

See the README. New in this list: form scripts are not run (totals a form
computes for itself do not update), XFA-only forms are not supported, and
PDFAxe does not create or validate digital signatures - saving a digitally
signed document from PDFAxe leaves that signature invalid, and the app says so
when it opens one.

## [0.2.0] - 2026-11-08

### Fixed

- **Security - redaction.** In 0.1.0 the command-line `redact` rebuilt the
  page as a bitmap but left the page's original content in the saved file as
  an unreferenced object, where a tool that scans raw PDF objects could
  recover it. The page is now rebuilt from nothing and unreachable objects
  are removed inside the redaction itself. **Files redacted with the 0.1.0
  command line should be redacted again.**
- Saving from the app no longer drops form fields, bookmarks, attachments and
  document metadata.
- Saving writes what is on screen, is atomic (a temporary file, then a
  rename), and the title and edited mark describe the file on disk.
- Clicks, highlights, redaction boxes and page numbers land correctly on
  rotated and cropped pages.
- Text is read correctly from more fonts (array-form character maps, form
  XObjects, Type 3 fonts).

### Added

- Redaction also strips document metadata and removes bookmarks that point at
  a redacted page (both can be switched off).
- `scrub`: remove a document's metadata on its own, in the app and on the
  command line.
- Save (Ctrl+S) and a prompt before closing with unsaved changes.
- Dependencies are checked against the RustSec advisory database on every
  commit.

## [0.1.0] - 2026-07-20

First release: edit text in place (same font, same position, with reflow,
paragraph re-wrap and font re-embedding), redact by raster burn, merge,
extract, reorder, rotate, watermark, page numbers, images to PDF, PDF to PNG,
search - in a signed Windows app and a command-line program that share one
engine and contain no network code.
