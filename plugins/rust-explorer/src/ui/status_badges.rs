//! Small status badges painted over icons/thumbnails for the unified Status column: cloud availability (when no shell
//! overlay was registered/composited) and Git working-tree state. Single badge picks the higher-priority state; with
//! "separate badges" the cloud badge sits top-right and the Git badge bottom-right.
#![allow(unsafe_op_in_unsafe_fn)]
use super::*;
use crate::status::{self, GIT_CONFLICT, GIT_DELETED, GIT_MODIFIED, GIT_RENAMED, GIT_STAGED, GIT_UNTRACKED};
use winrust_common::style::rgb;

fn side_px(px: i32) -> i32 {
    (px / 3).clamp(sc(8), sc(22)).min((px / 2).max(1))
}

fn badge_rect(icon: RECT, px: i32, top: bool) -> RECT {
    let side = side_px(px);
    let inset = (px / 24).min(sc(4)).min(((px / 2) - side).max(0));
    let right = icon.right - inset;
    if top {
        rc(right - side, icon.top + inset, right, icon.top + inset + side)
    } else {
        let bottom = icon.bottom - inset;
        rc(right - side, bottom - side, right, bottom)
    }
}

fn cloud_style(code: u8) -> (&'static str, u32) {
    match code {
        availability::ONLINE => ("\u{E753}", rgb(24, 118, 210)), // cloud
        availability::LOCAL => ("\u{E73E}", rgb(28, 150, 80)), // check mark
        availability::ALWAYS => ("\u{E840}", rgb(70, 90, 200)), // pin
        _ => ("", rgb(128, 128, 128)),
    }
}

fn git_style(code: u8) -> (&'static str, u32) {
    match code {
        GIT_CONFLICT => ("\u{E7BA}", rgb(200, 40, 40)),
        GIT_DELETED => ("\u{E74D}", rgb(190, 50, 50)),
        GIT_MODIFIED => ("\u{E70F}", rgb(210, 120, 20)),
        GIT_RENAMED => ("\u{E8AB}", rgb(60, 130, 190)),
        GIT_STAGED => ("\u{E73E}", rgb(28, 150, 80)),
        GIT_UNTRACKED => ("\u{E710}", rgb(60, 110, 200)),
        _ => ("", rgb(128, 128, 128)),
    }
}

unsafe fn draw_badge(dc: HDC, r: RECT, glyph: &str, tint: u32) {
    let side = (r.right - r.left).min(r.bottom - r.top);
    if side <= 2 || glyph.is_empty() { return; }
    let light = winrust_common::style::style().light();
    let bg = if light { winrust_common::style::card() } else { mix(pal().bg, 0, 0.35) };
    let border = mix(pal().line, pal().text, if light { 0.24 } else { 0.30 });
    let rad = sc(5).min(side / 2);
    fill(dc, r, border, rad);
    let inner = rc(r.left + 1, r.top + 1, r.right - 1, r.bottom - 1);
    if inner.right > inner.left && inner.bottom > inner.top {
        fill(dc, inner, bg, (rad - 1).max(0));
    }
    let logical = (((side as f32 / scale().max(0.5)) * 0.62).round() as i32).clamp(7, 14);
    let f = kept_font(logical, 400, winrust_common::style::icon_face()) as HFONT;
    let old = SelectObject(dc, f);
    text(dc, glyph, inner, mix(pal().text, tint, 0.65), DT_CENTER);
    SelectObject(dc, old);
}

/// Draw status badges over the icon at `(x, y, px)`. `shell_drawn` means the shell already composited its own overlay
/// icon (Nutstore/Baidu etc.), so the cloud fallback badge is skipped.
pub(crate) unsafe fn draw(dc: HDC, x: i32, y: i32, px: i32, avail: u8, shell_drawn: bool) {
    if desk() || px <= 0 { return; }
    let git = status::git_visible(avail);
    let cloud = status::cloud_visible(avail);
    let cloud_badge = (!shell_drawn && cloud != 0).then_some(cloud);
    if git == 0 && cloud_badge.is_none() { return; }
    let icon = rc(x, y, x + px, y + px);
    SetBkMode(dc, TRANSPARENT as i32);
    if crate::status_opts::separate_badges() {
        if let Some(c) = cloud_badge {
            let (g, t) = cloud_style(c);
            draw_badge(dc, badge_rect(icon, px, true), g, t);
        }
        if status::has_git(git) {
            let (g, t) = git_style(git);
            draw_badge(dc, badge_rect(icon, px, false), g, t);
        }
    } else {
        let git_wins = status::has_git(git) && status::git_priority(git) >= status::cloud_priority(cloud);
        if git_wins {
            let (g, t) = git_style(git);
            draw_badge(dc, badge_rect(icon, px, false), g, t);
        } else if let Some(c) = cloud_badge {
            let (g, t) = cloud_style(c);
            draw_badge(dc, badge_rect(icon, px, false), g, t);
        } else if status::has_git(git) {
            let (g, t) = git_style(git);
            draw_badge(dc, badge_rect(icon, px, false), g, t);
        }
    }
}
