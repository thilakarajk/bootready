//! Install / uninstall: copy exes, profile + benchmark, register the logon task.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use bootready_core::estimate::{Profile, State};
use bootready_core::session::{self, TASK_DELAY_SECS};
use bootready_core::toast::{self, ToastKind};
use bootready_core::util::data_dir;

pub const TASK_NAME: &str = "bootready";
pub const LITE_EXE: &str = "bootready.exe";
pub const UI_EXE: &str = "bootready-ui.exe";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const DETACHED_PROCESS: u32 = 0x0000_0008;

/// Start a GUI process that must not keep our console/pipe open: callers
/// such as `bootready --install | Out-String` wait until every holder of
/// the output pipe exits. Std handles are made non-inheritable first,
/// because Windows passes every inheritable handle to the child.
pub fn spawn_detached(exe: &Path, args: &[&str]) -> std::io::Result<()> {
    use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};
    use windows_sys::Win32::System::Console::{
        GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    };
    unsafe {
        for id in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            let h = GetStdHandle(id);
            if !h.is_null() {
                SetHandleInformation(h, HANDLE_FLAG_INHERIT, 0);
            }
        }
    }
    Command::new(exe)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(DETACHED_PROCESS)
        .spawn()
        .map(|_| ())
}
/// Benchmark runs per toast (median is kept).
const BENCH_RUNS: usize = 3;

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn schtasks(args: &[&str]) -> Result<String, String> {
    let out = Command::new("schtasks.exe")
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    if out.status.success() { Ok(text.trim().to_string()) } else { Err(text.trim().to_string()) }
}

fn task_xml(exe: &str, args: &str, user: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>bootready: shows a progress toast until startup apps and services have settled after logon, then exits.</Description>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
      <UserId>{user}</UserId>
      <Delay>PT{delay}S</Delay>
    </LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{user}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>LeastPrivilege</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>false</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <IdleSettings>
      <StopOnIdleEnd>false</StopOnIdleEnd>
      <RestartOnIdle>false</RestartOnIdle>
    </IdleSettings>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <WakeToRun>false</WakeToRun>
    <ExecutionTimeLimit>PT10M</ExecutionTimeLimit>
    <Priority>7</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{exe}</Command>
      <Arguments>{args}</Arguments>
    </Exec>
  </Actions>
</Task>
"#,
        user = xml_escape(user),
        exe = xml_escape(exe),
        args = xml_escape(args),
        delay = TASK_DELAY_SECS,
    )
}

/// Installed copies live in %LOCALAPPDATA%\\bootready.
pub fn installed_exe(name: &str) -> PathBuf {
    data_dir().join(name)
}

/// The GPUI exe next to `dir`'s bootready.exe, if it was built/installed.
fn ui_available() -> bool {
    installed_exe(UI_EXE).exists()
}

fn current_user() -> Result<String, String> {
    match (std::env::var("USERDOMAIN"), std::env::var("USERNAME")) {
        (Ok(d), Ok(u)) => Ok(format!("{d}\\{u}")),
        (_, Ok(u)) => Ok(u),
        _ => Err("cannot determine current user".into()),
    }
}

