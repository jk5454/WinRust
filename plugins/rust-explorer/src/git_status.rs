//! Git working-tree state for the current folder, computed off the UI thread and shown inside the single Status column.
//! Off by default (`status_opts::git_on`): when disabled no thread, timer, cache or git process exists. When enabled
//! the worker walks up to the repository root, runs `git status --porcelain=v2 -z`, stores per-path states (including
//! ancestor directories) and posts `wm::WM_GIT` to the window. A cheap fingerprint of `.git/index`, HEAD and the
//! current directory avoids spawning git again when nothing changed.
use std::{
    collections::HashMap,
    hash::{Hash, Hasher},
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Mutex, OnceLock, atomic::{AtomicBool, Ordering}},
};
use crate::status::{self, GIT_CONFLICT, GIT_DELETED, GIT_MODIFIED, GIT_NONE, GIT_RENAMED, GIT_STAGED, GIT_UNTRACKED};

pub(crate) const TIMER: usize = 23;
const TIMER_MS: u32 = 2500;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Default)]
struct Cache {
    states: HashMap<String, u8>,
    stamps: HashMap<String, u64>,
}

static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
static PENDING: OnceLock<Mutex<Option<(isize, PathBuf)>>> = OnceLock::new();
static BUSY: AtomicBool = AtomicBool::new(false);
static GIT_EXE: OnceLock<Option<PathBuf>> = OnceLock::new();

/// Absolute git.exe from PATH, so a `git.exe` in the current folder can never be run instead.
fn git_exe() -> Option<PathBuf> {
    GIT_EXE.get_or_init(|| {
        let path = std::env::var_os("PATH")?;
        std::env::split_paths(&path).map(|d| d.join("git.exe")).find(|p| p.is_file())
    }).clone()
}

fn cache() -> &'static Mutex<Cache> { CACHE.get_or_init(|| Mutex::new(Cache::default())) }
fn pending() -> &'static Mutex<Option<(isize, PathBuf)>> { PENDING.get_or_init(|| Mutex::new(None)) }

fn norm_key(p: &Path) -> String { p.to_string_lossy().replace('/', "\\").trim_end_matches(['\\', '/']).to_ascii_lowercase() }

/// Git state of one full path (0 when off/cached clean or unknown). Called on the UI thread while rows are built.
pub(crate) fn state_at(path: &Path) -> u8 {
    if !crate::status_opts::git_on() { return 0; }
    let key = norm_key(path);
    cache().lock().map_or(0, |c| c.states.get(&key).copied().unwrap_or(0))
}

pub(crate) fn clear() {
    if let Ok(mut c) = cache().lock() { c.states.clear(); c.stamps.clear(); }
    *pending().lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// True where Git states make sense (a normal folder, not This PC / an archive / a portable device).
fn eligible(dir: &Path) -> bool {
    !dir.as_os_str().is_empty() && !crate::desk() && !crate::this_pc(dir) && !crate::ui::searching()
        && !crate::sh::is_portable(&dir.to_path_buf()) && crate::zipx::split_zip(dir).is_none()
}

fn repo_root(dir: &Path) -> Option<PathBuf> {
    let mut p = Some(dir);
    while let Some(cur) = p {
        if cur.join(".git").exists() { return Some(cur.to_path_buf()); }
        p = cur.parent();
    }
    None
}

fn fingerprint(dir: &Path, root: &Path) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for rel in [".git\\index", ".git\\HEAD", ".git\\packed-refs"] {
        if let Ok(m) = std::fs::metadata(root.join(rel)) {
            m.len().hash(&mut h);
            m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_nanos()).hash(&mut h);
        }
    }
    // The current directory's entries: mtime+size changes when files are edited, added or removed here.
    if let Ok(rd) = std::fs::read_dir(dir) {
        let mut items: Vec<(String, u64, Option<u128>)> = rd.flatten().map(|e| {
            let n = e.file_name().to_string_lossy().to_lowercase();
            let (len, mt) = e.metadata().map_or((0, None), |m| (m.len(), m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_nanos())));
            (n, len, mt)
        }).collect();
        items.sort();
        items.hash(&mut h);
    }
    h.finish()
}

