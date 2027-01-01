//! Global file-status switches shared with rust-settings through `%APPDATA%\rust-explorer\*` markers.
//! The markers are the same ones `plugins/rust-settings/src/explorer_opts.rs` writes; rust-settings broadcasts
//! `WM_SETTINGCHANGE` with "ShellState", which makes every open window call `reload()`.
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

static CLOUD: AtomicBool = AtomicBool::new(true); // default on: the cloud availability column already exists
static GIT: AtomicBool = AtomicBool::new(false); // default off: scanning repositories is opt-in (performance)
static MULTI: AtomicBool = AtomicBool::new(false); // default: one badge chosen by priority

pub(crate) fn cloud_on() -> bool { CLOUD.load(Relaxed) }
pub(crate) fn git_on() -> bool { GIT.load(Relaxed) }
pub(crate) fn separate_badges() -> bool { MULTI.load(Relaxed) }

fn marker(name: &str) -> std::path::PathBuf { crate::place_file().with_file_name(name) }

/// Re-reads the markers. True when one of the switches changed and the view must be rebuilt.
pub(crate) fn reload() -> bool {
    let cloud = !marker("cloud-status-off").exists();
    let git = marker("git-status").exists();
    let multi = marker("multi-status-badges").exists();
    let old = (CLOUD.swap(cloud, Relaxed), GIT.swap(git, Relaxed), MULTI.swap(multi, Relaxed));
    old != (cloud, git, multi)
}

#[cfg(test)]
pub(crate) fn set_for_test(cloud: bool, git: bool, multi: bool) {
    CLOUD.store(cloud, Relaxed);
    GIT.store(git, Relaxed);
    MULTI.store(multi, Relaxed);
}
