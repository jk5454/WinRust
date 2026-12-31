//! One-time migration from the pre-unified layout: component folders under `%ProgramFiles%\<component>` move into
//! `%ProgramFiles%\WinRust\<component>`, then every migrated, installed plugin runs its install routine (the same path an
//! update takes) so its registry values, tasks and shortcuts name the new paths.
use crate::*;

/// Old per-component folders and the plugin whose installer rewrites their shell/registry references. None: files only
/// (debloat's install would apply its tweaks again; purge's was never tied to a path).
const LEGACY_FOLDERS: &[(&str, Option<&str>)] = &[
    ("rs-search", Some("rust-search")),
    ("rtaskmgr", Some("rtaskmgr-win32")),
    ("topbar", Some("topbar")),
    ("rust-explorer", Some("rust-explorer")),
    ("winrust-files", Some("rust-explorer-app")),
    ("rust-settings", Some("rust-settings")),
    ("rust-shortcuts", Some("rust-shortcuts")),
    ("photoview", Some("photoview")),
    ("winrust-disk", Some("wiztree")),
    ("wintools", Some("wintools")),
    ("debloat", None),
    ("purge", None),
];

/// Moves legacy component folders into the unified root and refreshes the references of the migrated plugins. Cheap and
/// idempotent when there is nothing to migrate. Returns the number of component folders moved.
pub(crate) fn migrate_legacy_layout() -> usize {
    let mut moved: Vec<&'static str> = Vec::new();
    for (folder, _) in LEGACY_FOLDERS {
        let legacy = i18n::install::legacy_dir(folder);
        let new = i18n::install::dir(folder);
        match i18n::install::move_component_dir(&legacy, &new) {
            Ok(0) => {}
            Ok(n) => {
                log(&format!("layout: moved {n} file(s) {} -> {}", legacy.display(), new.display()));
                moved.push(folder);
            }
            Err(e) => log(&format!("layout: {} -> {}: {e}", legacy.display(), new.display())),
        }
    }
    if moved.is_empty() {
        return 0;
    }
    init_soft();
    // In PLUGINS order (topbar before rust-explorer), only components actually installed at their new location.
    for p in PLUGINS {
        let migrated = LEGACY_FOLDERS.iter().any(|(folder, id)| *id == Some(p.name) && moved.contains(folder));
        if !migrated || !(p.installed)() {
            continue;
        }
        let Some((install, _)) = p.actions else { continue };
        match install() {
            Ok(()) => log(&format!("layout: {} references updated", p.name)),
            Err(e) => log(&format!("layout: {} references: {e}", p.name)),
        }
    }
    moved.len()
}
