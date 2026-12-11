//! Apply recommendations and undo them.
//!
//! Every change first appends the original state to `changes.txt` (the undo
//! journal). Changes needing admin rights (HKLM startup entries, services) are
//! written to `pending.txt` and carried out by `bootready.exe --apply-pending`
//! launched elevated, so only the small exe ever runs as admin.

use std::path::{Path, PathBuf};
use std::ptr::null;

use windows_sys::Win32::Foundation::{CloseHandle, FILETIME};
use windows_sys::Win32::System::Services::{
    ChangeServiceConfig2W, CloseServiceHandle, OpenSCManagerW, OpenServiceW, QueryServiceConfig2W,
    SC_MANAGER_CONNECT, SERVICE_CHANGE_CONFIG, SERVICE_CONFIG_DELAYED_AUTO_START_INFO,
    SERVICE_DELAYED_AUTO_START_INFO, SERVICE_QUERY_CONFIG,
};
use windows_sys::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
use windows_sys::Win32::System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject};
use windows_sys::Win32::UI::Shell::{IsUserAnAdmin, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};

use crate::recommend::Target;
use crate::startup_apps::APPROVED_KEY;
use crate::util::{data_dir, from_hex, reg_binary, reg_delete_value, reg_set_binary, to_hex, wide};

fn journal_path() -> PathBuf {
    data_dir().join("changes.txt")
}
fn pending_path() -> PathBuf {
    data_dir().join("pending.txt")
}
fn result_path() -> PathBuf {
    data_dir().join("pending-result.txt")
}

pub fn is_elevated() -> bool {
    unsafe { IsUserAnAdmin() != 0 }
}

/// Journal entry: `<target id>\t<original state>`.
struct Entry {
    target: Target,
    original: String,
}

fn read_journal() -> Vec<Entry> {
    std::fs::read_to_string(journal_path())
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let (id, orig) = l.split_once('\t')?;
            Some(Entry { target: Target::parse(id)?, original: orig.to_string() })
        })
        .collect()
}

fn write_journal(entries: &[Entry]) {
    let text: String = entries.iter().map(|e| format!("{}\t{}\n", e.target.id(), e.original)).collect();
    let _ = std::fs::write(journal_path(), text);
}

fn append_journal(target: &Target, original: &str) {
    let mut entries = read_journal();
    // Keep only the first (true original) state per target.
    if !entries.iter().any(|e| &e.target == target) {
        entries.push(Entry { target: target.clone(), original: original.to_string() });
        write_journal(&entries);
    }
}

pub fn journal_count() -> usize {
    read_journal().len()
}

fn approved_subkey(sub: &str) -> String {
    format!("{APPROVED_KEY}\\{sub}")
}

/// Task Manager's "disabled" record: 0x03 + 7 zero bytes + FILETIME of the change.
pub fn disabled_record() -> [u8; 12] {
    let mut ft: FILETIME = unsafe { std::mem::zeroed() };
    unsafe { GetSystemTimeAsFileTime(&mut ft) };
    let mut b = [0u8; 12];
    b[0] = 0x03;
    b[4..8].copy_from_slice(&ft.dwLowDateTime.to_le_bytes());
    b[8..12].copy_from_slice(&ft.dwHighDateTime.to_le_bytes());
    b
}

struct Svc {
    scm: *mut core::ffi::c_void,
    svc: *mut core::ffi::c_void,
}