fn parse_xy(xy: &str) -> u8 {
    let b = xy.as_bytes();
    if b.len() < 2 { return GIT_NONE; }
    let (x, y) = (b[0] as char, b[1] as char);
    if x == 'U' || y == 'U' || xy == "DD" || xy == "AA" { return GIT_CONFLICT; }
    if x == 'D' || y == 'D' { return GIT_DELETED; }
    if x == 'R' || y == 'R' || x == 'C' { return GIT_RENAMED; }
    if y != '.' && y != ' ' { return GIT_MODIFIED; }
    if x != '.' && x != ' ' { return GIT_STAGED; }
    GIT_NONE
}

fn insert_state(states: &mut HashMap<String, u8>, root: &Path, rel: &str, code: u8) {
    if code == GIT_NONE { return; }
    let mut cur = root.join(rel.trim_end_matches(['/', '\\']));
    while cur.starts_with(root) {
        let key = norm_key(&cur);
        let entry = states.entry(key).or_insert(code);
        if status::git_priority(code) > status::git_priority(*entry) { *entry = code; }
        if cur == root { break; }
        let Some(parent) = cur.parent() else { break; };
        cur = parent.to_path_buf();
    }
}

fn parse_status(root: &Path, out: &[u8]) -> HashMap<String, u8> {
    let mut states = HashMap::new();
    let mut recs = out.split(|&b| b == 0);
    while let Some(rec) = recs.next() {
        if rec.is_empty() { continue; }
        match rec[0] {
            b'1' => {
                let parts: Vec<&[u8]> = rec.splitn(9, |&b| b == b' ').collect();
                if parts.len() == 9 {
                    let xy = String::from_utf8_lossy(parts[1]);
                    let rel = String::from_utf8_lossy(parts[8]).replace('/', "\\");
                    insert_state(&mut states, root, &rel, parse_xy(&xy));
                }
            }
            b'2' => {
                let parts: Vec<&[u8]> = rec.splitn(10, |&b| b == b' ').collect();
                if parts.len() == 10 {
                    let xy = String::from_utf8_lossy(parts[1]);
                    let rel = String::from_utf8_lossy(parts[9]).replace('/', "\\");
                    insert_state(&mut states, root, &rel, parse_xy(&xy));
                }
                let _ = recs.next(); // original path
            }
            b'u' => {
                let parts: Vec<&[u8]> = rec.splitn(11, |&b| b == b' ').collect();
                if parts.len() == 11 {
                    let rel = String::from_utf8_lossy(parts[10]).replace('/', "\\");
                    insert_state(&mut states, root, &rel, GIT_CONFLICT);
                }
            }
            b'?' => {
                if let Some(rest) = rec.get(2..) {
                    let rel = String::from_utf8_lossy(rest).replace('/', "\\");
                    insert_state(&mut states, root, &rel, GIT_UNTRACKED);
                }
            }
            _ => {}
        }
    }
    states
}

fn scan(dir: &Path) -> Option<(PathBuf, u64, HashMap<String, u8>)> {
    let root = repo_root(dir)?;
    let root_key = norm_key(&root);
    let stamp = fingerprint(dir, &root);
    if let Ok(c) = cache().lock() {
        if c.stamps.get(&root_key) == Some(&stamp) { return None; }
    }
    let git = git_exe()?;
    let output = Command::new(git)
        .args(["-C", &root.to_string_lossy(), "status", "--porcelain=v2", "-z", "--untracked-files=normal", "--ignored=no"])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    let states = match output {
        Ok(o) if o.status.success() => parse_status(&root, &o.stdout),
        _ => HashMap::new(),
    };
    Some((root, stamp, states))
}

fn store(root: &Path, stamp: u64, states: HashMap<String, u8>) {
    let Ok(mut c) = cache().lock() else { return; };
    let prefix = format!("{}\\", norm_key(root));
    c.states.retain(|k, _| *k != norm_key(root) && !k.starts_with(&prefix));
    c.states.extend(states);
    c.stamps.insert(norm_key(root), stamp);
}

