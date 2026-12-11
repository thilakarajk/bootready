//! CPU busy % (GetSystemTimes deltas) and disk idle % (IOCTL_DISK_PERFORMANCE
//! on every physical disk; no PDH, so no extra DLLs or perf providers load).

use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::Win32::System::Ioctl::{DISK_PERFORMANCE, IOCTL_DISK_PERFORMANCE};
use windows_sys::Win32::System::Threading::GetSystemTimes;
use windows_sys::Win32::System::IO::DeviceIoControl;

use crate::util::wide;

fn ft(f: &FILETIME) -> u64 {
    ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64
}

fn system_times() -> (u64, u64) {
    unsafe {
        let mut idle: FILETIME = std::mem::zeroed();
        let mut kernel: FILETIME = std::mem::zeroed();
        let mut user: FILETIME = std::mem::zeroed();
        GetSystemTimes(&mut idle, &mut kernel, &mut user);
        // Kernel time already includes idle time.
        (ft(&idle), ft(&kernel) + ft(&user))
    }
}

pub struct Cpu {
    idle: u64,
    total: u64,
}

impl Cpu {
    pub fn new() -> Self {
        let (idle, total) = system_times();
        Cpu { idle, total }
    }

    /// Busy percentage since the previous call.
    pub fn busy_percent(&mut self) -> f64 {
        let (idle, total) = system_times();
        let di = idle.saturating_sub(self.idle);
        let dt = total.saturating_sub(self.total);
        self.idle = idle;
        self.total = total;
        if dt == 0 {
            return 0.0;
        }
        (100.0 * (1.0 - di as f64 / dt as f64)).clamp(0.0, 100.0)
    }
}

/// Highest `\\.\PhysicalDriveN` index probed. Numbers can have gaps
/// (removed disks), so every index is tried rather than stopping at the first miss.
const MAX_PHYSICAL_DRIVES: u32 = 32;

struct PhysicalDisk {
    handle: HANDLE,
    /// (IdleTime, QueryTime) from the previous read, both in 100 ns units.
    last: (i64, i64),
}

impl PhysicalDisk {
    fn open(index: u32) -> Option<PhysicalDisk> {
        let path = wide(&format!(r"\\.\PhysicalDrive{index}"));
        // Zero access rights: IOCTL_DISK_PERFORMANCE is FILE_ANY_ACCESS, so no admin needed.
        let handle = unsafe {
            CreateFileW(
                path.as_ptr(),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                null(),
                OPEN_EXISTING,
                0,
                null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut d = PhysicalDisk { handle, last: (0, 0) };
        match d.read() {
            Some(t) => {
                d.last = t;
                Some(d)
            }
            None => None, // counters unavailable (e.g. `diskperf -n`); Drop closes handle
        }
    }

    fn read(&self) -> Option<(i64, i64)> {
        let mut perf: DISK_PERFORMANCE = unsafe { std::mem::zeroed() };
        let mut ret = 0u32;
        let ok = unsafe {
            DeviceIoControl(
                self.handle,
                IOCTL_DISK_PERFORMANCE,
                null(),
                0,
                &mut perf as *mut _ as *mut _,
                std::mem::size_of::<DISK_PERFORMANCE>() as u32,
                &mut ret,
                null_mut(),
            )
        };
        (ok != 0).then_some((perf.IdleTime, perf.QueryTime))
    }

    /// Idle percentage since the previous call.
    fn idle_percent(&mut self) -> Option<f64> {
        let (idle, query) = self.read()?;
        let (di, dq) = (idle - self.last.0, query - self.last.1);
        self.last = (idle, query);
        if dq <= 0 {
            return None;
        }
        Some((100.0 * di as f64 / dq as f64).clamp(0.0, 100.0))
    }
}

impl Drop for PhysicalDisk {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.handle) };
    }
}

/// All physical disks, discovered once at start.
pub struct Disk {
    disks: Vec<PhysicalDisk>,
}

impl Disk {
    pub fn new() -> Option<Disk> {
        let disks: Vec<_> = (0..MAX_PHYSICAL_DRIVES).filter_map(PhysicalDisk::open).collect();
        (!disks.is_empty()).then_some(Disk { disks })
    }

    pub fn count(&self) -> usize {
        self.disks.len()
    }

    /// Idle % of the busiest disk since the previous call: any one disk
    /// thrashing (system drive, or a data drive being indexed) makes the
    /// PC feel laggy, so an average across disks would hide it.
    pub fn idle_percent(&mut self) -> Option<f64> {
        // A disk that stops answering (unplugged) is dropped from tracking.
        let mut min: Option<f64> = None;
        self.disks.retain_mut(|d| match d.idle_percent() {
            Some(v) => {
                min = Some(min.map_or(v, |m| m.min(v)));
                true
            }
            None => d.read().is_some(),
        });
        min
    }
}
