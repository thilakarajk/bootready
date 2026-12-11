//! Readiness decision: combines CPU, disk, services and startup apps,
//! requiring several consecutive "quiet" samples.

use crate::metrics::{Cpu, Disk};
use crate::services::Services;
use crate::startup_apps::StartupApps;

/// CPU must be at or below this busy % ...
pub const CPU_BUSY_MAX: f64 = 15.0;
/// ... and disk at or above this idle % ...
pub const DISK_IDLE_MIN: f64 = 85.0;
/// ... for this many consecutive samples.
pub const STABLE_SAMPLES: u32 = 3;
/// Startup apps never seen running (e.g. launched and already exited) stop
/// blocking once the system has been otherwise quiet for this long.
pub const APP_GRACE_SECS: f64 = 15.0;

pub struct Sample {
    pub ready: bool,
    /// Human readable reason we're still waiting (empty when ready).
    pub detail: String,
    pub cpu_busy: f64,
    pub disk_idle: Option<f64>,
    pub pending_services: Vec<String>,
    pub pending_apps: Vec<String>,
}

pub struct Checker {
    cpu: Cpu,
    disk: Option<Disk>,
    services: Services,
    apps: StartupApps,
    stable: u32,
    quiet_since: Option<f64>,
}

fn first_plus(items: &[String]) -> String {
    match items.len() {
        0 => String::new(),
        1 => items[0].clone(),
        n => format!("{} (+{})", items[0], n - 1),
    }
}

impl Checker {
    pub fn new() -> Self {
        Checker {
            cpu: Cpu::new(),
            disk: Disk::new(),
            services: Services::new(),
            apps: StartupApps::new(),
            stable: 0,
            quiet_since: None,
        }
    }

    pub fn describe(&self) -> String {
        let apps: Vec<&str> = self.apps.list().iter().map(|a| a.exe.as_str()).collect();
        format!(
            "tracking {} auto services, {} startup apps [{}], {} physical disk(s)",
            self.services.count(),
            self.apps.count(),
            apps.join(", "),
            self.disk.as_ref().map_or(0, |d| d.count())
        )
    }

    /// Take one sample. `now` = seconds since this process started.
    pub fn sample(&mut self, now: f64) -> Sample {
        let cpu_busy = self.cpu.busy_percent();
        let disk_idle = self.disk.as_mut().and_then(|d| d.idle_percent());
        let pending_services = self.services.pending();
        let pending_apps = self.apps.pending();

        let cpu_ok = cpu_busy <= CPU_BUSY_MAX;
        let disk_ok = disk_idle.map_or(true, |d| d >= DISK_IDLE_MIN);
        let svc_ok = pending_services.is_empty();
        let quiet = cpu_ok && disk_ok && svc_ok;

        if quiet {
            self.quiet_since.get_or_insert(now);
        } else {
            self.quiet_since = None;
        }
        let apps_ok = pending_apps.is_empty()
            || self.quiet_since.is_some_and(|t| now - t >= APP_GRACE_SECS);

        if quiet && apps_ok {
            self.stable += 1;
        } else {
            self.stable = 0;
        }
        let ready = self.stable >= STABLE_SAMPLES;

        let detail = if !svc_ok {
            format!("Starting services: {}", first_plus(&pending_services))
        } else if !pending_apps.is_empty() && !apps_ok {
            format!("Waiting for apps: {}", first_plus(&pending_apps))
        } else if !cpu_ok {
            format!("CPU busy {cpu_busy:.0}%")
        } else if !disk_ok {
            format!("Disk busy {:.0}%", 100.0 - disk_idle.unwrap_or(0.0))
        } else if !ready {
            "Settling…".to_string()
        } else {
            String::new()
        };

        Sample { ready, detail, cpu_busy, disk_idle, pending_services, pending_apps }
    }
}
