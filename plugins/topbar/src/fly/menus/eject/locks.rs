//! Which programs keep a removable device open. Used only after Windows refuses to eject it: a short-lived copy of
//! topbar (`topbar --eject-scan <drives>`) reads the system handle table and prints `pid<TAB>path` for every file on
//! the device. Running the scan in its own process lets a hanging name query be skipped with a timeout and killed at
//! the deadline: no leaked duplicate handle in the bar, which would itself block the eject. Read-only.
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    ffi::c_void,
    io::{BufRead, BufReader, Write},
    mem::size_of,
    os::windows::{io::AsRawHandle, process::CommandExt},
    process::{Command, Stdio},
    ptr::null_mut,
    sync::mpsc,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE, INVALID_HANDLE_VALUE},
    Storage::FileSystem::{FILE_TYPE_DISK, GetFileType, QueryDosDeviceW},
    System::{
        Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS},
        Threading::{GetCurrentProcess, OpenProcess, PROCESS_DUP_HANDLE},
    },
};

const SYSTEM_EXTENDED_HANDLE_INFORMATION: u32 = 64;
const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004u32 as i32;
const OBJECT_NAME_INFORMATION: u32 = 1;
const MAX_SNAPSHOT: usize = 256 << 20;
const QUERY_TIMEOUT: Duration = Duration::from_millis(300);
const SCAN_TIMEOUT: Duration = Duration::from_secs(12);
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[repr(C)]
#[derive(Clone, Copy)]
struct HandleEntry {
    object: usize,
    pid: usize,
    handle: usize,
    granted_access: u32,
    backtrace: u16,
    type_index: u16,
    attributes: u32,
    reserved: u32,
}

#[repr(C)]
struct UnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: *mut u16,
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQuerySystemInformation(class: u32, info: *mut c_void, len: u32, ret: *mut u32) -> i32;
    fn NtQueryObject(handle: HANDLE, class: u32, info: *mut c_void, len: u32, ret: *mut u32) -> i32;
}

