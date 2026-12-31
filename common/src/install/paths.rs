//! Executable paths shared by component restarts and taskbar identity after an update, and the unified install layout.
use std::path::PathBuf;

/// The single root folder under `%ProgramFiles%`: every component lives below it (`%ProgramFiles%\WinRust\<component>`).
pub const ROOT_FOLDER: &str = "WinRust";

/// A component's folder under the unified install root, e.g. `dir("topbar")` = `%ProgramFiles%\WinRust\topbar`.
pub fn dir(component: &str) -> PathBuf {
    PathBuf::from(crate::launch::program_files_dir()).join(ROOT_FOLDER).join(component)
}

/// Where the pre-unified layout kept the same component (`%ProgramFiles%\<component>`); migration and leftovers only.
pub fn legacy_dir(component: &str) -> PathBuf {
    PathBuf::from(crate::launch::program_files_dir()).join(component)
}

/// Component id -> (folder under `%ProgramFiles%\WinRust`, exe names inside it); the order is the restart order within
/// a component. Folder names follow the old per-component folders (kept for migration and for the components' own lookups).
const COMPONENT_EXES: &[(&str, &str, &[&str])] = &[
    ("topbar", "topbar", &["topbar.exe", "reshell.exe", "oxid-settings.exe", "rusty-lyrics.exe"]),
    ("rust-explorer", "rust-explorer", &["rs-shell.exe", "rust-explorer.exe"]),
    ("rust-explorer-app", "winrust-files", &["rs-files.exe"]),
    ("rust-search", "rs-search", &["rs-launcher.exe", "rs.exe"]),
    ("rtaskmgr-win32", "rtaskmgr", &["rtaskmgr-win32.exe"]),
    ("rust-settings", "rust-settings", &["rust-settings.exe", "rs-wallpaper.exe"]),
    ("rust-shortcuts", "rust-shortcuts", &["rust-shortcuts.exe"]),
    ("photoview", "photoview", &["photoview.exe"]),
    ("wiztree", "winrust-disk", &["wiztree.exe"]),
    ("wintools", "wintools", &["wintools.exe"]),
    ("debloat", "debloat", &["debloat.exe"]),
    ("purge", "purge", &["purge.exe"]),
];

/// Returns the executable paths belonging to a component id under `%ProgramFiles%\WinRust`.
pub fn component_exe_paths(id: &str) -> Vec<PathBuf> {
    let Some((_, folder, exes)) = COMPONENT_EXES.iter().find(|(key, _, _)| *key == id) else { return vec![] };
    let dir = dir(folder);
    exes.iter().map(|n| dir.join(n)).collect()
}

/// Original path of a running image renamed by src/update/swap.rs. Input is a lower-case process path.
/// Only the updater's bare .old or unpadded positive u64 suffix belongs to the installed executable.
/// Both the unified layout (`WinRust\<component>\...`) and the legacy layout (`<component>\...`) are recognised, so
/// backups left by an older version are still swept.
pub fn update_target_for_backup(image: &str) -> Option<&str> {
    let (target, suffix) = image.rsplit_once(".old")?;
    if !suffix.is_empty() && (suffix.starts_with(['0', '+']) || suffix.parse::<u64>().is_err()) {
        return None;
    }
    let pf = crate::launch::program_files_dir().to_lowercase();
    let rel = target.strip_prefix(&pf)?.strip_prefix('\\')?.to_ascii_lowercase();
    // The installer and the shared helpers (rs-du, debloat) also receive updates but have no separate restart action.
    let helper = matches!(
        rel.as_str(),
        r"winrust\winrust.exe" | r"winrust\winrust-dev-dl.exe" | r"winrust\rtaskmgr\rs-du.exe" | r"rtaskmgr\rs-du.exe" | r"rtaskmgr\debloat.exe" | r"debloat\debloat.exe"
    );
    let component = COMPONENT_EXES.iter().any(|(_, folder, exes)| {
        exes.iter().any(|e| {
            let new = format!(r"{ROOT_FOLDER}\{folder}\{e}").to_lowercase();
            let old = format!(r"{folder}\{e}").to_lowercase();
            rel == new || rel == old
        })
    });
    (helper || component).then_some(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_updater_backup_names_of_known_install_paths_resolve() {
        let pf = crate::launch::program_files_dir().to_lowercase();
        let target = format!(r"{pf}\WinRust\rust-explorer\rust-explorer.exe");
        for suffix in [".old", ".old1", ".old1798575847"] {
            assert_eq!(update_target_for_backup(&format!("{target}{suffix}")), Some(target.as_str()));
        }
        for suffix in ["", ".new", ".older", ".old.notes", ".old0", ".old01", ".old+1", ".old-1", ".old18446744073709551616"] {
            assert_eq!(update_target_for_backup(&format!("{target}{suffix}")), None, "{suffix}");
        }
        for other in [r"WinRust\rust-explorer\other.exe.old", r"WinRust\other\rust-explorer.exe.old", r"other\rust-explorer.exe.old"] {
            assert_eq!(update_target_for_backup(&format!(r"{pf}\{other}")), None);
        }
        assert_eq!(update_target_for_backup(&format!(r"{pf}2\WinRust\rust-explorer\rust-explorer.exe.old")), None);
        // a backup of the legacy layout is still swept
        let legacy = format!(r"{pf}\rust-explorer\rust-explorer.exe");
        assert_eq!(update_target_for_backup(&format!("{legacy}.old")), Some(legacy.as_str()));
    }

    #[test]
    fn rust_settings_component_tracks_wallpaper_player() {
        let pf = PathBuf::from(crate::launch::program_files_dir());
        assert_eq!(
            component_exe_paths("rust-settings"),
            vec![pf.join(r"WinRust\rust-settings\rust-settings.exe"), pf.join(r"WinRust\rust-settings\rs-wallpaper.exe")]
        );
        assert_eq!(dir("topbar"), pf.join(r"WinRust\topbar"));
        assert_eq!(legacy_dir("topbar"), pf.join("topbar"));
    }
}
