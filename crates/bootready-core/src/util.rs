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
    unsafe {
        let mut len = 0;
        while *p.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(p, len))
    }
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

/// Read a REG_SZ / REG_EXPAND_SZ value (not expanded).
pub fn reg_string(root: HKEY, subkey: &str, name: &str) -> Option<String> {
    use windows_sys::Win32::System::Registry::{RRF_NOEXPAND, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ};
    let sk = wide(subkey);
    let nm = wide(name);
    let mut buf = vec![0u16; 2048];
    let mut sz: u32 = (buf.len() * 2) as u32;
    let rc = unsafe {
        RegGetValueW(
            root,
            sk.as_ptr(),
            nm.as_ptr(),
            RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND,
            null_mut(),
            buf.as_mut_ptr() as *mut _,
            &mut sz,
        )
    };
    (rc == 0).then(|| from_wide(&buf[..(sz as usize / 2).min(buf.len())]))
}

/// Read a whole REG_BINARY value.
pub fn reg_binary(root: HKEY, subkey: &str, name: &str) -> Option<Vec<u8>> {
    let sk = wide(subkey);
    let nm = wide(name);
    let mut buf = vec![0u8; 256];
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
    (rc == 0).then(|| {
        buf.truncate(sz as usize);
        buf
    })
}

/// Write a REG_BINARY value, creating the key if needed.
pub fn reg_set_binary(root: HKEY, subkey: &str, name: &str, data: &[u8]) -> Result<(), String> {
    use windows_sys::Win32::System::Registry::{RegSetKeyValueW, REG_BINARY};
    let sk = wide(subkey);
    let nm = wide(name);
    let rc = unsafe {
        RegSetKeyValueW(root, sk.as_ptr(), nm.as_ptr(), REG_BINARY, data.as_ptr() as *const _, data.len() as u32)
    };
    if rc == 0 { Ok(()) } else { Err(format!("registry write {subkey}\\{name} failed ({rc})")) }
}

/// Delete a registry value (missing value is not an error).
pub fn reg_delete_value(root: HKEY, subkey: &str, name: &str) -> Result<(), String> {
    use windows_sys::Win32::System::Registry::RegDeleteKeyValueW;
    let sk = wide(subkey);
    let nm = wide(name);
    let rc = unsafe { RegDeleteKeyValueW(root, sk.as_ptr(), nm.as_ptr()) };
    if rc == 0 || rc == 2 { Ok(()) } else { Err(format!("registry delete {subkey}\\{name} failed ({rc})")) }
}

/// Windows apps theme: true when the user picked dark mode.
pub fn dark_mode() -> bool {
    reg_dword(
        windows_sys::Win32::System::Registry::HKEY_CURRENT_USER,
        "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize",
        "AppsUseLightTheme",
    ) == Some(0)
}

/// System accent colour as (r, g, b), if set.
pub fn accent_rgb() -> Option<(u8, u8, u8)> {
    // DWORD is 0xAABBGGRR.
    let v = reg_dword(
        windows_sys::Win32::System::Registry::HKEY_CURRENT_USER,
        "Software\\Microsoft\\Windows\\DWM",
        "AccentColor",
    )?;
    Some((v as u8, (v >> 8) as u8, (v >> 16) as u8))
}

/// Hex helpers for the undo journal.
pub fn to_hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn from_hex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
}
