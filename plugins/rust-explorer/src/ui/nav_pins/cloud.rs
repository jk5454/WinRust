//! Cloud/sync roots registered with Windows: CFAPI sync roots (`SyncRootManager`) and virtual shell namespaces
//! (`MyComputer\NameSpace`). Local roots (OneDrive, Nutstore, ...) become automatic Quick access folders; virtual
//! namespaces (Baidu Netdisk) become entries whose click runs the shell's default action, like Windows Explorer.
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use windows::core::{HSTRING, PWSTR};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize};
use windows::Win32::UI::Shell::{IShellItem, SHCreateItemFromParsingName, SIGDN_FILESYSPATH, SIGDN_NORMALDISPLAY};

const SYNC_ROOTS: &str = r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\SyncRootManager";
const MYCOMPUTER_NS: [&str; 2] = [
    r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\MyComputer\NameSpace",
    r"HKCU\SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\MyComputer\NameSpace",
];

struct Com(bool);
impl Drop for Com {
    fn drop(&mut self) { if self.0 { unsafe { CoUninitialize(); } } }
}
fn com() -> Com { Com(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() }) }

fn pwstr(p: PWSTR) -> String {
    let s = unsafe { p.to_string() }.unwrap_or_default();
    unsafe { CoTaskMemFree(Some(p.0 as *const _)) };
    s
}

/// (display name, filesystem path) of a shell namespace CLSID, e.g. `shell:::{057AD95D-...}` -> Nutstore root.
fn resolve(clsid: &str) -> Option<(String, String)> {
    let item: IShellItem = unsafe { SHCreateItemFromParsingName(&HSTRING::from(format!("shell:::{clsid}")), None) }.ok()?;
    let name = pwstr(unsafe { item.GetDisplayName(SIGDN_NORMALDISPLAY) }.ok()?);
    let path = pwstr(unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) }.ok()?);
    (!path.is_empty()).then_some((name, path))
}

struct Discovered {
    local: Vec<PathBuf>,
    titles: HashMap<String, String>,
    namespaces: Vec<(String, String)>, // (title, pseudo path "::shellns:{clsid}")
}

fn standard_ns(clsid: &str) -> bool {
    const STANDARD: [&str; 11] = [
        "{088e3905-0323-4b02-9826-5d99428e115f}", "{1cf1260c-4dd0-4ebb-811f-33c572699fde}", "{24ad3ad4-a569-4530-98e1-ab02f9417aa8}",
        "{374de290-123f-4565-9164-39c4925e467b}", "{3add1653-eb32-4cb0-bbd7-dfa0abb5acca}", "{3dfdf296-dbec-4fb4-81d1-6a3438bcf4de}",
        "{a0953c92-50dc-43bf-be83-3742fed03c9c}", "{a8cdff1c-4878-43be-b5fd-f8091c1c60d0}", "{b4bfcc3a-db2c-424c-b029-7fe99a87c641}",
        "{d3162b92-9365-467a-956b-92703aca08af}", "{f86fa3ab-70d2-4fc7-9c99-fcbf05467f3a}",
    ];
    let c = clsid.to_ascii_lowercase();
    STANDARD.contains(&c.as_str())
}

fn key(path: &std::path::Path) -> String { path.to_string_lossy().trim_end_matches(['\\', '/']).to_ascii_lowercase() }

fn discover() -> Discovered {
    let _com = com();
    let mut d = Discovered { local: Vec::new(), titles: HashMap::new(), namespaces: Vec::new() };
    let mut add = |name: String, path: String| {
        let p = PathBuf::from(&path);
        if !p.is_absolute() || !p.is_dir() { return; }
        let k = key(&p);
        if let std::collections::hash_map::Entry::Vacant(e) = d.titles.entry(k) {
            e.insert(if name.trim().is_empty() { String::new() } else { name.trim().to_string() });
            d.local.push(p);
        }
    };
    for sub in winrust_common::reg::subkeys(SYNC_ROOTS) {
        let Some(clsid) = winrust_common::reg::get_text(&format!(r"{SYNC_ROOTS}\{sub}"), "NamespaceCLSID") else { continue; };
        if let Some((name, path)) = resolve(clsid.trim()) { add(name, path); }
    }
    for root in MYCOMPUTER_NS {
        for sub in winrust_common::reg::subkeys(root) {
            if !sub.starts_with('{') { continue; }
            let Some((name, _)) = resolve(&sub) else { continue; };
            let upper = name.to_ascii_uppercase();
            if name.trim().is_empty() || upper.starts_with("CLSID") || upper.starts_with("THISPC") || standard_ns(&sub) { continue; }
            let pseudo = format!("::shellns:{sub}");
            if !d.namespaces.iter().any(|(_, p)| p.eq_ignore_ascii_case(&pseudo)) {
                d.namespaces.push((name, pseudo));
            }
        }
    }
    d
}

fn cache() -> &'static Mutex<Option<Discovered>> {
    static C: OnceLock<Mutex<Option<Discovered>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(None))
}

fn ensure() -> std::sync::MutexGuard<'static, Option<Discovered>> {
    let mut g = cache().lock().unwrap_or_else(|e| e.into_inner());
    if g.is_none() { *g = Some(discover()); }
    g
}

/// Local folders of registered cloud sync roots (OneDrive/坚果云/其他 CFAPI 提供程序).
pub(super) fn local_roots() -> Vec<PathBuf> {
    ensure().as_ref().map_or_else(Vec::new, |d| d.local.clone())
}

/// Display name of a registered root, when the provider gave one.
pub(super) fn display_name(path: &std::path::Path) -> Option<String> {
    let g = cache().lock().ok()?;
    g.as_ref()?.titles.get(&key(path)).cloned().filter(|s| !s.is_empty())
}

/// Virtual shell namespaces under This PC (e.g. 百度网盘): (title, `::shellns:{CLSID}`).
pub(super) fn namespace_entries() -> Vec<(String, String)> {
    ensure().as_ref().map_or_else(Vec::new, |d| d.namespaces.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_ignores_case_and_trailing_slashes() {
        assert_eq!(key(std::path::Path::new(r"C:\Users\Me\Nutstore\1\")), key(std::path::Path::new(r"c:\users\me\nutstore\1")));
    }
}
