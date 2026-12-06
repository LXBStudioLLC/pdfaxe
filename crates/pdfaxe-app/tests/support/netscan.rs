//! Shared checks behind the "no road out" claim. Included by the
//! `no_network` test of both binaries via `#[path]`.

use std::path::Path;

/// Windows libraries that can open a socket, resolve a name, speak HTTP or
/// talk to a directory server. A program has to name one of these - in its
/// import table or in a `LoadLibrary` call - before it can reach a network.
pub const NETWORK_LIBRARIES: &[&str] = &[
    "ws2_32", "wsock32", "mswsock", "winhttp", "wininet", "urlmon", "iphlpapi", "dnsapi", "httpapi", "webio",
    "rasapi32", "netapi32", "wldap32", "winsock",
];

/// Crates that would give the code a network client. Checked against the
/// lockfile, which lists every dependency on every platform.
pub const NETWORK_CRATES: &[&str] = &[
    "reqwest",
    "ureq",
    "hyper",
    "h2",
    "h3",
    "curl",
    "curl-sys",
    "isahc",
    "surf",
    "attohttpc",
    "minreq",
    "tokio",
    "mio",
    "socket2",
    "rustls",
    "native-tls",
    "openssl",
    "openssl-sys",
    "schannel",
    "tungstenite",
    "quinn",
    "hickory-resolver",
    "trust-dns-resolver",
    "async-std",
    "async-net",
    "ssh2",
    "suppaftp",
    "lettre",
];

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|w| w == needle)
}

/// Every network library whose name occurs anywhere in `bytes`, as ASCII
/// (how import tables store it) or UTF-16 (how wide-string API calls do).
pub fn network_libraries_named_in(bytes: &[u8]) -> Vec<&'static str> {
    let lower: Vec<u8> = bytes.iter().map(u8::to_ascii_lowercase).collect();
    NETWORK_LIBRARIES
        .iter()
        .copied()
        .filter(|name| {
            let wide: Vec<u8> = name.bytes().flat_map(|b| [b, 0]).collect();
            contains(&lower, name.as_bytes()) || contains(&lower, &wide)
        })
        .collect()
}

/// Fail unless the executable at `exe` names no network library at all.
#[allow(dead_code)]
pub fn assert_no_network_libraries(exe: impl AsRef<Path>) {
    let exe = exe.as_ref();
    let bytes = std::fs::read(exe).unwrap_or_else(|e| panic!("couldn't read {}: {e}", exe.display()));
    assert!(bytes.len() > 100_000, "{} is implausibly small ({} bytes)", exe.display(), bytes.len());
    let found = network_libraries_named_in(&bytes);
    assert!(
        found.is_empty(),
        "{} names network libraries {found:?}. PDFAxe promises it cannot reach a network; \
         find the dependency that pulled this in and remove it.",
        exe.display()
    );
}

/// Fail if the lockfile at `lock` contains a network-client crate.
pub fn assert_lockfile_clean(lock: impl AsRef<Path>) {
    let lock = lock.as_ref();
    let text =
        std::fs::read_to_string(lock).unwrap_or_else(|e| panic!("couldn't read {}: {e}", lock.display()));
    let names: Vec<&str> = text
        .lines()
        .filter_map(|l| l.strip_prefix("name = \""))
        .filter_map(|l| l.strip_suffix('"'))
        .collect();
    assert!(names.len() > 50, "{} doesn't look like the workspace lockfile", lock.display());
    let found: Vec<&&str> = names.iter().filter(|n| NETWORK_CRATES.contains(n)).collect();
    assert!(
        found.is_empty(),
        "Cargo.lock now contains network-client crates {found:?}. PDFAxe promises it cannot \
         reach a network; remove the dependency that needs them."
    );
}

/// The scanner itself must be able to see what it is looking for.
pub fn assert_scanner_works() {
    assert_eq!(network_libraries_named_in(b"....WS2_32.dll...."), vec!["ws2_32"]);
    let wide: Vec<u8> = "WinHttp.dll".bytes().flat_map(|b| [b, 0]).collect();
    assert_eq!(network_libraries_named_in(&wide), vec!["winhttp"]);
    assert!(network_libraries_named_in(b"KERNEL32.dll USER32.dll bcryptprimitives.dll").is_empty());
}
