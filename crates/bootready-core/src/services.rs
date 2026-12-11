//! Tracks auto-start (non-delayed, non-trigger) Win32 services until they have started.
//!
//! The service set is read once from the registry (cheaper than per-service SCM RPCs).
//! Each check is a single `EnumServicesStatusExW` call.

use std::collections::HashSet;
use std::ptr::{null, null_mut};

use windows_sys::Win32::System::Registry::{RegEnumKeyExW, HKEY_LOCAL_MACHINE};
use windows_sys::Win32::System::Services::{
    CloseServiceHandle, EnumServicesStatusExW, OpenSCManagerW, ENUM_SERVICE_STATUS_PROCESSW,
    SC_ENUM_PROCESS_INFO, SC_HANDLE, SC_MANAGER_ENUMERATE_SERVICE, SERVICE_START_PENDING,
    SERVICE_STATE_ALL, SERVICE_STOPPED, SERVICE_WIN32,
};

use crate::util::{from_pwstr, from_wide, reg_dword, RegKey};

pub const SERVICES_KEY: &str = "SYSTEM\\CurrentControlSet\\Services";
const ERROR_SERVICE_NEVER_STARTED: u32 = 1077;
const START_AUTO: u32 = 2;
const TYPE_WIN32: u32 = 0x10 | 0x20; // own process | share process
const TYPE_USER_SERVICE: u32 = 0x40;

pub struct Services {
    expected: HashSet<String>,
    scm: SC_HANDLE,
    done: bool,
}

/// Names (lowercase) of services configured as plain automatic start.
pub fn auto_start_services() -> HashSet<String> {
    let mut set = HashSet::new();
    let Some(root) = RegKey::open(HKEY_LOCAL_MACHINE, SERVICES_KEY) else {
        return set;
    };
    let mut i = 0u32;
    loop {
        let mut name = [0u16; 256];
        let mut len = name.len() as u32;
        let rc = unsafe {
            RegEnumKeyExW(
                root.0,
                i,
                name.as_mut_ptr(),
                &mut len,
                null(),
                null_mut(),
                null_mut(),
                null_mut(),
            )
        };
        if rc != 0 {
            break;
        }
        i += 1;
        let name = from_wide(&name[..len as usize]);
        let sub = format!("{SERVICES_KEY}\\{name}");
        if reg_dword(HKEY_LOCAL_MACHINE, &sub, "Start") != Some(START_AUTO) {
            continue;
        }
        let ty = reg_dword(HKEY_LOCAL_MACHINE, &sub, "Type").unwrap_or(0);
        if ty & TYPE_WIN32 == 0 || ty & TYPE_USER_SERVICE != 0 {
            continue; // drivers and per-user service templates
        }
        if reg_dword(HKEY_LOCAL_MACHINE, &sub, "DelayedAutostart") == Some(1) {
            continue;
        }
        if RegKey::open(HKEY_LOCAL_MACHINE, &format!("{sub}\\TriggerInfo")).is_some() {
            continue;
        }
        set.insert(name.to_lowercase());
    }
    set
}

impl Services {
    pub fn new() -> Self {
        let expected = auto_start_services();
        let scm = unsafe { OpenSCManagerW(null(), null(), SC_MANAGER_ENUMERATE_SERVICE) };
        Services {
            done: scm.is_null() || expected.is_empty(),
            expected,
            scm,
        }
    }

    pub fn count(&self) -> usize {
        self.expected.len()
    }

    /// Services still starting / not yet started. Latches once empty.
    pub fn pending(&mut self) -> Vec<String> {
        if self.done {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut buf: Vec<u8> = vec![0; 128 * 1024];
        let mut resume = 0u32;
        loop {
            let mut needed = 0u32;
            let mut returned = 0u32;
            let ok = unsafe {
                EnumServicesStatusExW(
                    self.scm,
                    SC_ENUM_PROCESS_INFO,
                    SERVICE_WIN32,
                    SERVICE_STATE_ALL,
                    buf.as_mut_ptr(),
                    buf.len() as u32,
                    &mut needed,
                    &mut returned,
                    &mut resume,
                    null(),
                )
            };
            let entries = buf.as_ptr() as *const ENUM_SERVICE_STATUS_PROCESSW;
            for k in 0..returned as usize {
                let e = unsafe { &*entries.add(k) };
                let st = &e.ServiceStatusProcess;
                let waiting = st.dwCurrentState == SERVICE_START_PENDING
                    || (st.dwCurrentState == SERVICE_STOPPED
                        && st.dwWin32ExitCode == ERROR_SERVICE_NEVER_STARTED);
                if waiting {
                    let name = unsafe { from_pwstr(e.lpServiceName) };
                    if self.expected.contains(&name.to_lowercase()) {
                        out.push(name);
                    }
                }
            }
            if ok != 0 {
                break;
            }
            // ERROR_MORE_DATA: grow if needed and continue from `resume`.
            if needed as usize > buf.len() {
                buf.resize(needed as usize, 0);
            } else if returned == 0 {
                break; // hard failure; don't block readiness on it
            }
        }
        if out.is_empty() {
            self.done = true;
        }
        out
    }
}

impl Drop for Services {
    fn drop(&mut self) {
        if !self.scm.is_null() {
            unsafe { CloseServiceHandle(self.scm) };
        }
    }
}

/// Display name (indirect strings resolved) and image path of a service.
pub fn service_info(name: &str) -> (String, String) {
    use crate::util::{reg_string, wide};
    use windows_sys::Win32::UI::Shell::SHLoadIndirectString;
    let sub = format!("{SERVICES_KEY}\\{name}");
    let image = reg_string(HKEY_LOCAL_MACHINE, &sub, "ImagePath").unwrap_or_default();
    let mut display = reg_string(HKEY_LOCAL_MACHINE, &sub, "DisplayName").unwrap_or_else(|| name.to_string());
    if display.starts_with('@') {
        let src = wide(&display);
        let mut out = [0u16; 512];
        let hr = unsafe { SHLoadIndirectString(src.as_ptr(), out.as_mut_ptr(), out.len() as u32, null_mut()) };
        display = if hr == 0 { from_wide(&out) } else { name.to_string() };
    }
    (display, image)
}

/// True if the image path points inside the Windows directory.
pub fn is_windows_binary(image_path: &str) -> bool {
    let p = image_path.trim().trim_start_matches('"').to_lowercase();
    let windir = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into()).to_lowercase();
    p.starts_with("%systemroot%") || p.starts_with(&windir) || p.starts_with("\\systemroot") || p.starts_with("system32\\")
}
