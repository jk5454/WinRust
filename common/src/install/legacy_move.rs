//! Moving a component folder from the pre-unified layout (`%ProgramFiles%\<component>`) into `%ProgramFiles%\WinRust`.
use std::{fs, io, os::windows::fs::MetadataExt, path::{Path, PathBuf}};

const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

/// Moves every entry of `legacy` into `new` (created as needed), replacing an older copy at the destination, and removes
/// `legacy` when it is empty afterwards. Returns the number of files moved: 0 when `legacy` does not exist. A reparse
/// point at either end is refused (`InvalidInput`), never followed; unknown leftovers keep the old folder alive.
pub fn move_component_dir(legacy: &Path, new: &Path) -> io::Result<usize> {
    let meta = match fs::symlink_metadata(legacy) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
    };
    if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{}: not a plain folder", legacy.display())));
    }
    fs::create_dir_all(new)?;
    let mut moved = 0usize;
    for entry in fs::read_dir(legacy)? {
        let from = entry?.path();
        let Some(name) = from.file_name() else { continue };
        let fm = fs::symlink_metadata(&from)?;
        if fm.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            continue;
        }
        let to: PathBuf = new.join(name);
        if fm.is_dir() {
            moved += move_component_dir(&from, &to)?;
            continue;
        }
        if fs::symlink_metadata(&to).is_ok() {
            fs::remove_file(&to)?;
        }
        match fs::rename(&from, &to) {
            Ok(()) => moved += 1,
            Err(_) => {
                fs::copy(&from, &to)?;
                let _ = fs::remove_file(&from);
                moved += 1;
            }
        }
    }
    let _ = fs::remove_dir(legacy); // only when empty
    Ok(moved)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("winrust-move-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn moves_files_and_backups_and_removes_the_old_folder() {
        let base = temp("move");
        let (old, new) = (base.join("old"), base.join("new"));
        fs::create_dir_all(old.join("sub")).unwrap();
        fs::create_dir_all(&new).unwrap();
        fs::write(old.join("app.exe"), b"new").unwrap();
        fs::write(old.join("app.exe.old1"), b"old").unwrap();
        fs::write(old.join("sub/note.txt"), b"n").unwrap();
        fs::write(new.join("app.exe"), b"stale").unwrap();
        assert_eq!(move_component_dir(&old, &new).unwrap(), 3);
        assert_eq!(fs::read(new.join("app.exe")).unwrap(), b"new");
        assert_eq!(fs::read(new.join("app.exe.old1")).unwrap(), b"old");
        assert_eq!(fs::read(new.join("sub/note.txt")).unwrap(), b"n");
        assert!(!old.exists(), "an emptied legacy folder goes away");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn missing_legacy_folder_is_a_no_op_and_creates_nothing() {
        let base = temp("missing");
        assert_eq!(move_component_dir(&base.join("old"), &base.join("new")).unwrap(), 0);
        assert!(!base.join("new").exists());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn a_file_in_place_of_the_legacy_folder_is_refused() {
        let base = temp("file");
        fs::write(base.join("old"), b"x").unwrap();
        assert_eq!(move_component_dir(&base.join("old"), &base.join("new")).unwrap_err().kind(), io::ErrorKind::InvalidInput);
        assert!(!base.join("new").exists());
        let _ = fs::remove_dir_all(&base);
    }
}
