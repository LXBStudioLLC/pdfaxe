//! Keeping the app alive, and the user's work safe, when something breaks.
//!
//! PDFs are untrusted input and the parser, the renderer and the editing
//! code all meet files nobody tested them on. A panic in any of them must
//! cost the user one failed operation - never the window, and never work
//! they have not saved yet.

use std::any::Any;
use std::io::Write;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

/// The message carried by a panic.
pub fn panic_text(payload: &(dyn Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown internal error".to_owned()
    }
}

/// Run `f`, turning a panic inside it into an ordinary error naming `what`
/// was being done.
pub fn catch<T>(what: &str, f: impl FnOnce() -> anyhow::Result<T>) -> anyhow::Result<T> {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(result) => result,
        Err(payload) => {
            Err(anyhow::anyhow!("internal error during {what}: {}", panic_text(payload.as_ref())))
        }
    }
}

/// Where panics are logged: `%LOCALAPPDATA%\PDFAxe\crash.log`. The log holds
/// the time, the app version, the panic message and its source location -
/// never a file name or any document content. It stays on this machine.
pub fn crash_log_path() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA").or_else(|| std::env::var_os("HOME"))?;
    Some(PathBuf::from(base).join("PDFAxe").join("crash.log"))
}

/// Log every panic to [`crash_log_path`] before the default handling runs.
pub fn install_crash_log() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if let Some(path) = crash_log_path() {
            let location = info
                .location()
                .map(|l| format!("{}:{}", l.file(), l.line()))
                .unwrap_or_else(|| "unknown location".to_owned());
            let (y, m, d) = civil_from_days(today_days());
            let line = format!(
                "{y:04}-{m:02}-{d:02} PDFAxe {} panic at {location}: {}\n",
                env!("CARGO_PKG_VERSION"),
                panic_text(info.payload())
            );
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
                let _ = f.write_all(line.as_bytes());
            }
        }
        default(info);
    }));
}

/// Whole days since 1970-01-01 (UTC), today.
pub fn today_days() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| (d.as_secs() / 86_400) as i64).unwrap_or(0)
}

/// Days since 1970-01-01 -> (year, month, day), proleptic Gregorian.
pub fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// The day this binary was built, as days since 1970-01-01 - stamped by the
/// build script from `SOURCE_DATE_EPOCH` (the commit time, for releases).
pub fn build_days() -> Option<i64> {
    option_env!("PDFAXE_BUILD_DAYS").and_then(|s| s.parse().ok())
}

/// How many days old this build is, when that can be known and is sane.
/// PDFAxe has no network code, so it cannot ask whether an update exists;
/// knowing its own age is the honest substitute.
pub fn build_age_days() -> Option<i64> {
    let age = today_days() - build_days()?;
    (0..=20_000).contains(&age).then_some(age)
}

/// A build older than this suggests checking the releases page.
pub const STALE_AFTER_DAYS: i64 = 120;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panics_become_errors() {
        let err = catch("a test", || -> anyhow::Result<()> { panic!("boom {}", 7) }).unwrap_err();
        assert_eq!(err.to_string(), "internal error during a test: boom 7");
        assert_eq!(catch("fine", || Ok(5)).unwrap(), 5);
        assert!(catch("an error", || -> anyhow::Result<()> { anyhow::bail!("plain") }).is_err());
    }

    #[test]
    fn calendar_conversion_matches_known_dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(11_016), (2000, 2, 29));
        assert_eq!(civil_from_days(19_723), (2024, 1, 1));
        assert_eq!(civil_from_days(20_793), (2026, 12, 6));
        assert_eq!(civil_from_days(-1), (1969, 12, 31));
    }
}
