//! Startup-time estimate: hardware profile → heuristic, refined by real logons.
//! State lives in %LOCALAPPDATA%\bootready\state.txt as `key=value` lines.

use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::Win32::System::Ioctl::{
    PropertyStandardQuery, StorageDeviceSeekPenaltyProperty, DEVICE_SEEK_PENALTY_DESCRIPTOR,
    IOCTL_STORAGE_QUERY_PROPERTY, STORAGE_PROPERTY_QUERY,
};
use windows_sys::Win32::System::SystemInformation::{
    GetSystemInfo, GlobalMemoryStatusEx, MEMORYSTATUSEX,
};
use windows_sys::Win32::System::IO::DeviceIoControl;

use crate::util::{data_dir, wide};

/// Weight of a new real measurement in the running average.
const LEARN_RATE: f64 = 0.3;

pub struct Profile {
    pub cores: u32,
    pub ram_gb: f64,
    pub ssd: Option<bool>,
    pub startup_apps: usize,
    pub auto_services: usize,
}

impl Profile {
    pub fn detect() -> Profile {
        let cores = unsafe {
            let mut si = std::mem::zeroed();
            GetSystemInfo(&mut si);
            si.dwNumberOfProcessors
        };
        let ram_gb = unsafe {
            let mut ms: MEMORYSTATUSEX = std::mem::zeroed();
            ms.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
            GlobalMemoryStatusEx(&mut ms);
            ms.ullTotalPhys as f64 / (1024.0 * 1024.0 * 1024.0)
        };
        Profile {
            cores,
            ram_gb,
            ssd: system_drive_is_ssd(),
            startup_apps: crate::startup_apps::StartupApps::new().count(),
            auto_services: crate::services::auto_start_services().len(),
        }
    }

    /// Heuristic seconds from logon until the system settles.
    pub fn heuristic_secs(&self) -> f64 {
        let hdd = self.ssd == Some(false);
        let mut s = if hdd { 60.0 } else { 20.0 };
        s += self.startup_apps as f64 * if hdd { 5.0 } else { 2.5 };
        s += self.auto_services as f64 * 0.1;
        s *= match self.cores {
            0..=2 => 1.5,
            3..=4 => 1.2,
            _ => 1.0,
        };
        if self.ram_gb < 7.5 {
            s *= 1.3;
        }
        s.clamp(15.0, 300.0)
    }

    pub fn summary(&self) -> String {
        let disk = match self.ssd {
            Some(true) => "SSD",
            Some(false) => "HDD",
            None => "unknown-disk",
        };
        format!(
            "{} cores, {:.0} GB RAM, {}, {} startup apps, {} auto services",
            self.cores, self.ram_gb, disk, self.startup_apps, self.auto_services
        )
    }
}

/// `Some(true)` if the system drive has no seek penalty (SSD/NVMe).
fn system_drive_is_ssd() -> Option<bool> {
    let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
    let path = wide(&format!("\\\\.\\{drive}"));
    unsafe {
        let h = CreateFileW(
            path.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            null(),
            OPEN_EXISTING,
            0,
            null_mut(),
        );
        if h == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut q: STORAGE_PROPERTY_QUERY = std::mem::zeroed();
        q.PropertyId = StorageDeviceSeekPenaltyProperty;
        q.QueryType = PropertyStandardQuery;
        let mut out: DEVICE_SEEK_PENALTY_DESCRIPTOR = std::mem::zeroed();
        let mut ret = 0u32;
        let ok = DeviceIoControl(
            h,
            IOCTL_STORAGE_QUERY_PROPERTY,
            &q as *const _ as *const _,
            std::mem::size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            &mut out as *mut _ as *mut _,
            std::mem::size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>() as u32,
            &mut ret,
            null_mut(),
        );
        CloseHandle(h);
        (ok != 0).then_some(out.IncursSeekPenalty == 0)
    }
}

pub struct State {
    pub estimate_secs: f64,
    pub samples: u32,
    pub profile: String,
    pub last_actual: Option<f64>,
}

impl State {
    fn path() -> std::path::PathBuf {
        data_dir().join("state.txt")
    }

    pub fn load() -> Option<State> {
        let text = std::fs::read_to_string(Self::path()).ok()?;
        let get = |k: &str| {
            text.lines()
                .find_map(|l| l.strip_prefix(k)?.strip_prefix('='))
                .map(str::trim)
        };
        Some(State {
            estimate_secs: get("estimate_secs")?.parse().ok()?,
            samples: get("samples").and_then(|v| v.parse().ok()).unwrap_or(0),
            profile: get("profile").unwrap_or("").to_string(),
            last_actual: get("last_actual_secs").and_then(|v| v.parse().ok()),
        })
    }

    /// Saved state, or a fresh heuristic estimate if none exists.
    pub fn load_or_profile() -> State {
        Self::load().unwrap_or_else(Self::from_profile)
    }

    pub fn from_profile() -> State {
        let p = Profile::detect();
        State {
            estimate_secs: p.heuristic_secs(),
            samples: 0,
            profile: p.summary(),
            last_actual: None,
        }
    }

    pub fn save(&self) {
        let mut s = format!(
            "estimate_secs={:.1}\nsamples={}\nprofile={}\n",
            self.estimate_secs, self.samples, self.profile
        );
        if let Some(a) = self.last_actual {
            s += &format!("last_actual_secs={a:.1}\n");
        }
        let _ = std::fs::write(Self::path(), s);
    }

    /// Fold a real logon measurement into the estimate.
    pub fn learn(&mut self, actual_secs: f64) {
        self.estimate_secs = if self.samples == 0 {
            actual_secs
        } else {
            (1.0 - LEARN_RATE) * self.estimate_secs + LEARN_RATE * actual_secs
        }
        .clamp(5.0, 600.0);
        self.samples += 1;
        self.last_actual = Some(actual_secs);
    }
}