fn worker() {
    loop {
        let job = pending().lock().ok().and_then(|mut p| p.take());
        match job {
            Some((hwnd, dir)) => {
                if !crate::status_opts::git_on() { continue; }
                if let Some((root, stamp, states)) = scan(&dir) {
                    store(&root, stamp, states);
                    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(hwnd as _, crate::wm::WM_GIT, 0, 0); }
                }
            }
            None => {
                BUSY.store(false, Ordering::Release);
                if pending().lock().ok().is_some_and(|p| p.is_some()) && BUSY.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_ok() {
                    continue;
                }
                break;
            }
        }
    }
}

/// Queue a scan of `dir`; coalesces rapid requests to the newest window/directory.
pub(crate) fn request(hwnd: isize, dir: &Path) {
    if !crate::status_opts::git_on() || hwnd == 0 || !eligible(dir) { return; }
    if let Ok(mut p) = pending().lock() { *p = Some((hwnd, dir.to_path_buf())); }
    if BUSY.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_ok() {
        std::thread::spawn(worker);
    }
}

/// Called after a folder's rows are shown: start the scan and, while Git status is on, the cheap change timer.
pub(crate) fn folder_shown(h: windows_sys::Win32::Foundation::HWND, dir: &Path) {
    if crate::status_opts::git_on() && !crate::desk() && eligible(dir) {
        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::SetTimer(h, TIMER, TIMER_MS, None); }
        request(h as isize, dir);
    } else {
        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::KillTimer(h, TIMER); }
    }
}

/// `WM_TIMER`: re-checks the current folder; the worker skips git when the fingerprint is unchanged.
pub(crate) fn tick(h: windows_sys::Win32::Foundation::HWND) {
    if !crate::status_opts::git_on() {
        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::KillTimer(h, TIMER); }
        return;
    }
    let dir = crate::cur_dir();
    if !crate::desk() && eligible(&dir) { request(h as isize, &dir); }
}

/// `wm::WM_GIT`: fold the cached Git state into the current rows' packed status and repaint.
pub(crate) fn apply(h: windows_sys::Win32::Foundation::HWND) {
    if !crate::status_opts::git_on() || crate::desk() { return; }
    let dir = crate::cur_dir();
    let mut changed = false;
    crate::ST.with_borrow_mut(|st| {
        if st.dir != dir || crate::this_pc(&st.dir) { return; }
        for r in st.rows.iter_mut().chain(st.hidden.iter_mut().flatten()) {
            if r.hdr { continue; }
            let path = crate::exact::row_path(&st.dir, &r.name);
            let packed = status::pack(status::cloud_of(r.avail), state_at(&path));
            if packed != r.avail { r.avail = packed; changed = true; }
        }
    });
    if !changed { return; }
    let list = crate::ST.with_borrow(|st| st.list);
    if list.is_null() { return; }
    if crate::SORT_COL.load(Ordering::Relaxed) == 4 && !crate::ui::searching() {
        crate::reload_kept(h);
    } else {
        unsafe {
            crate::ui::measure_columns(list, true);
            windows_sys::Win32::Graphics::Gdi::InvalidateRect(list, std::ptr::null(), 0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_porcelain_v2_records_and_ancestors() {
        let root = Path::new(r"C:\repo");
        let data = b"1 .M N... 1 1 1 1 1 src\\mod.rs\0? new.txt\0u UU N... 1 1 1 1 1 1 1 conflict.txt\0";
        let s = parse_status(root, data);
        assert_eq!(s.get(&norm_key(Path::new(r"C:\repo\src\mod.rs"))), Some(&GIT_MODIFIED));
        assert_eq!(s.get(&norm_key(Path::new(r"C:\repo\src"))), Some(&GIT_MODIFIED));
        assert_eq!(s.get(&norm_key(Path::new(r"C:\repo\new.txt"))), Some(&GIT_UNTRACKED));
        assert_eq!(s.get(&norm_key(Path::new(r"C:\repo\conflict.txt"))), Some(&GIT_CONFLICT));
        assert_eq!(s.get(&norm_key(root)), Some(&GIT_CONFLICT));
    }
}
