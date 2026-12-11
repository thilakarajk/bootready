//! Per-process cost: CPU time, disk I/O, memory, age.

use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows_sys::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetProcessIoCounters, GetProcessTimes, OpenProcess, IO_COUNTERS,
    PROCESS_QUERY_LIMITED_INFORMATION,
};

#[derive(Clone, Copy, Debug, Default)]
pub struct ProcCost {
    pub cpu_secs: f64,
    pub read_bytes: u64,
    pub write_bytes: u64,
    pub peak_ws_bytes: u64,
    /// Seconds since the process was created.
    pub age_secs: f64,
}

fn ft(f: &FILETIME) -> u64 {
    ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64
}

pub fn now_filetime_secs() -> f64 {
    unsafe {
        let mut f: FILETIME = std::mem::zeroed();
        GetSystemTimeAsFileTime(&mut f);
        ft(&f) as f64 / 1e7
    }
}

/// # Safety
/// `h` must be a valid process handle with query-limited access.
unsafe fn cost_of(h: HANDLE) -> Option<ProcCost> {
    unsafe {
        let (mut c, mut e, mut k, mut u): (FILETIME, FILETIME, FILETIME, FILETIME) = std::mem::zeroed();
        if GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u) == 0 {
            return None;
        }
        let mut io: IO_COUNTERS = std::mem::zeroed();
        GetProcessIoCounters(h, &mut io);
        let mut mem: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
        mem.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        GetProcessMemoryInfo(h, &mut mem, mem.cb);
        Some(ProcCost {
            cpu_secs: (ft(&k) + ft(&u)) as f64 / 1e7,
            read_bytes: io.ReadTransferCount,
            write_bytes: io.WriteTransferCount,
            peak_ws_bytes: mem.PeakWorkingSetSize as u64,
            age_secs: (now_filetime_secs() - ft(&c) as f64 / 1e7).max(0.0),
        })
    }
}

pub fn process_cost(pid: u32) -> Option<ProcCost> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        let r = cost_of(h);
        CloseHandle(h);
        r
    }
}

pub fn self_cost() -> ProcCost {
    unsafe { cost_of(GetCurrentProcess()).unwrap_or_default() }
}
