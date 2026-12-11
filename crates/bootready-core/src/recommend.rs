//! What slows startup down, and what can safely be changed.
//!
//! Startup apps: may be disabled (Task Manager's StartupApproved flag).
//! Services: may only be moved to Automatic (Delayed Start) — they still run.

use std::collections::HashMap;

use crate::procinfo;
use crate::services::{auto_start_services, is_windows_binary, service_info};
use crate::startup_apps::{exe_from_cmd, process_list, Hive, StartupApps};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Impact {
    High,
    Medium,
    Low,
    Unknown,
}

impl Impact {
    pub fn label(self) -> &'static str {
        match self {
            Impact::High => "High",
            Impact::Medium => "Medium",
            Impact::Low => "Low",
            Impact::Unknown => "Not measured",
        }
    }

    /// Task Manager-like thresholds on CPU seconds and disk bytes.
    pub fn classify(cpu_secs: f64, io_bytes: u64) -> Impact {
        if cpu_secs > 1.0 || io_bytes > 3 * 1024 * 1024 {
            Impact::High
        } else if cpu_secs > 0.3 || io_bytes > 300 * 1024 {
            Impact::Medium
        } else {
            Impact::Low
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    App { hive: Hive, approved_sub: String, value: String },
    Service { name: String },
}

impl Target {
    /// Stable id; also the journal / pending-file key.
    pub fn id(&self) -> String {
        match self {
            Target::App { hive, approved_sub, value } => format!("app|{}|{approved_sub}|{value}", hive.tag()),
            Target::Service { name } => format!("svc|{name}"),
        }
    }

    pub fn parse(id: &str) -> Option<Target> {
        let mut it = id.splitn(4, '|');
        match it.next()? {
            "app" => Some(Target::App {
                hive: Hive::from_tag(it.next()?)?,
                approved_sub: it.next()?.to_string(),
                value: it.next()?.to_string(),
            }),
            "svc" => Some(Target::Service { name: it.next()?.to_string() }),
            _ => None,
        }
    }

    pub fn needs_admin(&self) -> bool {
        match self {
            Target::App { hive, .. } => *hive == Hive::LocalMachine,
            Target::Service { .. } => true,
        }
    }

    pub fn is_service(&self) -> bool {
        matches!(self, Target::Service { .. })
    }

    /// What will be done, for display.
    pub fn change_label(&self) -> &'static str {
        if self.is_service() { "Delay start" } else { "Disable" }
    }
}

#[derive(Clone, Debug)]
pub struct Rec {
    pub target: Target,
    pub name: String,
    pub detail: String,
    pub impact: Impact,
    pub reason: String,
    pub preselected: bool,
}

/// Apps that must keep starting with Windows.
const PROTECTED_EXES: [&str; 3] = ["securityhealthsystray.exe", "ctfmon.exe", "explorer.exe"];

/// Clearly an updater: listed and pre-selected.
const UPDATER_WORDS: [&str; 2] = ["update", "updater"];
/// Probably a helper: listed, but left for the user to decide.
const HELPER_WORDS: [&str; 4] = ["launcher", "helper", "assistant", "download"];

/// Security and core services: never offered, wherever their binary lives.
const PROTECTED_SERVICES: [&str; 10] = [
    "windefend", "mdcoresvc", "sense", "wdnissvc", "wdfilter", "securityhealthservice",
    "wscsvc", "mpssvc", "bfe", "sgrmbroker",
];
/// Binary paths that mark a service as part of Windows security.
const PROTECTED_PATH_PARTS: [&str; 2] = ["windows defender", "microsoft\\windows defender advanced threat protection"];

/// Live process numbers only count as "startup impact" when the process
/// started this recently; older ones have been doing normal work since.
const LIVE_IMPACT_MAX_AGE_SECS: f64 = 600.0;

