//! Same guarantee as the app's `no_network` test, for the command-line
//! binary: it must not name a Windows network library.

#[path = "../../pdfaxe-app/tests/support/netscan.rs"]
#[allow(dead_code)]
mod netscan;

#[test]
#[cfg(windows)]
fn cli_binary_names_no_network_library() {
    netscan::assert_no_network_libraries(env!("CARGO_BIN_EXE_pdfaxe-cli"));
}
