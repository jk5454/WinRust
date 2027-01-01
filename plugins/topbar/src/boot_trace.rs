//! Phase timings of the bar's own start, in `%LOCALAPPDATA%\WinRust\topbar-start.log`.
//!
//! A cold sign-in over a slow disk once kept the bar from creating its windows for more than 15 s: rs-shell gave up
//! waiting, started the Run entries without a tray host, and Windows Security's tray icon was lost. These marks name
//! the phase that took the time (run: load_pins, run: gdi+ fonts, ...). One small file per start, overwritten at the
//! next start.

use std::io::Write;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

static T0: OnceLock<Instant> = OnceLock::new();
static SINK: OnceLock<Mutex<Option<std::fs::File>>> = OnceLock::new();

/// The log file, opened with the desktop user's rights (the bar is elevated; the folder under %LOCALAPPDATA% is the
/// user's, and a junction there must not make an elevated process write into a system folder).
fn sink() -> &'static Mutex<Option<std::fs::File>> {
    SINK.get_or_init(|| {
        let file = std::env::var_os("LOCALAPPDATA")
            .map(|root| std::path::PathBuf::from(root).join("WinRust").join("topbar-start.log"))
            .and_then(|path| winrust_common::launch::with_user_rights(|| {
                if let Some(dir) = path.parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                std::fs::OpenOptions::new().create(true).write(true).truncate(true).open(&path).ok()
            }))
            .flatten();
        Mutex::new(file)
    })
}

/// First mark of a start: starts the clock and truncates the previous start's log.
pub(crate) fn begin(label: &str) {
    T0.get_or_init(Instant::now);
    mark(label);
}

/// Appends `[milliseconds since begin] label`.
pub(crate) fn mark(label: &str) {
    let ms = T0.get_or_init(Instant::now).elapsed().as_millis();
    let Ok(mut guard) = sink().lock() else { return };
    if let Some(f) = guard.as_mut() {
        let _ = writeln!(f, "[{ms} ms] {label}");
    }
}