/// Windows services that are safe to delay, with the reason shown to the user.
const SAFE_WINDOWS_SERVICES: [(&str, &str); 12] = [
    ("Spooler", "Printing — only needed when you print"),
    ("WSearch", "Search indexing — can catch up after boot"),
    ("DiagTrack", "Telemetry upload — not needed at boot"),
    ("WerSvc", "Error reporting — not needed at boot"),
    ("Fax", "Fax — rarely used"),
    ("XblAuthManager", "Xbox sign-in — only for Xbox apps and games"),
    ("XboxNetApiSvc", "Xbox networking — only for Xbox games"),
    ("MapsBroker", "Offline maps downloads"),
    ("RemoteRegistry", "Remote registry access — rarely needed"),
    ("TrkWks", "Tracks moved shortcut targets — not needed at boot"),
    ("WMPNetworkSvc", "Media library sharing — rarely used"),
    ("iphlpsvc", "IPv6 transition tunnels — rarely needed at boot"),
];

pub fn is_updater(text: &str) -> bool {
    let t = text.to_lowercase();
    UPDATER_WORDS.iter().any(|w| t.contains(w))
}

pub fn is_helper(text: &str) -> bool {
    let t = text.to_lowercase();
    HELPER_WORDS.iter().any(|w| t.contains(w))
}

pub fn is_protected_service(name: &str, image_path: &str) -> bool {
    let n = name.to_lowercase();
    let p = image_path.to_lowercase();
    PROTECTED_SERVICES.contains(&n.as_str()) || PROTECTED_PATH_PARTS.iter().any(|x| p.contains(x))
}

/// State key for an app's cost measured at the end of a logon.
pub fn app_cost_key(exe: &str) -> String {
    format!("appcost_{exe}")
}

/// Record startup cost of all running startup apps (called when a logon settles).
pub fn record_app_costs(state: &mut crate::estimate::State) {
    let wanted: Vec<String> = StartupApps::new().apps.into_iter().map(|a| a.exe).collect();
    let mut sums: HashMap<String, (f64, u64)> = HashMap::new();
    for (exe, pid) in process_list() {
        if !wanted.contains(&exe) {
            continue;
        }
        if let Some(c) = procinfo::process_cost(pid) {
            let e = sums.entry(exe).or_default();
            e.0 += c.cpu_secs;
            e.1 += c.read_bytes + c.write_bytes;
        }
    }
    for (exe, (cpu, io)) in sums {
        state.set(&app_cost_key(&exe), format!("{cpu:.3} {io}"));
    }
}

fn under_windows_dir(path: &str) -> bool {
    let p = path.trim().trim_start_matches('"').to_lowercase();
    let windir = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into()).to_lowercase();
    p.starts_with(&windir) || p.starts_with("%systemroot%") || p.starts_with("%windir%")
}

/// Startup impact: numbers recorded at the end of the last logon win;
/// otherwise live numbers, but only for processes started recently.
fn impact_of(exe: &str, procs: &HashMap<String, Vec<u32>>, state: &crate::estimate::State) -> Impact {
    if let Some(v) = state.get(&app_cost_key(exe)) {
        let mut it = v.split_whitespace();
        if let (Some(Ok(cpu)), Some(Ok(io))) = (it.next().map(str::parse::<f64>), it.next().map(str::parse::<u64>)) {
            return Impact::classify(cpu, io);
        }
    }
    let Some(pids) = procs.get(exe) else { return Impact::Unknown };
    let (mut cpu, mut io, mut any) = (0.0, 0u64, false);
    for &pid in pids {
        if let Some(c) = procinfo::process_cost(pid) {
            if c.age_secs > LIVE_IMPACT_MAX_AGE_SECS {
                return Impact::Unknown;
            }
            cpu += c.cpu_secs;
            io += c.read_bytes + c.write_bytes;
            any = true;
        }
    }
    if any { Impact::classify(cpu, io) } else { Impact::Unknown }
}

