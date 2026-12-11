//! Startup applications: Run keys + Startup folders, minus entries disabled in
//! Task Manager (StartupApproved). Each check takes one process snapshot and
//! marks apps as seen once their exe is running.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Registry::{
    RegEnumValueW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, REG_EXPAND_SZ, REG_SZ,
};

use crate::util::{from_wide, reg_binary_first_byte, RegKey};

const RUN: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const RUN_WOW: &str = "Software\\WOW6432Node\\Microsoft\\Windows\\CurrentVersion\\Run";
const APPROVED: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved";

/// Which registry hive an entry (and its StartupApproved flag) lives in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hive {
    CurrentUser,
    LocalMachine,
}

impl Hive {
    pub fn hkey(self) -> HKEY {
        match self {
            Hive::CurrentUser => HKEY_CURRENT_USER,
            Hive::LocalMachine => HKEY_LOCAL_MACHINE,
        }
    }
    pub fn tag(self) -> &'static str {
        match self {
            Hive::CurrentUser => "HKCU",
            Hive::LocalMachine => "HKLM",
        }
    }
    pub fn from_tag(t: &str) -> Option<Hive> {
        match t {
            "HKCU" => Some(Hive::CurrentUser),
            "HKLM" => Some(Hive::LocalMachine),
            _ => None,
        }
    }
}

pub struct App {
    pub name: String,
    pub exe: String, // lowercase file name, e.g. "onedrive.exe"
    /// Full command line / target path as configured.
    pub command: String,
    pub hive: Hive,
    /// StartupApproved subkey: "Run", "Run32" or "StartupFolder".
    pub approved_sub: &'static str,
    /// Value name (Run keys) or file name (Startup folder) used in StartupApproved.
    pub value: String,
    pub seen: bool,
}

pub const APPROVED_KEY: &str = APPROVED;

pub struct StartupApps {
    pub apps: Vec<App>,
}

/// Disabled in Task Manager → Startup apps (odd first byte in StartupApproved).
fn disabled(approved_sub: &str, value: &str) -> bool {
    let key = format!("{APPROVED}\\{approved_sub}");
    [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE]
        .iter()
        .any(|&root| reg_binary_first_byte(root, &key, value).is_some_and(|b| b & 1 == 1))
}

/// Extract the lowercase exe file name from a Run-key command line.
pub fn exe_from_cmd(cmd: &str) -> Option<String> {
    let cmd = cmd.trim();
    let path = if let Some(rest) = cmd.strip_prefix('"') {
        rest.split('"').next().unwrap_or(rest).to_string()
    } else {
        let lower = cmd.to_lowercase();
        match lower.find(".exe") {
            Some(i) => cmd[..i + 4].to_string(),
            None => cmd.split_whitespace().next().unwrap_or("").to_string(),
        }
    };
    let file = path.rsplit(['\\', '/']).next()?.trim().to_lowercase();
    if file.is_empty() {
        return None;
    }
    if file.ends_with(".exe") {
        Some(file)
    } else if !file.contains('.') {
        Some(format!("{file}.exe"))
    } else {
        None // .bat/.cmd/.vbs etc. run under a host process; can't track
    }
}

fn read_run_key(hive: Hive, path: &str, approved_sub: &'static str, out: &mut Vec<App>) {
    let Some(key) = RegKey::open(hive.hkey(), path) else { return };
    let mut i = 0u32;
    loop {
        let mut name = vec![0u16; 1024];
        let mut name_len = name.len() as u32;
        let mut data = vec![0u8; 8192];
        let mut data_len = data.len() as u32;
        let mut ty = 0u32;
        let rc = unsafe {
            RegEnumValueW(
                key.0,
                i,
                name.as_mut_ptr(),
                &mut name_len,
                null_mut(),
                &mut ty,
                data.as_mut_ptr(),
                &mut data_len,
            )
        };
        if rc != 0 {
            break;
        }
        i += 1;
        if ty != REG_SZ && ty != REG_EXPAND_SZ {
            continue;
        }
        let name = from_wide(&name[..name_len as usize]);
        if disabled(approved_sub, &name) {
            continue;
        }
        let words: Vec<u16> = data[..data_len as usize]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let command = from_wide(&words);
        if let Some(exe) = exe_from_cmd(&command) {
            out.push(App { value: name.clone(), name, exe, command, hive, approved_sub, seen: false });
        }
    }
}

fn rd_u16(d: &[u8], o: usize) -> Option<usize> {
    Some(u16::from_le_bytes(d.get(o..o + 2)?.try_into().ok()?) as usize)
}
fn rd_u32(d: &[u8], o: usize) -> Option<usize> {
    Some(u32::from_le_bytes(d.get(o..o + 4)?.try_into().ok()?) as usize)
}

