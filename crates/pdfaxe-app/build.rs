fn main() {
    // Stamp the build day (days since 1970-01-01) so the app can tell how
    // old it is - it has no network code and cannot ask whether an update
    // exists. Release builds pass SOURCE_DATE_EPOCH = the commit time, which
    // keeps the stamp reproducible and re-runs this script when it changes.
    let secs =
        std::env::var("SOURCE_DATE_EPOCH").ok().and_then(|s| s.trim().parse::<u64>().ok()).or_else(|| {
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok().map(|d| d.as_secs())
        });
    if let Some(secs) = secs {
        println!("cargo:rustc-env=PDFAXE_BUILD_DAYS={}", secs / 86_400);
    }
    println!("cargo:rerun-if-env-changed=SOURCE_DATE_EPOCH");
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../../assets/pdfaxe.ico");
        res.set("ProductName", "PDFAxe");
        res.set("FileDescription", "PDFAxe — local, private PDF surgery");
        res.set("LegalCopyright", "LXB Studio LLC — AGPL-3.0-or-later");
        if let Err(e) = res.compile() {
            // A missing SDK shouldn't break the build — the exe just ships iconless.
            println!("cargo:warning=couldn't embed icon/resources: {e}");
        }
    }
    println!("cargo:rerun-if-changed=../../assets/pdfaxe.ico");
}
