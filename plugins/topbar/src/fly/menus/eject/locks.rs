//! Which programs keep a removable device open. Used only after Windows refuses to eject it: a short-lived copy of
//! topbar (`topbar --eject-scan <drives>`) reads the system handle table and prints `pid<TAB>path` for every file on
//! the device. A handle's volume serial is checked first, so only the device's own handles are named. Running the scan
//! in its own process lets a hanging query be skipped with a timeout and killed at the deadline: no leaked duplicate
//! handle in the bar, which would itself block the eject. Read-only.
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    ffi::c_void,
    io::{BufRead, BufReader, Write},
    mem::size_of,
    os::windows::{io::AsRawHandle, process::CommandExt},
    process::{Command, Stdio},
    ptr::null_mut,
    sync::mpsc::{self, TryRecvError},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE, INVALID_HANDLE_VALUE},
    Storage::FileSystem::GetVolumeInformationW,
    System::{
        Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS},
        Threading::{GetCurrentProcess, OpenProcess, PROCESS_DUP_HANDLE},
    },
};

const SYSTEM_EXTENDED_HANDLE_INFORMATION: u32 = 64;
const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004u32 as i32;
const FILE_FS_VOLUME_INFORMATION: u32 = 1;
const FILE_NAME_INFORMATION: u32 = 9;
const MAX_SNAPSHOT: usize = 256 << 20;
const QUERY_TIMEOUT: Duration = Duration::from_millis(100);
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
struct IoStatusBlock {
    status: isize,
    information: usize,
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQuerySystemInformation(class: u32, info: *mut c_void, len: u32, ret: *mut u32) -> i32;
    fn NtQueryVolumeInformationFile(handle: HANDLE, iosb: *mut IoStatusBlock, info: *mut c_void, len: u32, class: u32) -> i32;
    fn NtQueryInformationFile(handle: HANDLE, iosb: *mut IoStatusBlock, info: *mut c_void, len: u32, class: u32) -> i32;
}

/// The volume serial of a file/directory/volume handle, or None when the handle is not on a local volume.
fn handle_serial(h: HANDLE) -> Option<u32> {
    let mut iosb = IoStatusBlock { status: 0, information: 0 };
    let mut buf = [0u64; 32];
    let st = unsafe { NtQueryVolumeInformationFile(h, &mut iosb, buf.as_mut_ptr().cast(), 256, FILE_FS_VOLUME_INFORMATION) };
    if st != 0 || iosb.status != 0 { return None; }
    Some(unsafe { *(buf.as_ptr().cast::<u8>().add(8) as *const u32) }) // FILE_FS_VOLUME_INFORMATION.VolumeSerialNumber
}

/// The path of a disk handle relative to its volume root (`\folder\file`), read without touching the file system name
/// query that can block on directory watchers and network shares.
fn relative_path(h: HANDLE) -> Option<String> {
    let mut iosb = IoStatusBlock { status: 0, information: 0 };
    let mut buf = [0u64; 256];
    let st = unsafe { NtQueryInformationFile(h, &mut iosb, buf.as_mut_ptr().cast(), (buf.len() * 8) as u32, FILE_NAME_INFORMATION) };
    if st != 0 || iosb.status != 0 { return None; }
    let bytes = unsafe { *(buf.as_ptr().cast::<u32>()) } as usize;
    if bytes == 0 || bytes > buf.len() * 8 - 4 { return None; }
    let chars = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>().add(4).cast::<u16>(), bytes / 2) };
    Some(String::from_utf16_lossy(chars))
}

fn volume_serials(drives: &[char]) -> Vec<(u32, char)> {
    let mut out = Vec::new();
    for &d in drives {
        let d = d.to_ascii_uppercase();
        let root: Vec<u16> = format!("{d}:\\").encode_utf16().chain([0]).collect();
        let mut serial = 0u32;
        let ok = unsafe { GetVolumeInformationW(root.as_ptr(), null_mut(), 0, &mut serial, null_mut(), null_mut(), null_mut(), 0) };
        if ok != 0 && serial != 0 && !out.iter().any(|&(s, _)| s == serial) { out.push((serial, d)); }
    }
    out
}

