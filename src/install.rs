//! Register / unregister the logon task (Task Scheduler via schtasks.exe).

use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;

use crate::estimate::{Profile, State};
use crate::util::data_dir;

pub const TASK_NAME: &str = "bootready";
/// Delay after logon before the task starts (lets the shell come up first).
pub const TASK_DELAY_SECS: u32 = 10;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn schtasks(args: &[&str]) -> Result<String, String> {
    let out = Command::new("schtasks.exe")
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned()
        + &String::from_utf8_lossy(&out.stderr);
    if out.status.success() {
        Ok(text.trim().to_string())
    } else {
        Err(text.trim().to_string())
    }
}

fn task_xml(exe: &str, user: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>bootready: shows a progress overlay until startup apps and services have settled after logon, then exits.</Description>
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
      <Arguments>--logon</Arguments>
    </Exec>
  </Actions>
</Task>
"#,
        user = xml_escape(user),
        exe = xml_escape(exe),
        delay = TASK_DELAY_SECS,
    )
}

/// Copy the exe to %LOCALAPPDATA%\bootready (so rebuilds don't lock it),
/// profile the machine, write the initial estimate and register the task.
pub fn install() -> Result<String, String> {
    let current = std::env::current_exe().map_err(|e| e.to_string())?;
    let target: PathBuf = data_dir().join("bootready.exe");
    if current != target {
        std::fs::copy(&current, &target).map_err(|e| format!("copy exe: {e}"))?;
    }

    let profile = Profile::detect();
    let heuristic = profile.heuristic_secs();
    // Keep learned history if present; otherwise start from the heuristic.
    let state = match State::load() {
        Some(mut s) if s.samples > 0 => {
            s.profile = profile.summary();
            s
        }
        _ => State {
            estimate_secs: heuristic,
            samples: 0,
            profile: profile.summary(),
            last_actual: None,
        },
    };
    state.save();

    let user = match (std::env::var("USERDOMAIN"), std::env::var("USERNAME")) {
        (Ok(d), Ok(u)) => format!("{d}\\{u}"),
        (_, Ok(u)) => u,
        _ => return Err("cannot determine current user".into()),
    };
    // schtasks wants UTF-16 LE with BOM for an encoding="UTF-16" document.
    let xml = task_xml(&target.to_string_lossy(), &user);
    let mut bytes = vec![0xFF, 0xFE];
    for u in xml.encode_utf16() {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    let xml_path = std::env::temp_dir().join("bootready-task.xml");
    std::fs::write(&xml_path, bytes).map_err(|e| e.to_string())?;
    let res = schtasks(&["/Create", "/TN", TASK_NAME, "/XML", &xml_path.to_string_lossy(), "/F"]);
    let _ = std::fs::remove_file(&xml_path);
    res?;

    crate::log::log(&format!(
        "installed: {} → estimate {:.0} s ({} learned samples)",
        state.profile, state.estimate_secs, state.samples
    ));
    Ok(format!(
        "Installed scheduled task '{TASK_NAME}' (runs at logon, +{TASK_DELAY_SECS}s, low priority).\n\
         Executable: {}\n\
         System profile: {}\n\
         Heuristic estimate: {heuristic:.0} s\n\
         Current estimate: {:.0} s ({} learned logons)",
        target.display(),
        state.profile,
        state.estimate_secs,
        state.samples
    ))
}

pub fn uninstall() -> Result<String, String> {
    schtasks(&["/Delete", "/TN", TASK_NAME, "/F"])?;
    crate::log::log("uninstalled");
    Ok(format!(
        "Removed scheduled task '{TASK_NAME}'. State and log kept in {}",
        data_dir().display()
    ))
}
