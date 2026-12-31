//! Owner of newly made items: an elevated window would leave them owned by BUILTIN\Administrators instead of the
//! user, and tools that compare the owner with the current user (git: "detected dubious ownership") then refuse them.

use std::{os::windows::ffi::OsStrExt, path::Path, ptr};
use windows_sys::Win32::{
    Foundation::CloseHandle,
    Security::{
        Authorization::{SetNamedSecurityInfoW, SE_FILE_OBJECT},
        GetLengthSid, GetTokenInformation, TokenUser, OWNER_SECURITY_INFORMATION, TOKEN_QUERY, TOKEN_USER,
    },
    System::Threading::{GetCurrentProcess, OpenProcessToken},
};

/// The SID of the user this process runs as: an elevated token still names the user, not the Administrators group.
fn user_sid() -> Option<Vec<u8>> {
    unsafe {
        let mut tok = ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok) == 0 {
            return None;
        }
        let mut buf = [0u64; 64]; // TOKEN_USER followed by the SID; u64 keeps it aligned
        let mut need = 0u32;
        let ok = GetTokenInformation(tok, TokenUser, buf.as_mut_ptr().cast(), size_of_val(&buf) as u32, &mut need) != 0;
        CloseHandle(tok);
        if !ok {
            return None;
        }
        let sid = (*(buf.as_ptr() as *const TOKEN_USER)).User.Sid;
        if sid.is_null() {
            return None;
        }
        let len = GetLengthSid(sid);
        if len == 0 || len as usize > size_of_val(&buf) {
            return None;
        }
        Some(std::slice::from_raw_parts(sid.cast::<u8>(), len as usize).to_vec())
    }
}

/// Gives `path` to the user this runs as. False when the owner could not be set; the item itself is untouched.
pub(crate) fn to_current_user(path: &Path) -> bool {
    let Some(sid) = user_sid() else {
        return false;
    };
    let mut name: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    unsafe { SetNamedSecurityInfoW(name.as_mut_ptr(), SE_FILE_OBJECT, OWNER_SECURITY_INFORMATION, sid.as_ptr() as *mut _, ptr::null_mut(), ptr::null(), ptr::null()) == 0 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::{
            Authorization::{ConvertSidToStringSidW, GetNamedSecurityInfoW},
            OWNER_SECURITY_INFORMATION as OWNER,
        },
    };

    fn sid_text(sid: *mut std::ffi::c_void) -> String {
        unsafe {
            let mut text = ptr::null_mut();
            assert_ne!(ConvertSidToStringSidW(sid, &mut text), 0);
            let n = (0..).take_while(|&i| *text.add(i) != 0).count();
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(text, n));
            LocalFree(text as _);
            s
        }
    }

    fn owner_of(path: &Path) -> String {
        let mut name: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        unsafe {
            let (mut sid, mut sd) = (ptr::null_mut(), ptr::null_mut());
            assert_eq!(GetNamedSecurityInfoW(name.as_mut_ptr(), SE_FILE_OBJECT, OWNER, &mut sid, ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), &mut sd), 0);
            let s = sid_text(sid);
            LocalFree(sd as _);
            s
        }
    }

    #[test]
    fn a_new_item_belongs_to_the_user_running_the_test() {
        let d = std::env::temp_dir().join(format!("rx-owner-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir(&d).unwrap();
        let folder = d.join("dir");
        let file = d.join("file.txt");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(&file, "").unwrap();
        let me = {
            let tok = user_sid().unwrap();
            sid_text(tok.as_ptr() as *mut std::ffi::c_void)
        };
        assert!(to_current_user(&folder) && to_current_user(&file));
        assert_eq!(owner_of(&folder), me);
        assert_eq!(owner_of(&file), me);
        assert!(!to_current_user(&d.join("missing")), "a missing path has no owner to set");
        let _ = std::fs::remove_dir_all(&d);
    }
}
