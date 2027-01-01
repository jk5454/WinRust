//! WinRust-themed dialogs for "Safely remove hardware": the blocked-device dialog (one row per holding program,
//! a per-program End process button with a second confirmation, Retry and Cancel) and its small notices. All of
//! them go through `winrust_common::dialog`, so they follow the active WinRust theme, colors, corners and DPI.
use super::*;
use super::devices::Device;
use super::locks::{Holder, row_summary};
use std::ptr::null_mut;
use std::time::Duration;
use winrust_common::dialog::{ask as ask_dialog, ButtonLayout, DialogButton, DialogSpec, Tone, BTN_CANCEL, BTN_PRIMARY};
use windows_sys::Win32::{
    Foundation::HWND,
    System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE},
    UI::WindowsAndMessaging::SW_SHOW,
};

const ROW_BUTTON: i32 = 1000;
const RETRY: i32 = BTN_PRIMARY;
const MAX_ROWS: usize = 6;
const ICON_EJECT: &str = "\u{E88E}";
const ICON_WARN: &str = "\u{E7BA}";

unsafe fn end_process(pid: u32) -> bool {
    let h = unsafe { OpenProcess(PROCESS_TERMINATE, 0, pid) };
    if h.is_null() { return false; }
    let ok = unsafe { TerminateProcess(h, 1) } != 0;
    unsafe { CloseHandle(h) };
    ok
}

/// A small one-button themed notice (replaces plain MessageBoxW in the eject flow).
pub(super) unsafe fn notice(icon: &'static str, tone: Tone, text: String) {
    let spec = DialogSpec {
        title: title(),
        brand: "WinRust".into(),
        heading: text,
        body: String::new(),
        bullets: Vec::new(),
        icon,
        icon_tone: tone,
        layout: ButtonLayout::Row,
        default_id: BTN_PRIMARY,
        buttons: vec![DialogButton::new(BTN_PRIMARY, tr!("topbar.close"), Some(Tone::Accent))],
    };
    let _ = ask_dialog(null_mut(), &spec);
}

/// Themed replacement for the no-programs-left Retry/Cancel prompt.
pub(super) unsafe fn retry_prompt(device: &str) -> bool {
    let spec = DialogSpec {
        title: title(),
        brand: "WinRust".into(),
        heading: title(),
        body: trf!("topbar.could_not_eject_close_any_programs_or_wi", device),
        bullets: Vec::new(),
        icon: ICON_WARN,
        icon_tone: Tone::Warn,
        layout: ButtonLayout::Row,
        default_id: BTN_CANCEL,
        buttons: vec![
            DialogButton::new(RETRY, tr!("topbar.eject_retry"), Some(Tone::Accent)),
            DialogButton::new(BTN_CANCEL, tr!("topbar.cancel"), None),
        ],
    };
    ask_dialog(null_mut(), &spec) == RETRY
}

unsafe fn confirm_end(h: &Holder) -> bool {
    let msg = trf!("topbar.end_process_confirm", h.process, h.pid);
    let (heading, body) = msg.split_once('\n').map_or((msg.clone(), String::new()), |(a, b)| (a.to_string(), b.to_string()));
    let spec = DialogSpec {
        title: title(),
        brand: "WinRust".into(),
        heading,
        body,
        bullets: Vec::new(),
        icon: ICON_WARN,
        icon_tone: Tone::Warn,
        layout: ButtonLayout::Row,
        default_id: BTN_CANCEL, // Enter must not end a process by default
        buttons: vec![
            DialogButton::new(BTN_PRIMARY, tr!("topbar.end_process"), Some(Tone::Danger)),
            DialogButton::new(BTN_CANCEL, tr!("topbar.cancel"), None),
        ],
    };
    ask_dialog(null_mut(), &spec) == BTN_PRIMARY
}

fn holder_button(id: i32, h: &Holder) -> DialogButton {
    let label = format!("{} — {} (PID {})", tr!("topbar.end_process"), h.process, h.pid);
    DialogButton::with_subtitle(id, label, row_summary(h, 72), None)
}

/// True = try to eject again (Retry or after ending a process); false = the user closed the dialog.
pub(super) unsafe fn ask(device: &Device, holders: &[Holder]) -> bool {
    if holders.is_empty() { return false; }
    let shown = holders.len().min(MAX_ROWS);
    let extra = holders.len().saturating_sub(shown);
    let mut buttons: Vec<DialogButton> = holders.iter().take(shown).enumerate().map(|(i, h)| holder_button(ROW_BUTTON + i as i32, h)).collect();
    buttons.push(DialogButton::new(RETRY, tr!("topbar.eject_retry"), Some(Tone::Accent)));
    buttons.push(DialogButton::new(BTN_CANCEL, tr!("topbar.cancel"), None));
    let spec = DialogSpec {
        title: title(),
        brand: "WinRust".into(),
        heading: trf!("topbar.eject_blocked_by_programs", device.name),
        body: if extra > 0 { format!("… +{extra}") } else { String::new() },
        bullets: Vec::new(),
        icon: ICON_EJECT,
        icon_tone: Tone::Warn,
        layout: ButtonLayout::Stacked,
        default_id: RETRY,
        buttons,
    };
    loop {
        let id = ask_dialog(null_mut(), &spec);
        if id == RETRY { return true; }
        if id >= ROW_BUTTON && id < ROW_BUTTON + shown as i32 {
            let holder = &holders[(id - ROW_BUTTON) as usize];
            if unsafe { confirm_end(holder) } {
                if unsafe { end_process(holder.pid) } {
                    std::thread::sleep(Duration::from_millis(300));
                    return true;
                }
                unsafe { notice(ICON_WARN, Tone::Warn, trf!("topbar.end_process_failed", holder.process, holder.pid)) };
            }
            continue; // keep the blocked-device dialog open for another choice
        }
        return false;
    }
}

#[allow(dead_code)]
fn keep_imports_used(_: HWND, _: u32) { let _ = SW_SHOW; }
