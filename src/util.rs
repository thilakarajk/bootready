//! Small shared helpers: UTF-16 conversion, registry reads, paths.

use std::path::PathBuf;
use std::ptr::null_mut;

use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegGetValueW, RegOpenKeyExW, HKEY, KEY_READ, RRF_RT_REG_BINARY, RRF_RT_REG_DWORD,
};

/// Null-terminated UTF-16 string for Win32 calls.
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// UTF-16 buffer (possibly null-terminated) to String.
pub fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// Null-terminated UTF-16 pointer to String.
///
/// # Safety
/// `p` must be null or point to a valid null-terminated UTF-16 string.
pub unsafe fn from_pwstr(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut len = 0;
    while *p.add(len) != 0 {
        len += 1;
    }
    String::from_utf16_lossy(std::slice::from_raw_parts(p, len))
}

/// RAII wrapper for an open registry key.
pub struct RegKey(pub HKEY);

impl RegKey {
    pub fn open(root: HKEY, path: &str) -> Option<RegKey> {
        let mut key: HKEY = null_mut();
        let p = wide(path);
        let rc = unsafe { RegOpenKeyExW(root, p.as_ptr(), 0, KEY_READ, &mut key) };
        (rc == 0).then_some(RegKey(key))
    }
}

impl Drop for RegKey {
    fn drop(&mut self) {
        unsafe { RegCloseKey(self.0) };
    }
}

/// Read a DWORD value at `root\subkey\name`.
pub fn reg_dword(root: HKEY, subkey: &str, name: &str) -> Option<u32> {
    let sk = wide(subkey);
    let nm = wide(name);
    let mut v: u32 = 0;
    let mut sz: u32 = 4;
    let rc = unsafe {
        RegGetValueW(
            root,
            sk.as_ptr(),
            nm.as_ptr(),
            RRF_RT_REG_DWORD,
            null_mut(),
            &mut v as *mut u32 as *mut _,
            &mut sz,
        )
    };
    (rc == 0).then_some(v)
}

/// Read the first byte of a REG_BINARY value (used for StartupApproved flags).
pub fn reg_binary_first_byte(root: HKEY, subkey: &str, name: &str) -> Option<u8> {
    let sk = wide(subkey);
    let nm = wide(name);
    let mut buf = [0u8; 64];
    let mut sz: u32 = buf.len() as u32;
    let rc = unsafe {
        RegGetValueW(
            root,
            sk.as_ptr(),
            nm.as_ptr(),
            RRF_RT_REG_BINARY,
            null_mut(),
            buf.as_mut_ptr() as *mut _,
            &mut sz,
        )
    };
    (rc == 0 && sz > 0).then_some(buf[0])
}

/// `%LOCALAPPDATA%\bootready`, created on demand.
pub fn data_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join("bootready");
    let _ = std::fs::create_dir_all(&dir);
    dir
}
