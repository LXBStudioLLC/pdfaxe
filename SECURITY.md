# Security policy

PDFAxe exists to handle documents people can't afford to leak. A flaw that
breaks one of its promises is treated as a security issue, not a bug.

## What counts

Report any of these privately:

- **Redaction that isn't.** Covered content that can still be recovered from a
  saved file by any means - text extraction, an unreferenced object, a
  thumbnail, metadata, a bookmark, a form field value, the tag tree.
- **Any network activity.** The app and the CLI are built to contain no
  network code. A build that opens a socket, resolves a name or contacts any
  host is a vulnerability.
- **Memory safety or code execution** triggered by opening or processing a
  crafted PDF or image.
- **Silent corruption or data loss** - a save that damages a document without
  an error, or that destroys the original file.
- **Installer or signing problems** - an artifact on the releases page that is
  not validly signed by LXB Studio LLC, or whose SHA-256 does not match the
  published checksum.

Crashes on malformed files that don't lose saved work are ordinary bugs; open
a normal issue for those.

## How to report

Use GitHub's private reporting:
**[Report a vulnerability](https://github.com/LXBStudioLLC/pdfaxe/security/advisories/new)**.
That goes to the maintainer only and stays private until a fix ships.

If you can't use GitHub, use the contact form at
<https://lxb-studio.com/contact/> and say it is a security report.

Please do not open a public issue for a suspected vulnerability, and do not
attach a confidential document to anything public. A minimal file that
reproduces the problem is ideal; describe the problem in words if the only
reproducing file is sensitive.

## What to expect

- An acknowledgement, and an assessment of whether it is accepted.
- A fix in a new signed release, with the flaw described plainly in the
  release notes and in [CHANGELOG.md](CHANGELOG.md) - including what was
  exposed and what users should do about files they already produced.
- Credit in the release notes if you want it.

## Supported versions

Only the latest release receives fixes. PDFAxe does not phone home, so it
cannot tell you an update exists: check the
[releases page](https://github.com/LXBStudioLLC/pdfaxe/releases) or use
**Help -> Check for updates** in the app, which opens that page in your
browser.

## Past advisories

| Fixed in | Issue |
|---|---|
| 0.3.0 | Up to 0.2.0, a password-protected PDF was read as an empty document. The command line then reported success and wrote a broken output file, and when given the same path for input and output it destroyed the original. Outputs the 0.2.0 command line produced from password-protected files should be checked. |
| 0.3.0 | Up to 0.2.0, redacting a page did not remove a form field that belonged to the page without being listed among its annotations (an invisible field), so that field's value stayed in the file. Files with forms that were redacted with 0.2.0 or earlier should be redacted again if a hidden field could hold something sensitive. |
| 0.2.0 | In 0.1.0, the command-line `redact` rebuilt the page as a bitmap but left the page's original content stream in the saved file as an unreferenced object, where a tool that scans raw PDF objects could recover it. Files redacted with the 0.1.0 CLI should be redacted again with 0.2.0 or later. |

## How the claims are checked

- `crates/pdfaxe-app/tests/no_network.rs` and its CLI twin fail the build if
  either binary names a Windows network library, or if a network-client
  crate enters `Cargo.lock`.
- Redaction is tested at the object level: the tests scan the bytes of the
  saved file for the redacted content, not just the page tree.
- `cargo audit` runs against the RustSec advisory database on every push.
- `crates/pdfaxe-core/tests/damaged_input.rs` puts about a thousand damaged
  files through every operation on every push; a panic or a hang fails the
  build.