impl Svc {
    fn open(name: &str) -> Result<Svc, String> {
        unsafe {
            let scm = OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT);
            if scm.is_null() {
                return Err("cannot open service manager".into());
            }
            let n = wide(name);
            let svc = OpenServiceW(scm, n.as_ptr(), SERVICE_CHANGE_CONFIG | SERVICE_QUERY_CONFIG);
            if svc.is_null() {
                CloseServiceHandle(scm);
                return Err(format!("cannot open service {name} (admin rights needed)"));
            }
            Ok(Svc { scm, svc })
        }
    }

    fn delayed(&self) -> Option<bool> {
        let mut info: SERVICE_DELAYED_AUTO_START_INFO = unsafe { std::mem::zeroed() };
        let mut needed = 0u32;
        let ok = unsafe {
            QueryServiceConfig2W(
                self.svc,
                SERVICE_CONFIG_DELAYED_AUTO_START_INFO,
                &mut info as *mut _ as *mut u8,
                std::mem::size_of::<SERVICE_DELAYED_AUTO_START_INFO>() as u32,
                &mut needed,
            )
        };
        (ok != 0).then_some(info.fDelayedAutostart != 0)
    }

    fn set_delayed(&self, on: bool) -> Result<(), String> {
        let info = SERVICE_DELAYED_AUTO_START_INFO { fDelayedAutostart: on as i32 };
        let ok = unsafe {
            ChangeServiceConfig2W(self.svc, SERVICE_CONFIG_DELAYED_AUTO_START_INFO, &info as *const _ as *const _)
        };
        if ok != 0 { Ok(()) } else { Err("changing service start type failed".into()) }
    }
}

impl Drop for Svc {
    fn drop(&mut self) {
        unsafe {
            CloseServiceHandle(self.svc);
            CloseServiceHandle(self.scm);
        }
    }
}

/// Apply one change in this process (caller must have the needed rights).
pub fn apply_one(target: &Target) -> Result<(), String> {
    match target {
        Target::App { hive, approved_sub, value } => {
            let key = approved_subkey(approved_sub);
            let old = reg_binary(hive.hkey(), &key, value).map_or("-".to_string(), |b| to_hex(&b));
            append_journal(target, &old);
            reg_set_binary(hive.hkey(), &key, value, &disabled_record())
        }
        Target::Service { name } => {
            let svc = Svc::open(name)?;
            let old = svc.delayed().unwrap_or(false);
            append_journal(target, if old { "1" } else { "0" });
            svc.set_delayed(true)
        }
    }
}

fn restore_one(e: &Entry) -> Result<(), String> {
    match &e.target {
        Target::App { hive, approved_sub, value } => {
            let key = approved_subkey(approved_sub);
            match from_hex(&e.original) {
                Some(bytes) if e.original != "-" => reg_set_binary(hive.hkey(), &key, value, &bytes),
                _ => reg_delete_value(hive.hkey(), &key, value),
            }
        }
        Target::Service { name } => Svc::open(name)?.set_delayed(e.original == "1"),
    }
}

/// Result of an apply/restore batch.
#[derive(Default, Debug)]
pub struct Report {
    pub done: Vec<String>,
    pub failed: Vec<(String, String)>,
    /// Admin items skipped because the UAC prompt was declined.
    pub skipped: Vec<String>,
}

/// Launch `exe args` elevated and wait. Err if the UAC prompt was declined.
pub fn run_elevated(exe: &Path, args: &str) -> Result<u32, String> {
    let verb = wide("runas");
    let file = wide(&exe.to_string_lossy());
    let params = wide(args);
    let mut sei: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    sei.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    sei.fMask = SEE_MASK_NOCLOSEPROCESS;
    sei.lpVerb = verb.as_ptr();
    sei.lpFile = file.as_ptr();
    sei.lpParameters = params.as_ptr();
    sei.nShow = 0; // SW_HIDE
    unsafe {
        if ShellExecuteExW(&mut sei) == 0 || sei.hProcess.is_null() {
            return Err("administrator permission was not granted".into());
        }
        WaitForSingleObject(sei.hProcess, INFINITE);
        let mut code = 1u32;
        GetExitCodeProcess(sei.hProcess, &mut code);
        CloseHandle(sei.hProcess);
        Ok(code)
    }
}

