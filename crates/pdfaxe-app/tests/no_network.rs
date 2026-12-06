//! The privacy claim, enforced on every build: the app must be unable to
//! reach a network. These tests fail the build if the compiled binary ever
//! names a Windows network library, or if a network-client crate enters the
//! dependency tree.

#[path = "support/netscan.rs"]
mod netscan;

#[test]
fn scanner_detects_network_library_names() {
    netscan::assert_scanner_works();
}

#[test]
#[cfg(windows)]
fn app_binary_names_no_network_library() {
    netscan::assert_no_network_libraries(env!("CARGO_BIN_EXE_pdfaxe-app"));
}

#[test]
fn lockfile_has_no_network_client_crates() {
    netscan::assert_lockfile_clean(concat!(env!("CARGO_MANIFEST_DIR"), "/../../Cargo.lock"));
}