fn full_path(drive: char, relative: &str) -> String {
    if relative.is_empty() || relative == "\\" {
        format!("{}:\\", drive.to_ascii_uppercase())
    } else if relative.starts_with('\\') || relative.starts_with('/') {
        format!("{}:{relative}", drive.to_ascii_uppercase())
    } else {
        format!("{}:\\{relative}", drive.to_ascii_uppercase())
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

const WORKERS: usize = 32;

struct Slot {
    jobs: mpsc::Sender<usize>,
    results: mpsc::Receiver<Option<String>>,
    pending: Option<(u32, Instant)>,
}

fn spawn_slot(serials: &[(u32, char)]) -> Slot {
    let (jobs, job_rx) = mpsc::channel::<usize>();
    let (res_tx, results) = mpsc::channel::<Option<String>>();
    let serials = serials.to_vec();
    std::thread::spawn(move || {
        while let Ok(raw) = job_rx.recv() {
            let h = raw as HANDLE;
            let path = handle_serial(h)
                .and_then(|serial| serials.iter().find(|&&(s, _)| s == serial).map(|&(_, d)| d))
                .and_then(|drive| relative_path(h).map(|rel| full_path(drive, &rel)));
            unsafe { CloseHandle(h) };
            if res_tx.send(path).is_err() { break; }
        }
    });
    Slot { jobs, results, pending: None }
}

fn reap(slot: &mut Slot, serials: &[(u32, char)], seen: &mut HashSet<(u32, String)>, out: &mut dyn Write) {
    let (pid, path) = match slot.results.try_recv() {
        Ok(path) => match slot.pending.take() {
            Some((pid, _)) => (pid, path),
            None => return,
        },
        Err(TryRecvError::Empty) => {
            if slot.pending.as_ref().is_some_and(|(_, at)| at.elapsed() > QUERY_TIMEOUT) {
                // The worker is stuck on this handle; abandon it (it dies with this helper process) and continue.
                *slot = spawn_slot(serials);
            }
            return;
        }
        Err(TryRecvError::Disconnected) => {
            *slot = spawn_slot(serials);
            return;
        }
    };
    let Some(path) = path else { return; };
    if seen.insert((pid, path.clone())) {
        let _ = writeln!(out, "{pid}\t{path}");
        let _ = out.flush();
    }
}

/// The scan itself, in the helper process. Writes `pid<TAB>path` as soon as a file on one of `drives` is found.
pub(super) fn scan_to_writer(drives: &[char], out: &mut dyn Write) {
    let serials = volume_serials(drives);
    if serials.is_empty() { return; }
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
    let mut slots: Vec<Slot> = (0..WORKERS).map(|_| spawn_slot(&serials)).collect();
    let mut seen: HashSet<(u32, String)> = HashSet::new();
    for e in &entries {
        if e.type_index != file_type || e.handle == 0 || e.pid == 0 || e.pid == my_pid as usize { continue; }
        let Ok(pid) = u32::try_from(e.pid) else { continue; };
        let Some(src) = procs.get(pid) else { continue; };
        let mut dup: HANDLE = null_mut();
        let ok = unsafe { DuplicateHandle(src, e.handle as HANDLE, me, &mut dup, 0, 0, DUPLICATE_SAME_ACCESS) };
        if ok == 0 || dup.is_null() { continue; }
        loop {
            let mut sent = false;
            for slot in slots.iter_mut() {
                reap(slot, &serials, &mut seen, out);
                if slot.pending.is_some() { continue; }
                match slot.jobs.send(dup as usize) {
                    Ok(()) => {
                        slot.pending = Some((pid, Instant::now()));
                        sent = true;
                        break;
                    }
                    Err(_) => *slot = spawn_slot(&serials),
                }
            }
            if sent { break; }
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    while slots.iter().any(|s| s.pending.is_some()) {
        for slot in slots.iter_mut() { reap(slot, &serials, &mut seen, out); }
        std::thread::sleep(Duration::from_millis(1));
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
    fn relative_names_become_drive_paths() {
        assert_eq!(full_path('e', ""), r"E:\");
        assert_eq!(full_path('e', "\\"), r"E:\");
        assert_eq!(full_path('e', r"\folder\file.txt"), r"E:\folder\file.txt");
        assert_eq!(full_path('E', "folder\\file.txt"), r"E:\folder\file.txt");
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
