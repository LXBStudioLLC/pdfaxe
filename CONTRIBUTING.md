# Contributing to PDFAxe

Thanks for looking. PDFAxe is a small codebase with a few rules it does not
bend; knowing them up front saves everyone time.

## The rules that don't bend

1. **No network code.** Not for updates, not for crash reports, not for
   fonts. The `no_network` tests fail the build if a binary names a network
   library or a network-client crate enters `Cargo.lock`.
2. **Pure Rust, no C/C++ FFI.** New dependencies must be pure Rust.
3. **No telemetry, no accounts, no licence checks.** Ever.
4. **Redaction destroys content.** A change to `redact.rs`, `scrub.rs` or
   `carry.rs` needs a test that scans the *saved bytes* for the content that
   should be gone.
5. **Limits are stated, not hidden.** If a change makes something not work,
   say so in the README's "Known limits".

## Building

```console
$ cargo test --workspace --release      # what CI runs
$ cargo run -p pdfaxe-app               # the GUI
$ cargo run -p pdfaxe-cli -- info fixtures/sample-a.pdf
```

Windows 10/11 x64 with the MSVC toolchain is the supported build host. The
installer build (`build-msi.ps1`) additionally needs WiX 3.14 and `cargo-wix`.

## Before you open a pull request

```console
$ cargo fmt --all
$ cargo clippy --workspace --all-targets --release -- -D warnings
$ cargo test --workspace --release
```

CI runs all three plus `cargo audit`, and fails on any of them. The compiler
version is pinned in `rust-toolchain.toml` (rustup installs it for you), so
what passes on your machine passes in CI.

- Add a test for anything the engine does. Engine tests live next to the
  code in `crates/pdfaxe-core/src/*.rs`; GUI behaviour tests live in
  `crates/pdfaxe-app/src/tests.rs` and drive the real app headlessly.
- Keep the engine free of panics on untrusted input: return an error.
  `tests/damaged_input.rs` puts damaged files through every operation and
  fails on a panic or a hang; a new operation belongs in its pipeline, and in
  the one in `examples/corpus.rs`.
- Add a line to `CHANGELOG.md` for anything a user would notice.
- One change per pull request, with a description of what you verified and
  how.

## Reporting bugs

Open an issue using the bug template. **Do not attach a confidential PDF.**
A small file that reproduces the problem is ideal; if the only file that
does is sensitive, describe it instead (producer, page count, what kind of
fonts, whether it is encrypted or a scan).

Security problems go through [SECURITY.md](SECURITY.md), not the issue
tracker.

## Licence

PDFAxe is AGPL-3.0-or-later. Contributions are accepted under the same
licence: by submitting a pull request you agree that your contribution is
licensed under AGPL-3.0-or-later.
