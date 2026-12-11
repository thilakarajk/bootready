//! One logon-toast session, independent of how it is drawn: drives the
//! readiness checker, computes title/detail/progress, and records the result.
//! Used by both the lightweight Win32 toast and the GPUI toast.

use std::time::Instant;

use crate::checker::Checker;
use crate::estimate::State;
use crate::toast::{self, Cost, ToastKind};

/// Readiness sample interval.
pub const SAMPLE_MS: u64 = 2000;
/// Give up after this long (seconds since process start).
pub const TIMEOUT_SECS: f64 = 300.0;
/// Delay configured on the logon task.
pub const TASK_DELAY_SECS: u32 = 10;
/// Progress never shows more than this until readiness is confirmed.
pub const MAX_PENDING_PROGRESS: f64 = 0.95;
pub const HOLD_READY_SECS: f64 = 3.0;
pub const HOLD_TIMEOUT_SECS: f64 = 6.0;

pub struct Config {
    pub kind: ToastKind,
    /// Launched by the logon task (learns estimate, records cost).
    pub logon: bool,
    pub verbose: bool,
}

pub struct Outcome {
    pub ready: bool,
    /// Seconds since logon when readiness was confirmed (or timeout hit).
    pub elapsed: f64,
    pub pending: Vec<String>,
}

pub struct Session {
    pub cfg: Config,
    pub state: State,
    checker: Checker,
    start: Instant,
    estimate_secs: f64,
    base_elapsed: f64,
    pub title: String,
    pub detail: String,
    pub progress: f64,
    pub outcome: Option<Outcome>,
    finished_at: Option<f64>,
    first_paint: Option<Cost>,
}

/// Seconds since logon, approximated by the age of the oldest explorer.exe.
/// Falls back to the task's start delay.
pub fn seconds_since_logon() -> f64 {
    let age = crate::startup_apps::process_list()
        .into_iter()
        .filter(|(exe, _)| exe == "explorer.exe")
        .filter_map(|(_, pid)| crate::procinfo::process_cost(pid))
        .map(|c| c.age_secs)
        .fold(None, |m: Option<f64>, a| Some(m.map_or(a, |m| m.max(a))));
    match age {
        Some(a) if (0.0..=600.0).contains(&a) => a,
        _ => TASK_DELAY_SECS as f64,
    }
}

impl Session {
    pub fn new(cfg: Config) -> Session {
        let state = State::load_or_profile();
        let checker = Checker::new();
        if cfg.verbose {
            crate::log::log(&format!("start ({}): {}", cfg.kind.key(), checker.describe()));
        }
        // Manual runs start from zero on an already-settled system, so cap the
        // estimate to keep the bar meaningful.
        let estimate_secs = if cfg.logon { state.estimate_secs } else { state.estimate_secs.min(30.0) };
        let base_elapsed = if cfg.logon { seconds_since_logon() } else { 0.0 };
        let mut s = Session {
            cfg,
            state,
            checker,
            start: Instant::now(),
            estimate_secs,
            base_elapsed,
            title: String::new(),
            detail: "Checking startup apps and services…".into(),
            progress: 0.0,
            outcome: None,
            finished_at: None,
            first_paint: None,
        };
        s.tick();
        s
    }

    fn now(&self) -> f64 {
        self.start.elapsed().as_secs_f64()
    }

    pub fn since_logon(&self) -> f64 {
        self.base_elapsed + self.now()
    }

    pub fn finished(&self) -> bool {
        self.outcome.is_some()
    }

    pub fn ready(&self) -> bool {
        self.outcome.as_ref().is_some_and(|o| o.ready)
    }

    /// Call once right after the first frame is on screen.
    pub fn mark_first_paint(&mut self) {
        if self.first_paint.is_none() {
            self.first_paint = Some(Cost::snapshot_self());
        }
    }

    pub fn first_paint_cost(&self) -> Option<Cost> {
        self.first_paint
    }

    /// Cheap: update title/progress from elapsed time (call ~2×/s).
    pub fn tick(&mut self) {
        if self.finished() {
            return;
        }
        let elapsed = self.since_logon();
        let est = self.estimate_secs.max(1.0);
        self.progress = (elapsed / est).min(MAX_PENDING_PROGRESS);
        let left = (est - elapsed).ceil();
        self.title = if left >= 1.0 {
            format!("Getting your PC ready… about {left:.0} s left")
        } else {
            "Almost ready…".to_string()
        };
    }