/// Object-manager path of a disk handle (`\Device\HarddiskVolumeN\...`), with no file system I/O.
fn object_path(h: HANDLE) -> Option<String> {
    let mut cap = 1024usize;
    loop {
        let mut buf = vec![0u64; cap.div_ceil(8)];
        let mut ret = 0u32;
        let st = unsafe { NtQueryObject(h, OBJECT_NAME_INFORMATION, buf.as_mut_ptr().cast(), (buf.len() * 8) as u32, &mut ret) };
        if st == 0 {
            let name = unsafe { &*buf.as_ptr().cast::<UnicodeString>() };
            if name.buffer.is_null() || name.length == 0 { return None; }
            let chars = unsafe { std::slice::from_raw_parts(name.buffer, (name.length as usize) / 2) };
            return Some(String::from_utf16_lossy(chars));
        }
        if st != STATUS_INFO_LENGTH_MISMATCH { return None; }
        cap = (ret as usize).max(cap * 2).div_ceil(8) * 8;
        if cap > (1 << 20) { return None; }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Holder {
    pub(super) pid: u32,
    pub(super) process: String,
    pub(super) files: Vec<String>,
    pub(super) total: usize,
}

fn snapshot() -> Vec<HandleEntry> {
    let mut bytes = 8usize << 20;
    loop {
        let mut buf = vec![0u64; bytes.div_ceil(8)];
        let mut needed = 0u32;
        let st = unsafe { NtQuerySystemInformation(SYSTEM_EXTENDED_HANDLE_INFORMATION, buf.as_mut_ptr().cast(), (buf.len() * 8) as u32, &mut needed) };
        if st == 0 {
            let count = buf[0] as usize;
            let header = 2 * size_of::<usize>();
            let cap = (buf.len() * 8 - header) / size_of::<HandleEntry>();
            let n = count.min(cap);
            let base = unsafe { buf.as_ptr().cast::<u8>().add(header) };
            let mut out = Vec::with_capacity(n);
            for i in 0..n {
                out.push(unsafe { std::ptr::read_unaligned(base.add(i * size_of::<HandleEntry>()).cast::<HandleEntry>()) });
            }
            return out;
        }
        if st != STATUS_INFO_LENGTH_MISMATCH { return Vec::new(); }
        let want = (needed as usize).max(bytes.saturating_mul(2)).max(bytes + 4096);
        if want > MAX_SNAPSHOT { return Vec::new(); }
        bytes = want.div_ceil(4096) * 4096;
    }
}

struct Procs {
    open: HashMap<u32, HANDLE>,
    denied: HashSet<u32>,
}

impl Procs {
    fn new() -> Self {
        Self { open: HashMap::new(), denied: HashSet::new() }
    }

    fn get(&mut self, pid: u32) -> Option<HANDLE> {
        if self.denied.contains(&pid) { return None; }
        if let Some(&h) = self.open.get(&pid) { return Some(h); }
        let h = unsafe { OpenProcess(PROCESS_DUP_HANDLE, 0, pid) };
        if h.is_null() {
            self.denied.insert(pid);
            return None;
        }
        self.open.insert(pid, h);
        Some(h)
    }
}

impl Drop for Procs {
    fn drop(&mut self) {
        for (_, h) in self.open.drain() { unsafe { CloseHandle(h) }; }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct VolumePrefix {
    key: String,
    drive: char,
}

fn add_prefix(out: &mut Vec<VolumePrefix>, raw: &str, drive: char) {
    let s = raw.strip_prefix(r"\\?\").unwrap_or(raw).trim_end_matches('\\').to_ascii_lowercase();
    if !s.is_empty() && !out.iter().any(|p| p.key == s) {
        out.push(VolumePrefix { key: s, drive });
    }
}

fn volume_prefixes(drives: &[char]) -> Vec<VolumePrefix> {
    let mut out = Vec::new();
    for &d in drives {
        let d = d.to_ascii_uppercase();
        add_prefix(&mut out, &format!("{d}:\\"), d);
        let dos_name: Vec<u16> = format!("{d}:").encode_utf16().chain([0]).collect();
        let mut dos = [0u16; 1024];
        let n = unsafe { QueryDosDeviceW(dos_name.as_ptr(), dos.as_mut_ptr(), dos.len() as u32) };
        if n > 0 {
            for part in dos[..n as usize].split(|&c| c == 0).filter(|p| !p.is_empty()) {
                add_prefix(&mut out, &String::from_utf16_lossy(part), d);
            }
        }
    }
    out
}

fn on_prefix<'a>(path: &'a str, key: &str) -> Option<&'a str> {
    let rest = path.strip_prefix(key)?;
    (rest.is_empty() || rest.starts_with('\\')).then_some(rest)
}

fn path_on_volume(path: &str, prefixes: &[VolumePrefix]) -> bool {
    let trimmed = path.strip_prefix(r"\\?\").unwrap_or(path);
    let lower = trimmed.to_ascii_lowercase();
    prefixes.iter().any(|p| on_prefix(&lower, &p.key).is_some())
}

fn display_path(raw: &str, prefixes: &[VolumePrefix]) -> String {
    let trimmed = raw.strip_prefix(r"\\?\").unwrap_or(raw);
    let lower = trimmed.to_ascii_lowercase();
    for p in prefixes {
        if on_prefix(&lower, &p.key).is_some() {
            let tail = &trimmed[p.key.len()..];
            return format!("{}:{}", p.drive.to_ascii_uppercase(), if tail.is_empty() { "\\" } else { tail });
        }
    }
    trimmed.to_string()
}

fn process_names() -> HashMap<u32, String> {
    let mut out = HashMap::new();
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snap.is_null() || snap == INVALID_HANDLE_VALUE { return out; }
    let mut pe: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    pe.dwSize = size_of::<PROCESSENTRY32W>() as u32;
    if unsafe { Process32FirstW(snap, &mut pe) } != 0 {
        loop {
            let n = pe.szExeFile.iter().position(|&c| c == 0).unwrap_or(pe.szExeFile.len());
            out.insert(pe.th32ProcessID, String::from_utf16_lossy(&pe.szExeFile[..n]));
            if unsafe { Process32NextW(snap, &mut pe) } == 0 { break; }
        }
    }
    unsafe { CloseHandle(snap) };
    out
}

type Job = (usize, mpsc::SyncSender<Option<String>>);

fn spawn_query_worker() -> mpsc::Sender<Job> {
    let (tx, rx) = mpsc::channel::<Job>();
    std::thread::spawn(move || {
        while let Ok((raw, reply)) = rx.recv() {
            let h = raw as HANDLE;
            let path = object_path(h);
            unsafe { CloseHandle(h) };
            let _ = reply.send(path);
        }
    });
    tx
}

/// The scan itself, in the helper process. Writes `pid<TAB>path` as soon as a file on one of `drives` is found.
pub(super) fn scan_to_writer(drives: &[char], out: &mut dyn Write) {
    let prefixes = volume_prefixes(drives);
    if prefixes.is_empty() { return; }
    let probe = std::env::current_exe().ok().and_then(|p| std::fs::File::open(p).ok()).or_else(|| std::fs::File::open(r"C:\Windows\win.ini").ok());
    let Some(probe) = probe else { return; };
    let probe_raw = probe.as_raw_handle() as usize;
    let entries = snapshot();
    let my_pid = std::process::id();
    let Some(file_type) = entries.iter().find(|e| e.pid == my_pid as usize && e.handle == probe_raw).map(|e| e.type_index) else {
        drop(probe);
        return;
    };
    drop(probe);
    let me = unsafe { GetCurrentProcess() };
    let mut procs = Procs::new();
    let mut worker = spawn_query_worker();
    let mut seen: HashSet<(u32, String)> = HashSet::new();
    for e in &entries {
        if e.type_index != file_type || e.handle == 0 || e.pid == 0 || e.pid == my_pid as usize { continue; }
        let Ok(pid) = u32::try_from(e.pid) else { continue; };
        let Some(src) = procs.get(pid) else { continue; };
        let mut dup: HANDLE = null_mut();
        let ok = unsafe { DuplicateHandle(src, e.handle as HANDLE, me, &mut dup, 0, 0, DUPLICATE_SAME_ACCESS) };
        if ok == 0 || dup.is_null() { continue; }
        // Pipes and devices are File objects too; their name query can block on a synchronous pipe.
        if unsafe { GetFileType(dup) } != FILE_TYPE_DISK {
            unsafe { CloseHandle(dup) };
            continue;
        }
        let (reply, wait) = mpsc::sync_channel(1);
        if worker.send((dup as usize, reply)).is_err() {
            worker = spawn_query_worker();
            continue; // dropped job; the handle belongs to the old, dead worker and is released with this process
        }
        let path = match wait.recv_timeout(QUERY_TIMEOUT) {
            Ok(path) => path,
            Err(_) => {
                worker = spawn_query_worker(); // the old worker is stuck on this handle; let it die with this process
                None
            }
        };
        let Some(path) = path else { continue; };
        if !path_on_volume(&path, &prefixes) { continue; }
        let shown = display_path(&path, &prefixes);
        if seen.insert((pid, shown.clone())) {
            let _ = writeln!(out, "{pid}\t{shown}");
            let _ = out.flush();
        }
    }
}

/// `topbar --eject-scan <letters>`: the helper process of `holders`. Runs before any bar initialization.
pub(crate) fn helper_main(argv: &[String]) -> Option<i32> {
    let i = argv.iter().position(|a| a == "--eject-scan")?;
    let drives: Vec<char> = argv.get(i + 1).map(|s| s.chars().filter(|c| c.is_ascii_alphabetic()).map(|c| c.to_ascii_uppercase()).collect()).unwrap_or_default();
    let mut out = std::io::stdout().lock();
    scan_to_writer(&drives, &mut out);
    let _ = out.flush();
    Some(0)
}

fn group_with(lines: &[String], names: &HashMap<u32, String>) -> Vec<Holder> {
    let mut by_pid: HashMap<u32, BTreeSet<String>> = HashMap::new();
    for line in lines {
        let Some((pid, path)) = line.split_once('\t') else { continue; };
        let Ok(pid) = pid.parse::<u32>() else { continue; };
        if path.is_empty() { continue; }
        by_pid.entry(pid).or_default().insert(path.to_string());
    }
    let mut out: Vec<Holder> = by_pid.into_iter().map(|(pid, files)| {
        let total = files.len();
        let process = names.get(&pid).cloned().filter(|s| !s.is_empty()).unwrap_or_else(|| format!("PID {pid}"));
        Holder { pid, process, files: files.into_iter().collect(), total }
    }).collect();
    out.sort_by(|a, b| a.process.to_ascii_lowercase().cmp(&b.process.to_ascii_lowercase()).then(a.pid.cmp(&b.pid)));
    out
}

/// Processes with open file handles on any of `drives` (the device's mounted volumes), sorted by process name.
pub(super) fn holders(drives: &[char]) -> Vec<Holder> {
    let arg: String = drives.iter().filter(|c| c.is_ascii_alphabetic()).map(|c| c.to_ascii_uppercase()).collect();
    if arg.is_empty() { return Vec::new(); }
    let Ok(exe) = std::env::current_exe() else { return Vec::new(); };
    let Ok(mut child) = Command::new(exe).arg("--eject-scan").arg(&arg).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).creation_flags(CREATE_NO_WINDOW).spawn() else {
        return Vec::new();
    };
    let stdout = child.stdout.take();
    let (tx, rx) = mpsc::channel::<String>();
    let reader = std::thread::spawn(move || {
        if let Some(stdout) = stdout {
            let mut r = BufReader::new(stdout);
            let mut line = String::new();
            while r.read_line(&mut line).is_ok_and(|n| n > 0) {
                let _ = tx.send(line.trim_end_matches(['\r', '\n']).to_string());
                line.clear();
            }
        }
    });
    let deadline = Instant::now() + SCAN_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
        }
    }
    let _ = reader.join();
    let lines: Vec<String> = rx.try_iter().collect();
    group_with(&lines, &process_names())
}

pub(super) fn shorten_path(path: &str, max: usize) -> String {
    let chars: Vec<char> = path.chars().collect();
    if chars.len() <= max || max < 8 { return path.to_string(); }
    let tail = max / 2 - 1;
    let head = max - tail - 1;
    let mut out: String = chars[..head].iter().collect();
    out.push('…');
    out.extend(&chars[chars.len() - tail..]);
    out
}

/// One dialog row's second line: up to two paths the process holds on the device, plus what was left out.
pub(super) fn row_summary(h: &Holder, max_chars: usize) -> String {
    let mut s = h.files.iter().take(2).map(|f| shorten_path(f, max_chars)).collect::<Vec<_>>().join("; ");
    if h.total > 2 { s.push_str(&format!(" (+{})", h.total - 2)); }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handle_entry_has_the_system_table_layout() {
        let expected = if size_of::<usize>() == 8 { 40 } else { 28 };
        assert_eq!(size_of::<HandleEntry>(), expected);
    }

    #[test]
    fn prefixes_match_only_the_whole_volume_name() {
        let p = |key: &str, drive| VolumePrefix { key: key.into(), drive };
        let prefixes = [p("e:", 'E'), p(r"\device\harddiskvolume7", 'E')];
        assert!(path_on_volume(r"\\?\E:\folder\file.txt", &prefixes));
        assert!(path_on_volume(r"\Device\HarddiskVolume7\folder", &prefixes));
        assert!(path_on_volume(r"\Device\HarddiskVolume7", &prefixes));
        assert!(!path_on_volume(r"\Device\HarddiskVolume70\folder", &prefixes));
        assert!(!path_on_volume(r"E2:\folder", &prefixes));
        assert_eq!(display_path(r"\\?\E:\folder\file.txt", &prefixes), r"E:\folder\file.txt");
        assert_eq!(display_path(r"\Device\HarddiskVolume7\folder", &prefixes), r"E:\folder");
        assert_eq!(display_path(r"\Device\HarddiskVolume7", &prefixes), r"E:\");
    }

    #[test]
    fn helper_lines_group_by_process() {
        let lines = vec!["42\tE:\\a.txt".to_string(), "42\tE:\\b.txt".to_string(), "42\tE:\\a.txt".to_string(), "7\tE:\\c.txt".to_string(), "bad".to_string()];
        let names = HashMap::from([(42, "chrome.exe".to_string()), (7, "notepad.exe".to_string())]);
        let g = group_with(&lines, &names);
        assert_eq!(g.len(), 2);
        assert_eq!(g[0].process, "chrome.exe");
        assert_eq!(g[0].files, vec![r"E:\a.txt", r"E:\b.txt"]);
        assert_eq!(g[1].files, vec![r"E:\c.txt"]);
    }

    #[test]
    fn row_summary_bounds_paths_and_reports_the_rest() {
        let h = Holder { pid: 42, process: "chrome.exe".into(), total: 4, files: vec![r"E:\a.txt".into(), r"E:\b.txt".into(), r"E:\c.txt".into(), r"E:\d.txt".into()] };
        let s = row_summary(&h, 40);
        assert!(s.contains(r"E:\a.txt") && s.contains(r"E:\b.txt") && !s.contains(r"E:\c.txt"));
        assert!(s.ends_with("(+2)"));
        let long = "E:\\".to_string() + &"x".repeat(200);
        assert!(shorten_path(&long, 40).chars().count() <= 40);
        assert!(shorten_path(&long, 40).contains('…'));
    }
}
