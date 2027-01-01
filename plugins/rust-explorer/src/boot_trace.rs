//! Phase timings of the desktop's start (`rust-explorer --desktop`), in `%LOCALAPPDATA%\WinRust\rust-explorer-desktop.log`.
//!
//! After sign-in the screen shows the desktop's plain colour until the desktop window is shown and painted: the
//! wallpapers, fences and the icon list all load synchronously inside `WM_CREATE` before that. These marks say which
//! part takes the time. One small file per start, overwritten at the next one. Only `--desktop` writes it.

use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

static ACTIVE: AtomicBool = AtomicBool::new(false);
static T0: OnceLock<Instant> = OnceLock::new();
static SINK: OnceLock<Mutex<Option<std::fs::File>>> = OnceLock::new();

fn sink() -> &'static Mutex<Option<std::fs::File>> {
    SINK.get_or_init(|| {
        let file = std::env::var_os("LOCALAPPDATA").and_then(|root| {
            let path = std::path::PathBuf::from(root).join("WinRust").join("rust-explorer-desktop.log");
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            std::fs::OpenOptions::new().create(true).write(true).truncate(true).open(&path).ok()
        });
        Mutex::new(file)
    })
}

/// First mark of a desktop start: starts the clock and truncates the previous start's log.
pub(crate) fn begin(label: &str) {
    ACTIVE.store(true, Ordering::Relaxed);
    T0.get_or_init(Instant::now);
    mark(label);
}

/// Appends `[milliseconds since begin] label`. No-op unless `begin` ran in this process.
pub(crate) fn mark(label: &str) {
    if !ACTIVE.load(Ordering::Relaxed) {
        return;
    }
    let ms = T0.get_or_init(Instant::now).elapsed().as_millis();
    let Ok(mut guard) = sink().lock() else { return };
    if let Some(f) = guard.as_mut() {
        let _ = writeln!(f, "[{ms} ms] {label}");
    }
}