    /// Take a readiness sample (call every `SAMPLE_MS`).
    pub fn sample(&mut self) {
        if self.finished() {
            return;
        }
        let now = self.now();
        let s = self.checker.sample(now);
        if self.cfg.verbose {
            crate::log::log(&format!(
                "sample t={:.0}s cpu={:.0}% disk_idle={} svc={:?} apps={:?} ready={}",
                self.since_logon(),
                s.cpu_busy,
                s.disk_idle.map_or("n/a".into(), |d| format!("{d:.0}%")),
                s.pending_services,
                s.pending_apps,
                s.ready
            ));
        }
        if s.ready {
            let elapsed = self.since_logon();
            self.title = "Ready to work ✓".into();
            self.detail = format!("Startup settled in {elapsed:.0} s");
            self.finish(Outcome { ready: true, elapsed, pending: Vec::new() });
        } else if now >= TIMEOUT_SECS {
            let mut pending = s.pending_services.clone();
            pending.extend(s.pending_apps.iter().cloned());
            self.title = "Startup still busy — you can start working".into();
            self.detail = if s.detail.is_empty() { "Timed out".into() } else { s.detail };
            let elapsed = self.since_logon();
            self.finish(Outcome { ready: false, elapsed, pending });
        } else {
            self.detail = s.detail;
        }
    }

    fn finish(&mut self, o: Outcome) {
        self.progress = 1.0;
        self.finished_at = Some(self.now());
        self.outcome = Some(o);
    }

    /// True once the result has been shown long enough; the toast should fade out.
    pub fn hold_elapsed(&self) -> bool {
        let hold = if self.ready() { HOLD_READY_SECS } else { HOLD_TIMEOUT_SECS };
        self.finished_at.is_some_and(|t| self.now() - t >= hold)
    }

    /// Persist the result: learn estimate + toast cost (logon only), log it.
    pub fn complete(mut self) {
        let mode = if self.cfg.logon { "logon" } else { "manual" };
        let kind = self.cfg.kind;
        let Some(o) = self.outcome.take() else {
            crate::log::log(&format!("{mode} ({}): closed before finishing", kind.key()));
            return;
        };
        if self.cfg.logon {
            if o.ready {
                self.state.learn(o.elapsed);
                // Startup apps have only been alive for this logon: their cost
                // now is their real startup impact (used by recommendations).
                crate::recommend::record_app_costs(&mut self.state);
            }
            if let Some(c) = self.first_paint {
                toast::record_logon(&mut self.state, kind, c);
            }
            self.state.save();
        }
        let paint = self.first_paint.map_or(String::new(), |c| format!(", toast first paint {:.0} ms", c.paint_ms));
        if o.ready {
            crate::log::log(&format!(
                "{mode} ({}): ready after {:.0} s (estimate now {:.0} s, {} samples){paint}",
                kind.key(),
                o.elapsed,
                self.state.estimate_secs,
                self.state.samples
            ));
        } else {
            crate::log::log(&format!(
                "{mode} ({}): timeout after {:.0} s, pending: {}{paint}",
                kind.key(),
                o.elapsed,
                o.pending.join(", ")
            ));
        }
    }
}

/// `--bench`: called by a toast right after its first frame. Appends the
/// snapshot to `bench-<kind>.txt`; the installer reads the median.
pub fn write_bench(kind: ToastKind) {
    let cost = Cost::snapshot_self();
    let path = crate::util::data_dir().join(format!("bench-{}.txt", kind.key()));
    let mut text = std::fs::read_to_string(&path).unwrap_or_default();
    text += &cost.to_line();
    text.push('\n');
    let _ = std::fs::write(path, text);
}

/// Read and delete bench results for `kind`; returns the median.
pub fn take_bench(kind: ToastKind) -> Option<Cost> {
    let path = crate::util::data_dir().join(format!("bench-{}.txt", kind.key()));
    let text = std::fs::read_to_string(&path).ok()?;
    let _ = std::fs::remove_file(&path);
    let runs: Vec<Cost> = text.lines().filter_map(Cost::from_line).collect();
    Cost::median(&runs)
}
