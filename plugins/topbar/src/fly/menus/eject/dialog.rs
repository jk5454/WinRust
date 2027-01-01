//! The dialog shown when Windows refuses to eject a device: one row per program holding it, a per-program End process
//! button with a second confirmation, Retry (try to eject again) and Cancel. The bar stays responsive; this runs on the
//! worker that asked for the eject.
use super::*;
use super::devices::Device;
use super::locks::{Holder, row_summary};
use std::cell::Cell;
use windows_sys::Win32::{
    Foundation::{CloseHandle, HWND, LPARAM, RECT, WPARAM},
    Graphics::Gdi::{CreateFontW, DeleteObject, GetMonitorInfoW, MonitorFromWindow, HFONT, MONITORINFO, MONITOR_DEFAULTTONEAREST},
    System::{LibraryLoader::GetModuleHandleW, SystemServices::SS_NOPREFIX, Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE}},
    UI::{
        HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow},
        Input::KeyboardAndMouse::SetFocus,
        WindowsAndMessaging::{
            BS_DEFPUSHBUTTON, DialogBoxIndirectParamW, EndDialog, GWLP_USERDATA, GetDlgItem, GetWindowLongPtrW,
            IDCANCEL, IDOK, IDRETRY, IDYES, MB_DEFBUTTON2, MB_ICONWARNING, MB_OK, MB_SETFOREGROUND, MB_YESNO, MessageBoxW,
            SWP_NOACTIVATE, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, SetWindowTextW, WM_COMMAND, WM_INITDIALOG,
            WM_SETFONT, WS_CAPTION, WS_CHILD, WS_POPUP, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE, DS_MODALFRAME, HWND_TOPMOST, CreateWindowExW,
        },
    },
};

const STYLE: u32 = WS_POPUP | WS_CAPTION | WS_SYSMENU | DS_MODALFRAME as u32;
const EXSTYLE: u32 = WS_EX_TOPMOST;
const ROW_BUTTON: i32 = 1000;

struct State<'a> {
    device: &'a str,
    holders: &'a [Holder],
    font: Cell<HFONT>,
}

unsafe fn confirm_end(hwnd: HWND, h: &Holder) -> bool {
    let msg = trf!("topbar.end_process_confirm", h.process, h.pid);
    MessageBoxW(hwnd, wide(&msg).as_ptr(), wide(&title()).as_ptr(), MB_YESNO | MB_DEFBUTTON2 | MB_ICONWARNING | MB_SETFOREGROUND) == IDYES
}

unsafe fn end_process(pid: u32) -> bool {
    let h = OpenProcess(PROCESS_TERMINATE, 0, pid);
    if h.is_null() { return false; }
    let ok = TerminateProcess(h, 1) != 0;
    CloseHandle(h);
    ok
}