/// Apply a batch. Non-admin items run here; admin items go through one
/// elevated `bootready.exe --apply-pending` (`helper_exe`).
pub fn apply(targets: &[Target], helper_exe: &Path) -> Report {
    let mut rep = Report::default();
    let elevated = is_elevated();
    let (admin, local): (Vec<&Target>, Vec<&Target>) = targets.iter().partition(|t| t.needs_admin() && !elevated);
    for t in local {
        match apply_one(t) {
            Ok(()) => rep.done.push(t.id()),
            Err(e) => rep.failed.push((t.id(), e)),
        }
    }
    if !admin.is_empty() {
        let ids: String = admin.iter().map(|t| t.id() + "\n").collect();
        let _ = std::fs::write(pending_path(), ids);
        let _ = std::fs::remove_file(result_path());
        match run_elevated(helper_exe, "--apply-pending") {
            Ok(_) => merge_results(&mut rep),
            Err(_) => rep.skipped.extend(admin.iter().map(|t| t.id())),
        }
        let _ = std::fs::remove_file(pending_path());
    }
    let summary = format!(
        "apply: {} done, {} failed, {} skipped",
        rep.done.len(),
        rep.failed.len(),
        rep.skipped.len()
    );
    crate::log::log(&summary);
    rep
}

fn merge_results(rep: &mut Report) {
    let text = std::fs::read_to_string(result_path()).unwrap_or_default();
    let _ = std::fs::remove_file(result_path());
    for line in text.lines() {
        match line.split_once('\t') {
            Some(("ok", id)) => rep.done.push(id.to_string()),
            Some(("err", rest)) => {
                let (id, msg) = rest.split_once('\t').unwrap_or((rest, "failed"));
                rep.failed.push((id.to_string(), msg.to_string()));
            }
            _ => {}
        }
    }
}

/// `--apply-pending` (elevated): apply everything in pending.txt, write results.
pub fn apply_pending() -> i32 {
    let ids = std::fs::read_to_string(pending_path()).unwrap_or_default();
    let mut out = String::new();
    for id in ids.lines() {
        let Some(t) = Target::parse(id) else { continue };
        match apply_one(&t) {
            Ok(()) => out += &format!("ok\t{id}\n"),
            Err(e) => out += &format!("err\t{id}\t{e}\n"),
        }
    }
    let _ = std::fs::write(result_path(), out);
    0
}

/// Undo everything in the journal (newest first). Non-admin entries are
/// restored here; admin entries via one elevated `--restore-admin`.
pub fn restore(helper_exe: &Path) -> Report {
    let mut rep = Report::default();
    let elevated = is_elevated();
    let mut remaining = Vec::new();
    for e in read_journal().into_iter().rev() {
        if e.target.needs_admin() && !elevated {
            remaining.push(e);
            continue;
        }
        match restore_one(&e) {
            Ok(()) => rep.done.push(e.target.id()),
            Err(msg) => {
                rep.failed.push((e.target.id(), msg));
                remaining.push(e);
            }
        }
    }
    remaining.reverse();
    write_journal(&remaining);
    if remaining.iter().any(|e| e.target.needs_admin()) && !elevated {
        let before = remaining.len();
        match run_elevated(helper_exe, "--restore") {
            Ok(_) => {
                let left = journal_count();
                rep.done.push(format!("{} admin item(s)", before.saturating_sub(left)));
            }
            Err(_) => rep.skipped.extend(remaining.iter().map(|e| e.target.id())),
        }
    }
    if journal_count() == 0 {
        let _ = std::fs::remove_file(journal_path());
    }
    crate::log::log(&format!("restore: {} done, {} failed, {} skipped", rep.done.len(), rep.failed.len(), rep.skipped.len()));
    rep
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_record_format() {
        let r = disabled_record();
        assert_eq!(r[0], 0x03);
        assert_eq!(&r[1..4], &[0, 0, 0]);
        assert_ne!(&r[4..12], &[0u8; 8]); // timestamp present
    }

    #[test]
    fn hex_roundtrip() {
        let b = vec![0x02, 0, 0xff, 0x10];
        assert_eq!(from_hex(&to_hex(&b)), Some(b));
    }
}
