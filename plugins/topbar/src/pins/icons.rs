//! Pin icons load off the UI thread.
//!
//! The shell's first icon extraction after sign-in can take seconds (one pinned shortcut took 14 s on a cold machine
//! while the shell was starting). Doing that in `load_pins` held up the bar's windows and with them the tray host: on a
//! cold boot rs-shell's wait ran out before the bar existed, the Run entries started without a tray host and Windows
//! Security's tray icon was lost. `load_pins` now reads shortcuts, targets and arguments only and queues the missing
//! icons here; the workers render them, and `PIN_ICON_READY` makes the bar install and draw them.

use super::*;
use std::collections::{HashSet, VecDeque};
use std::sync::{Condvar, Mutex, OnceLock};

type Job = (Vec<u16>, String, u64); // shortcut, target, generation
type Ready = (Vec<u16>, String, u64, isize); // the same and the rendered icon (HICON as isize)

#[derive(Default)]
struct Queue {
    generation: u64,
    jobs: VecDeque<Job>,
    queued: HashSet<Vec<u16>>,
}

static WORK: OnceLock<(Mutex<Queue>, Condvar)> = OnceLock::new();
static DONE: Mutex<Vec<Ready>> = Mutex::new(Vec::new());

fn work() -> &'static (Mutex<Queue>, Condvar) {
    WORK.get_or_init(|| {
        // several: a first extraction can take seconds, and the other pins must not wait behind it (as in fly/appicons)
        for _ in 0..4 {
            crate::shared::spawn(|| unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
                let (lock, cvar) = work();
                loop {
                    let (lnk, target, generation) = {
                        let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            if let Some(job) = q.jobs.pop_front() {
                                q.queued.remove(&job.0);
                                break job;
                            }
                            q = cvar.wait(q).unwrap_or_else(|e| e.into_inner());
                        }
                    };
                    let ic = lnk_icon(&lnk, &target);
                    let current = lock.lock().unwrap_or_else(|e| e.into_inner()).generation == generation;
                    if !current {
                        if !ic.is_null() {
                            DestroyIcon(ic);
                        }
                        continue;
                    }
                    DONE.lock().unwrap_or_else(|e| e.into_inner()).push((lnk, target, generation, ic as isize));
                    // the bar handle is stored after the window exists; an icon can finish before that
                    let bar = BAR.load(Relaxed) as HWND;
                    if !bar.is_null() {
                        PostMessageW(bar, crate::PIN_ICON_READY, 0, 0);
                    }
                }
            });
        }
        (Mutex::new(Queue::default()), Condvar::new())
    })
}

fn current_generation() -> u64 {
    WORK.get().map_or(0, |(lock, _)| lock.lock().unwrap_or_else(|e| e.into_inner()).generation)
}

/// Asks for the icon of one pin (`target` as `lnk_icon` takes it). The answer comes as `PIN_ICON_READY`.
pub(crate) fn request(lnk: Vec<u16>, target: String) {
    let (lock, cvar) = work();
    let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
    if q.queued.insert(lnk.clone()) {
        let generation = q.generation;
        q.jobs.push_back((lnk, target, generation));
        drop(q);
        cvar.notify_one();
    }
}

/// A new `load_pins` pass: what an earlier one queued or finished late is dropped (its icons would belong to pins that
/// may be gone).
pub(crate) fn reset() {
    if let Some((lock, _)) = WORK.get() {
        let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
        q.generation = q.generation.wrapping_add(1);
        q.jobs.clear();
        q.queued.clear();
    }
    for (_, _, _, raw) in DONE.lock().unwrap_or_else(|e| e.into_inner()).drain(..) {
        let ic = raw as HICON;
        if !ic.is_null() {
            unsafe { DestroyIcon(ic) };
        }
    }
}

/// Icons that finished before the bar stored its handle: post the message the worker could not post itself.
pub(crate) fn post_if_ready(hwnd: HWND) {
    if !DONE.lock().unwrap_or_else(|e| e.into_inner()).is_empty() && !hwnd.is_null() {
        unsafe { PostMessageW(hwnd, crate::PIN_ICON_READY, 0, 0) };
    }
}

/// `PIN_ICON_READY`: gives the finished icons to their pins, redraws, and writes the pins log again. True when
/// something changed.
pub(crate) unsafe fn install_ready(hwnd: HWND) -> bool {
    let ready: Vec<Ready> = std::mem::take(&mut *DONE.lock().unwrap_or_else(|e| e.into_inner()));
    if ready.is_empty() {
        return false;
    }
    let generation = current_generation();
    let mut changed = false;
    PINS.with_borrow_mut(|pins| {
        for (lnk, target, g, raw) in ready {
            let ic = raw as HICON;
            if g != generation {
                if !ic.is_null() {
                    DestroyIcon(ic);
                }
                continue;
            }
            if !ic.is_null() && let Some(p) = pins.iter_mut().find(|p| p.lnk == lnk && p.target == target) {
                if !p.icon.is_null() {
                    DestroyIcon(p.icon);
                }
                p.icon = ic;
                changed = true;
            } else if !ic.is_null() {
                DestroyIcon(ic);
            }
        }
    });
    if changed {
        super::load::write_pins_log();
        crate::mac::forget_icons();
        crate::icon_contrast::clear_cache();
        crate::buttons::refresh_buttons();
        if !hwnd.is_null() {
            InvalidateRect(hwnd, null(), 0);
        }
        crate::second::invalidate();
    }
    changed
}
