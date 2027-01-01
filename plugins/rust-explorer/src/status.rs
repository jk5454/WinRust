//! One "Status" column combining the two sources: Cloud Files availability (`availability.rs`) and the Git working
//! tree state (`git_status.rs`). `Row.avail` keeps the legacy name but packs both: cloud state in the low nibble,
//! Git state in the high nibble. Each source has its own switch in rust-settings and is ignored when off.
use crate::{availability, status_opts, tr};

pub(crate) const GIT_SHIFT: u8 = 4;
pub(crate) const GIT_NONE: u8 = 0;
pub(crate) const GIT_CONFLICT: u8 = 1;
pub(crate) const GIT_DELETED: u8 = 2;
pub(crate) const GIT_MODIFIED: u8 =3;
pub(crate) const GIT_RENAMED: u8 = 4;
pub(crate) const GIT_STAGED: u8 = 5;
pub(crate) const GIT_UNTRACKED: u8 = 6;

pub(crate) fn pack(cloud: u8, git: u8) -> u8 { (cloud & 0x0F) | ((git & 0x0F) << GIT_SHIFT) }
pub(crate) fn cloud_of(v: u8) -> u8 { v & 0x0F }
pub(crate) fn git_of(v: u8) -> u8 { v >> GIT_SHIFT }

pub(crate) fn cloud_visible(v: u8) -> u8 { if status_opts::cloud_on() { cloud_of(v) } else { 0 } }
pub(crate) fn git_visible(v: u8) -> u8 { if status_opts::git_on() { git_of(v) } else { 0 } }

pub(crate) fn git_priority(code: u8) -> u16 {
    match code {
        GIT_CONFLICT => 100,
        GIT_DELETED => 90,
        GIT_MODIFIED => 85,
        GIT_RENAMED => 80,
        GIT_STAGED => 75,
        GIT_UNTRACKED => 70,
        _ => 0,
    }
}

pub(crate) fn cloud_priority(code: u8) -> u16 {
    match code {
        availability::ONLINE => 60,
        availability::LOCAL => 40,
        availability::ALWAYS => 30,
        _ => 0,
    }
}

pub(crate) fn sort_key(v: u8) -> u16 {
    let git = git_visible(v);
    if has_git(git) { return 16 + (100 - git_priority(git)); }
    cloud_visible(v) as u16 // keeps the old cloud order: online(1) < local(2) < always(3)
}

pub(crate) fn git_text(code: u8) -> &'static str {
    match code {
        GIT_CONFLICT => tr!("rust_explorer.git_conflict"),
        GIT_DELETED => tr!("rust_explorer.git_deleted"),
        GIT_MODIFIED => tr!("rust_explorer.git_modified"),
        GIT_RENAMED => tr!("rust_explorer.git_renamed"),
        GIT_STAGED => tr!("rust_explorer.git_staged"),
        GIT_UNTRACKED => tr!("rust_explorer.git_untracked"),
        _ => "",
    }
}

pub(crate) fn has_git(code: u8) -> bool { (GIT_CONFLICT..=GIT_UNTRACKED).contains(&code) }

/// The cell text. With "separate badges" on, both states appear in the one cell, primary first.
pub(crate) fn text(v: u8) -> String {
    let git = git_visible(v);
    let cloud = cloud_visible(v);
    let g = if has_git(git) { git_text(git) } else { "" };
    let c = if cloud != 0 { availability::text(cloud) } else { "" };
    if g.is_empty() { return c.to_string(); }
    if c.is_empty() || !status_opts::separate_badges() { return g.to_string(); }
    if git_priority(git) >= cloud_priority(cloud) { format!("{g} · {c}") } else { format!("{c} · {g}") }
}

pub(crate) fn any(states: impl Iterator<Item = u8>) -> bool {
    states.into_iter().any(|v| cloud_visible(v) != 0 || has_git(git_visible(v)))
}

pub(crate) fn label() -> &'static str { tr!("rust_explorer.status_column") }

/// No status heading on This PC, whose rows are drives.
pub(crate) fn header(drives: bool) -> &'static str {
    if drives { "" } else { label() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::status_opts::set_for_test;

    #[test]
    fn packing_keeps_cloud_and_git_independent() {
        assert_eq!(cloud_of(pack(availability::ONLINE, GIT_MODIFIED)), availability::ONLINE);
        assert_eq!(git_of(pack(availability::ONLINE, GIT_MODIFIED)), GIT_MODIFIED);
        assert_eq!(pack(availability::ALWAYS, 0), availability::ALWAYS);
    }

    #[test]
    fn priority_and_single_vs_multi_cell_text() {
        let both = pack(availability::ONLINE, GIT_MODIFIED);
        set_for_test(true, true, false);
        assert_eq!(text(both), tr!("rust_explorer.git_modified"));
        assert!(sort_key(both) > sort_key(pack(availability::ONLINE, 0)));
        set_for_test(true, true, true);
        let both_text = text(both);
        assert!(both_text.contains(tr!("rust_explorer.git_modified")) && both_text.contains(availability::text(availability::ONLINE)));
        set_for_test(true, false, false);
        assert_eq!(text(both), availability::text(availability::ONLINE));
        set_for_test(false, true, false);
        assert_eq!(text(both), tr!("rust_explorer.git_modified"));
        set_for_test(true, false, false); // restore defaults for other tests
    }
}
