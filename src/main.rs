//! bootready — runs at logon, shows a small top-center progress overlay until
//! startup apps/services have settled and CPU/disk are quiet, then exits.
//!
//! Usage:
//!   bootready --install     profile system, set initial estimate, register logon task
//!   bootready --uninstall   remove logon task
//!   bootready --status      print estimate, profile and recent log lines
//!   bootready [--verbose]   run the check now (manual; does not update the estimate)
//!   bootready --logon       what the logon task runs (updates the learned estimate)

#![windows_subsystem = "windows"]

mod checker;
mod estimate;
mod install;
mod log;
mod metrics;
mod overlay;
mod services;
mod startup_apps;
mod util;


use windows_sys::Win32::Foundation::{CloseHandle, FILETIME};
use windows_sys::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
use windows_sys::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetProcessTimes, OpenProcess, SetPriorityClass,
    PROCESS_MODE_BACKGROUND_BEGIN, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};

/// Give up and dismiss the overlay after this long (seconds since process start).
const TIMEOUT_SECS: f64 = 300.0;

fn filetime_secs(f: &FILETIME) -> f64 {
    (((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64) as f64 / 1e7
}

/// Seconds since logon, approximated by the age of the oldest explorer.exe
/// in this session. Falls back to the task's configured start delay.
fn seconds_since_logon() -> f64 {
    let fallback = install::TASK_DELAY_SECS as f64;
    let now = unsafe {
        let mut f: FILETIME = std::mem::zeroed();
        GetSystemTimeAsFileTime(&mut f);
        filetime_secs(&f)
    };
    let mut oldest: Option<f64> = None;
    for pid in explorer_pids() {
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h.is_null() {
                continue;
            }
            let (mut c, mut e, mut k, mut u): (FILETIME, FILETIME, FILETIME, FILETIME) =
                std::mem::zeroed();
            if GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u) != 0 {
                let t = filetime_secs(&c);
                oldest = Some(oldest.map_or(t, |o: f64| o.min(t)));
            }
            CloseHandle(h);
        }
    }
    match oldest.map(|t| now - t) {
        // Only trust it if plausible (explorer may have been restarted).
        Some(age) if (0.0..=600.0).contains(&age) => age,
        _ => fallback,
    }
}

fn explorer_pids() -> Vec<u32> {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Diagnostics::ToolHelp::*;
    let mut pids = Vec::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return pids;
        }
        let mut pe: PROCESSENTRY32W = std::mem::zeroed();
        pe.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut ok = Process32FirstW(snap, &mut pe);
        while ok != 0 {
            if util::from_wide(&pe.szExeFile).eq_ignore_ascii_case("explorer.exe") {
                pids.push(pe.th32ProcessID);
            }
            ok = Process32NextW(snap, &mut pe);
        }
        CloseHandle(snap);
    }
    pids
}

fn print_status() -> String {
    let dir = util::data_dir();
    let mut s = match estimate::State::load() {
        Some(st) => format!(
            "Estimate: {:.0} s ({} learned logons{})\nProfile: {}\n",
            st.estimate_secs,
            st.samples,
            st.last_actual.map_or(String::new(), |a| format!(", last {a:.0} s")),
            st.profile
        ),
        None => "Not installed yet (no state file). Run --install.\n".into(),
    };
    s += &format!("Data dir: {}\n", dir.display());
    if let Ok(log) = std::fs::read_to_string(dir.join("log.txt")) {
        let lines: Vec<&str> = log.lines().collect();
        s += "Recent log:\n";
        for l in &lines[lines.len().saturating_sub(10)..] {
            s += &format!("  {l}\n");
        }
    }
    s
}

fn cli(result: Result<String, String>) -> i32 {
    // GUI-subsystem exe: borrow the parent console (if any) for output.
    unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    match result {
        Ok(msg) => {
            println!("{msg}");
            0
        }
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let has = |f: &str| args.iter().any(|a| a == f);

    if has("--install") {
        std::process::exit(cli(install::install()));
    }
    if has("--uninstall") {
        std::process::exit(cli(install::uninstall()));
    }
    if has("--status") {
        std::process::exit(cli(Ok(print_status())));
    }

    // Lowest CPU, I/O and memory priority: never compete with startup work.
    unsafe {
        SetPriorityClass(GetCurrentProcess(), PROCESS_MODE_BACKGROUND_BEGIN);
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let logon = has("--logon");
    let verbose = has("--verbose");
    let mut state = estimate::State::load_or_profile();
    let base_elapsed = if logon { seconds_since_logon() } else { 0.0 };

    let outcome = overlay::run(overlay::Config {
        estimate_secs: if logon { state.estimate_secs } else { state.estimate_secs.min(30.0) },
        base_elapsed,
        timeout_secs: TIMEOUT_SECS,
        verbose,
    });

    let Some(o) = outcome else {
        log::log("overlay failed to start");
        return;
    };
    let mode = if logon { "logon" } else { "manual" };
    if o.ready {
        if logon {
            state.learn(o.elapsed);
            state.save();
        }
        log::log(&format!(
            "{mode}: ready after {:.0} s (estimate now {:.0} s, {} samples)",
            o.elapsed, state.estimate_secs, state.samples
        ));
    } else {
        log::log(&format!(
            "{mode}: timeout after {:.0} s, pending: {}",
            o.elapsed,
            o.pending.join(", ")
        ));
    }
}
