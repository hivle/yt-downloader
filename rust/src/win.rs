//! Small pieces of Windows the app needs: the registry, the system's own
//! programs, and whether the clipboard has changed.

use std::path::PathBuf;

#[link(name = "advapi32")]
extern "system" {
    fn RegGetValueW(
        key: isize,
        sub_key: *const u16,
        value: *const u16,
        flags: u32,
        kind: *mut u32,
        data: *mut core::ffi::c_void,
        size: *mut u32,
    ) -> i32;
    fn RegSetKeyValueW(
        key: isize,
        sub_key: *const u16,
        value: *const u16,
        kind: u32,
        data: *const core::ffi::c_void,
        size: u32,
    ) -> i32;
    fn RegDeleteTreeW(key: isize, sub_key: *const u16) -> i32;
}
#[link(name = "kernel32")]
extern "system" {
    fn SetFileAttributesW(path: *const u16, attributes: u32) -> i32;
}
#[link(name = "user32")]
extern "system" {
    fn GetClipboardSequenceNumber() -> u32;
}

/// HKEY_CURRENT_USER: a 32-bit constant, extended with its sign.
const USER: isize = 0x8000_0001u32 as i32 as isize;
const REG_SZ: u32 = 1;
const RRF_RT_REG_SZ: u32 = 0x2;
const RRF_RT_REG_DWORD: u32 = 0x10;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// A text value under the user's own settings.
pub fn user_text(key: &str, value: &str) -> Option<String> {
    let (key, value) = (wide(key), wide(value));
    let mut buf = vec![0u16; 4096];
    let mut size = (buf.len() * 2) as u32;
    let failed = unsafe {
        RegGetValueW(
            USER,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buf.as_mut_ptr() as *mut _,
            &mut size,
        )
    };
    if failed != 0 {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..end]))
}

/// A number under the user's own settings.
pub fn user_number(key: &str, value: &str) -> Option<u32> {
    let (key, value) = (wide(key), wide(value));
    let (mut number, mut size) = (0u32, 4u32);
    let failed = unsafe {
        RegGetValueW(
            USER,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            &mut number as *mut u32 as *mut _,
            &mut size,
        )
    };
    (failed == 0).then_some(number)
}

/// Writes a text value, making the key if needed.
pub fn set_user_text(key: &str, value: &str, text: &str) -> bool {
    let (key, value, text) = (wide(key), wide(value), wide(text));
    unsafe {
        RegSetKeyValueW(USER, key.as_ptr(), value.as_ptr(), REG_SZ, text.as_ptr() as *const _, (text.len() * 2) as u32) == 0
    }
}

pub fn delete_user_key(key: &str) {
    let key = wide(key);
    unsafe { RegDeleteTreeW(USER, key.as_ptr()) };
}

/// One of Windows' own programs by its full path. By name alone, a file of the
/// same name lying beside the app would be started instead.
pub fn system_program(name: &str) -> PathBuf {
    match std::env::var_os("SystemRoot") {
        Some(root) => {
            let root = PathBuf::from(root);
            if name.eq_ignore_ascii_case("explorer.exe") { root.join(name) } else { root.join("System32").join(name) }
        }
        None => name.into(),
    }
}

/// Keeps a folder out of sight in Explorer.
pub fn hide_file(path: &std::path::Path) {
    use std::os::windows::ffi::OsStrExt;
    const HIDDEN: u32 = 0x2;
    let path: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    unsafe { SetFileAttributesW(path.as_ptr(), HIDDEN) };
}

/// Goes up every time anything is copied.
pub fn clipboard_number() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

/// The proxy set in Windows' settings, as an address ureq understands.
pub fn system_proxy() -> Option<String> {
    const KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Internet Settings";
    if user_number(KEY, "ProxyEnable") != Some(1) {
        return None;
    }
    crate::tools::pick_proxy(&user_text(KEY, "ProxyServer")?)
}