/// Minimal .lnk parser (MS-SHLLINK): returns LinkInfo LocalBasePath. No COM.
fn lnk_target(path: &Path) -> Option<String> {
    let d = std::fs::read(path).ok()?;
    if rd_u32(&d, 0)? != 0x4C {
        return None;
    }
    let flags = rd_u32(&d, 0x14)?;
    let mut off = 0x4C;
    if flags & 0x1 != 0 {
        off += 2 + rd_u16(&d, off)?; // LinkTargetIDList
    }
    if flags & 0x2 == 0 {
        return None; // no LinkInfo
    }
    let li = off;
    let header = rd_u32(&d, li + 4)?;
    let li_flags = rd_u32(&d, li + 8)?;
    if li_flags & 0x1 == 0 {
        return None; // no VolumeIDAndLocalBasePath
    }
    if header >= 0x24 {
        let uo = li + rd_u32(&d, li + 0x1C)?;
        let words: Vec<u16> = d
            .get(uo..)?
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .take_while(|&c| c != 0)
            .collect();
        return Some(String::from_utf16_lossy(&words));
    }
    let ao = li + rd_u32(&d, li + 0x10)?;
    let bytes: Vec<u8> = d.get(ao..)?.iter().copied().take_while(|&b| b != 0).collect();
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn read_startup_folder(dir: &Path, hive: Hive, out: &mut Vec<App>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let path = e.path();
        let file = e.file_name().to_string_lossy().into_owned();
        if disabled("StartupFolder", &file) {
            continue;
        }
        let ext = path
            .extension()
            .map(|x| x.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        let target = match ext.as_str() {
            "lnk" => lnk_target(&path),
            "exe" => Some(path.to_string_lossy().into_owned()),
            _ => None,
        };
        if let Some(exe) = target.as_deref().and_then(exe_from_cmd) {
            let name = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or(file.clone());
            out.push(App {
                name,
                exe,
                command: target.unwrap_or_default(),
                hive,
                approved_sub: "StartupFolder",
                value: file,
                seen: false,
            });
        }
    }
}

fn startup_dirs() -> Vec<(PathBuf, Hive)> {
    let tail = "Microsoft\\Windows\\Start Menu\\Programs\\Startup";
    [("APPDATA", Hive::CurrentUser), ("ProgramData", Hive::LocalMachine)]
        .iter()
        .filter_map(|(v, h)| std::env::var_os(v).map(|b| (PathBuf::from(b).join(tail), *h)))
        .collect()
}

/// Lowercase exe names of all running processes.
pub fn running_processes() -> HashSet<String> {
    process_list().into_iter().map(|(exe, _)| exe).collect()
}

/// (lowercase exe name, pid) for every running process.
pub fn process_list() -> Vec<(String, u32)> {
    let mut set = Vec::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return set;
        }
        let mut pe: PROCESSENTRY32W = std::mem::zeroed();
        pe.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut ok = Process32FirstW(snap, &mut pe);
        while ok != 0 {
            set.push((from_wide(&pe.szExeFile).to_lowercase(), pe.th32ProcessID));
            ok = Process32NextW(snap, &mut pe);
        }
        CloseHandle(snap);
    }
    set
}

impl StartupApps {
    pub fn new() -> Self {
        let mut apps = Vec::new();
        read_run_key(Hive::CurrentUser, RUN, "Run", &mut apps);
        read_run_key(Hive::LocalMachine, RUN, "Run", &mut apps);
        read_run_key(Hive::LocalMachine, RUN_WOW, "Run32", &mut apps);
        for (dir, hive) in startup_dirs() {
            read_startup_folder(&dir, hive, &mut apps);
        }
        let mut seen = HashSet::new();
        apps.retain(|a| seen.insert(a.exe.clone()));
        StartupApps { apps }
    }

    pub fn count(&self) -> usize {
        self.apps.len()
    }

    pub fn list(&self) -> &[App] {
        &self.apps
    }

    /// Names of startup apps whose process has not been seen yet.
    pub fn pending(&mut self) -> Vec<String> {
        if self.apps.iter().all(|a| a.seen) {
            return Vec::new();
        }
        let running = running_processes();
        for a in self.apps.iter_mut().filter(|a| !a.seen) {
            a.seen = running.contains(&a.exe);
        }
        self.apps.iter().filter(|a| !a.seen).map(|a| a.name.clone()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::exe_from_cmd;

    #[test]
    fn parses_command_lines() {
        assert_eq!(
            exe_from_cmd(r#""C:\Program Files\App\app.exe" --min"#).as_deref(),
            Some("app.exe")
        );
        assert_eq!(
            exe_from_cmd(r"C:\Program Files\Foo Bar\Foo.EXE /background").as_deref(),
            Some("foo.exe")
        );
        assert_eq!(exe_from_cmd("rundll32 shell32.dll,Foo").as_deref(), Some("rundll32.exe"));
        assert_eq!(exe_from_cmd(r"C:\x\run.bat"), None);
    }
}