pub fn analyse() -> Vec<Rec> {
    let state = crate::estimate::State::load_or_profile();
    let mut procs: HashMap<String, Vec<u32>> = HashMap::new();
    for (exe, pid) in process_list() {
        procs.entry(exe).or_default().push(pid);
    }
    let mut out = Vec::new();

    for app in StartupApps::new().apps {
        if PROTECTED_EXES.contains(&app.exe.as_str()) || under_windows_dir(&app.command) {
            continue;
        }
        let impact = impact_of(&app.exe, &procs, &state);
        let (reason, preselected) = if is_updater(&app.name) || is_updater(&app.exe) {
            ("Updater — the app still updates itself when you open it".to_string(), true)
        } else if is_helper(&app.name) || is_helper(&app.exe) {
            ("Helper/launcher — starts with Windows; the main app works without it".to_string(), false)
        } else if matches!(impact, Impact::High | Impact::Medium) {
            (format!("{} startup impact — launches with Windows every time", impact.label()), false)
        } else {
            continue;
        };
        out.push(Rec {
            target: Target::App {
                hive: app.hive,
                approved_sub: app.approved_sub.to_string(),
                value: app.value.clone(),
            },
            detail: format!("Startup app · {}", app.exe),
            name: app.name,
            impact,
            reason,
            preselected,
        });
    }

    for svc in auto_start_services() {
        let (display, image) = service_info(&svc);
        if is_protected_service(&svc, &image) {
            continue;
        }
        let exe = exe_from_cmd(&image).unwrap_or_default();
        let (reason, preselected, impact) = if is_windows_binary(&image) {
            match SAFE_WINDOWS_SERVICES.iter().find(|(n, _)| n.eq_ignore_ascii_case(&svc)) {
                Some((_, why)) => (why.to_string(), false, Impact::Unknown),
                None => continue, // never touch other Windows services
            }
        } else if is_updater(&svc) || is_updater(&display) {
            ("Third-party updater — still runs, ~2 min after boot".to_string(), true, impact_of(&exe, &procs, &state))
        } else {
            ("Third-party service — still runs, ~2 min after boot".to_string(), false, impact_of(&exe, &procs, &state))
        };
        out.push(Rec {
            target: Target::Service { name: svc.clone() },
            name: display,
            detail: format!("Service · {svc}"),
            impact,
            reason,
            preselected,
        });
    }

    out.sort_by(|a, b| {
        b.preselected
            .cmp(&a.preselected)
            .then(a.impact.cmp(&b.impact))
            .then(a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn updater_names() {
        assert!(is_updater("BraveSoftware Update"));
        assert!(!is_updater("logi_download_assistant.exe"));
        assert!(is_helper("logi_download_assistant.exe"));
        assert!(!is_updater("Ditto") && !is_helper("Ditto"));
    }

    #[test]
    fn security_services_protected() {
        assert!(is_protected_service("WinDefend", r#""C:\ProgramData\Microsoft\Windows Defender\platform\MsMpEng.exe""#));
        assert!(is_protected_service("MDCoreSvc", ""));
        assert!(!is_protected_service("gupdate", r#""C:\Program Files\Google\Update\GoogleUpdate.exe""#));
    }

    #[test]
    fn impact_thresholds() {
        assert_eq!(Impact::classify(1.5, 0), Impact::High);
        assert_eq!(Impact::classify(0.0, 4 << 20), Impact::High);
        assert_eq!(Impact::classify(0.5, 0), Impact::Medium);
        assert_eq!(Impact::classify(0.1, 1000), Impact::Low);
    }

    #[test]
    fn target_id_roundtrip() {
        for t in [
            Target::App { hive: Hive::CurrentUser, approved_sub: "Run".into(), value: "Foo | Bar".into() },
            Target::Service { name: "gupdate".into() },
        ] {
            assert_eq!(Target::parse(&t.id()), Some(t));
        }
    }
}