/// (Re)register the logon task to start the chosen toast.
pub fn register_task(kind: ToastKind) -> Result<(), String> {
    let (exe, args) = match kind {
        ToastKind::Lite => (installed_exe(LITE_EXE), "--logon"),
        ToastKind::Gpui => (installed_exe(UI_EXE), "--toast --logon"),
    };
    let xml = task_xml(&exe.to_string_lossy(), args, &current_user()?);
    // schtasks wants UTF-16 LE with BOM for an encoding="UTF-16" document.
    let mut bytes = vec![0xFF, 0xFE];
    for u in xml.encode_utf16() {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    let xml_path = std::env::temp_dir().join("bootready-task.xml");
    std::fs::write(&xml_path, bytes).map_err(|e| e.to_string())?;
    let res = schtasks(&["/Create", "/TN", TASK_NAME, "/XML", &xml_path.to_string_lossy(), "/F"]);
    let _ = std::fs::remove_file(&xml_path);
    res.map(|_| ())
}

/// Copy `name` from next to the running exe into the install dir (if present).
fn copy_exe(name: &str) -> Result<bool, String> {
    let src_dir = std::env::current_exe().map_err(|e| e.to_string())?;
    let src = src_dir.parent().map(|d| d.join(name)).ok_or("no exe dir")?;
    let dst = installed_exe(name);
    if !src.exists() {
        return Ok(dst.exists());
    }
    if src != dst {
        std::fs::copy(&src, &dst).map_err(|e| format!("copy {name}: {e}"))?;
    }
    Ok(true)
}

/// Run `exe --bench` a few times; store the median cost.
fn bench(state: &mut State, kind: ToastKind, exe: &Path) {
    let _ = session::take_bench(kind); // clear stale runs
    for _ in 0..BENCH_RUNS {
        let _ = Command::new(exe).arg("--bench").status();
    }
    if let Some(c) = session::take_bench(kind) {
        toast::set_bench(state, kind, c);
    }
}

/// Benchmark both toasts and print the comparison table.
pub fn benchmark(state: &mut State) -> String {
    bench(state, ToastKind::Lite, &installed_exe(LITE_EXE));
    if ui_available() {
        bench(state, ToastKind::Gpui, &installed_exe(UI_EXE));
    }
    toast::compare(state).table(state.estimate_secs)
}

pub fn install(toast_choice: Option<ToastKind>) -> Result<String, String> {
    copy_exe(LITE_EXE)?;
    let has_ui = copy_exe(UI_EXE)?;

    let profile = Profile::detect();
    let heuristic = profile.heuristic_secs();
    // Keep learned history if present; otherwise start from the heuristic.
    let mut state = match State::load() {
        Some(mut s) if s.samples > 0 => {
            s.profile = profile.summary();
            s
        }
        Some(mut s) => {
            s.estimate_secs = heuristic;
            s.profile = profile.summary();
            s
        }
        None => State::from_profile(),
    };
    let table = benchmark(&mut state);

    let mut kind = toast_choice.unwrap_or_else(|| ToastKind::current(&state));
    if kind == ToastKind::Gpui && !has_ui {
        kind = ToastKind::Lite;
    }
    state.set("toast", kind.key());
    state.save();
    register_task(kind)?;

    bootready_core::log::log(&format!(
        "installed: {} → estimate {:.0} s ({} learned samples), toast {}",
        state.profile, state.estimate_secs, state.samples, kind.key()
    ));

    if has_ui {
        // Recommendations window; doesn't block the console.
        let _ = spawn_detached(&installed_exe(UI_EXE), &["--recommend"]);
    }

    Ok(format!(
        "Installed scheduled task '{TASK_NAME}' (runs at logon, +{TASK_DELAY_SECS}s, low priority).\n\
         Install dir: {}\n\
         System profile: {}\n\
         Heuristic estimate: {heuristic:.0} s · current estimate: {:.0} s ({} learned logons)\n\n\
         {table}\n\
         Logon toast: {}{}\n\
         Change it any time: bootready --toast lite|gpui",
        data_dir().display(),
        state.profile,
        state.estimate_secs,
        state.samples,
        kind.label(),
        if has_ui { "  (recommendations window opened)" } else { "  (bootready-ui.exe not found: rich toast and recommendations unavailable)" },
    ))
}

/// `--toast lite|gpui`: show the cost comparison, then switch.
pub fn set_toast(kind: ToastKind) -> Result<String, String> {
    if kind == ToastKind::Gpui && !ui_available() {
        return Err("bootready-ui.exe is not installed; run --install from a build that includes it".into());
    }
    let mut state = State::load_or_profile();
    let table = toast::compare(&state).table(state.estimate_secs);
    state.set("toast", kind.key());
    state.save();
    register_task(kind)?;
    Ok(format!("{table}\nLogon toast is now: {}", kind.label()))
}

pub fn uninstall() -> Result<String, String> {
    schtasks(&["/Delete", "/TN", TASK_NAME, "/F"])?;
    bootready_core::log::log("uninstalled");
    Ok(format!("Removed scheduled task '{TASK_NAME}'. State, log and undo journal kept in {}", data_dir().display()))
}