unsafe fn init(hwnd: HWND, st: &State<'_>) -> bool {
    let dpi = GetDpiForWindow(hwnd).max(96) as i32;
    let px = |n: i32| (n * dpi + 48) / 96;
    let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
    let mut info: MONITORINFO = zeroed();
    info.cbSize = size_of::<MONITORINFO>() as u32;
    if GetMonitorInfoW(monitor, &mut info) == 0 { return false; }
    let work = info.rcWork;
    let width = px(660).min(work.right - work.left - px(40)).max(px(420));
    let (head_h, row_h, foot_h) = (px(58), px(48), px(58));
    let max_rows = (((work.bottom - work.top - px(40) - head_h - foot_h) / row_h).max(1) as usize).min(10);
    let rows = st.holders.len().min(max_rows);
    let extra = st.holders.len().saturating_sub(rows);
    let extra_h = if extra > 0 { px(24) } else { 0 };
    let height = head_h + rows as i32 * row_h + extra_h + foot_h;
    let mut rc = RECT { left: 0, top: 0, right: width, bottom: height };
    AdjustWindowRectExForDpi(&mut rc, STYLE, 0, EXSTYLE, dpi as u32);
    let (w, hgt) = (rc.right - rc.left, rc.bottom - rc.top);
    let x = work.left + (work.right - work.left - w) / 2;
    let y = work.top + (work.bottom - work.top - hgt) / 2;
    SetWindowTextW(hwnd, wide(&title()).as_ptr());
    if SetWindowPos(hwnd, HWND_TOPMOST, x, y, w, hgt, SWP_NOACTIVATE) == 0 { return false; }
    let font = CreateFontW(-px(14), 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, wide(ui_face()).as_ptr());
    st.font.set(font);
    let mk = |class: &str, text: &str, style: u32, x: i32, y: i32, w: i32, h: i32, id: i32| -> HWND {
        let child = CreateWindowExW(0, wide(class).as_ptr(), wide(text).as_ptr(), WS_CHILD | WS_VISIBLE | style, x, y, w, h, hwnd, id as HMENU, GetModuleHandleW(null()), null());
        if !child.is_null() && !font.is_null() { SendMessageW(child, WM_SETFONT, font as usize, 1); }
        child
    };
    let head = trf!("topbar.eject_blocked_by_programs", st.device);
    if mk("STATIC", &head, SS_NOPREFIX, px(16), px(14), width - px(32), head_h - px(12), 0).is_null() { return false; }
    let btn_w = px(112);
    let btn_h = px(30);
    for (i, holder) in st.holders.iter().take(rows).enumerate() {
        let y = head_h + i as i32 * row_h;
        let text = format!("{} (PID {})\n{}", holder.process, holder.pid, row_summary(holder, 72));
        if mk("STATIC", &text, SS_NOPREFIX, px(16), y + px(2), width - px(32) - btn_w - px(12), row_h - px(6), 0).is_null() { return false; }
        let label = tr!("topbar.end_process");
        if mk("BUTTON", label, WS_TABSTOP, width - px(16) - btn_w, y + (row_h - btn_h) / 2, btn_w, btn_h, ROW_BUTTON + i as i32).is_null() { return false; }
    }
    let mut y = head_h + rows as i32 * row_h;
    if extra > 0 {
        let more = format!("… +{extra}");
        if mk("STATIC", &more, SS_NOPREFIX, px(16), y + px(2), width - px(32), px(20), 0).is_null() { return false; }
        y += extra_h;
    }
    let (bw, bh, gap) = (px(120), px(32), px(10));
    let cancel_x = width - px(16) - bw;
    let retry = tr!("topbar.eject_retry");
    let cancel = tr!("topbar.cancel");
    if mk("BUTTON", retry, WS_TABSTOP | BS_DEFPUSHBUTTON as u32, cancel_x - gap - bw, y + px(12), bw, bh, IDRETRY).is_null() { return false; }
    if mk("BUTTON", cancel, WS_TABSTOP, cancel_x, y + px(12), bw, bh, IDCANCEL).is_null() { return false; }
    SetFocus(GetDlgItem(hwnd, IDRETRY));
    SetForegroundWindow(hwnd);
    true
}

unsafe extern "system" fn dialog_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    if msg == WM_INITDIALOG {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, lp);
        if !init(hwnd, &*(lp as *const State)) { EndDialog(hwnd, IDCANCEL as isize); }
        return 0;
    }
    let Some(st) = (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const State).as_ref() else { return 0; };
    match msg {
        WM_CLOSE => { EndDialog(hwnd, IDCANCEL as isize); }
        WM_COMMAND if wp >> 16 == 0 => {
            let id = (wp & 0xffff) as i32;
            if id == IDRETRY || id == IDOK {
                EndDialog(hwnd, IDRETRY as isize);
                return 1;
            }
            if id == IDCANCEL {
                EndDialog(hwnd, IDCANCEL as isize);
                return 1;
            }
            if id >= ROW_BUTTON && id < ROW_BUTTON + st.holders.len() as i32 {
                let holder = &st.holders[(id - ROW_BUTTON) as usize];
                if confirm_end(hwnd, holder) {
                    if end_process(holder.pid) {
                        std::thread::sleep(std::time::Duration::from_millis(300));
                        EndDialog(hwnd, IDRETRY as isize);
                    } else {
                        let msg = trf!("topbar.end_process_failed", holder.process, holder.pid);
                        MessageBoxW(hwnd, wide(&msg).as_ptr(), wide(&title()).as_ptr(), MB_OK | MB_ICONWARNING | MB_SETFOREGROUND);
                    }
                }
                return 1;
            }
        }
        _ => {}
    }
    0
}

/// True = try to eject again (Retry or after ending a process); false = the user closed the dialog.
pub(super) unsafe fn ask(device: &Device, holders: &[Holder]) -> bool {
    if holders.is_empty() { return false; }
    let st = State { device: &device.name, holders, font: Cell::new(null_mut()) };
    let template = [STYLE, EXSTYLE, 0, 0, 0, 0];
    let answer = DialogBoxIndirectParamW(GetModuleHandleW(null()), template.as_ptr().cast(), null_mut(), Some(dialog_proc), &st as *const State as isize) as i32;
    if !st.font.get().is_null() { DeleteObject(st.font.get()); }
    answer == IDRETRY
}
