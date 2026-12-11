//! Logon toast flavours and what each one costs at startup.
//!
//! Cost = a snapshot of the toast process taken right after its first frame is
//! painted: time to first paint, CPU time, disk read, peak memory. Measured
//! by `--bench` runs at install (warm cache) and refreshed at each real logon.

use crate::estimate::State;
use crate::procinfo;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToastKind {
    Lite,
    Gpui,
}

impl ToastKind {
    pub fn key(self) -> &'static str {
        match self {
            ToastKind::Lite => "lite",
            ToastKind::Gpui => "gpui",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            ToastKind::Lite => "Lightweight",
            ToastKind::Gpui => "Rich (GPUI)",
        }
    }
    pub fn parse(s: &str) -> Option<ToastKind> {
        match s.to_ascii_lowercase().as_str() {
            "lite" | "light" | "lightweight" => Some(ToastKind::Lite),
            "gpui" | "rich" => Some(ToastKind::Gpui),
            _ => None,
        }
    }
    /// Currently selected toast (default: Lite).
    pub fn current(state: &State) -> ToastKind {
        state.get("toast").and_then(ToastKind::parse).unwrap_or(ToastKind::Lite)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Cost {
    pub paint_ms: f64,
    pub cpu_s: f64,
    pub read_mb: f64,
    pub mem_mb: f64,
}

impl Cost {
    /// Snapshot of the current process (call right after the first frame).
    pub fn snapshot_self() -> Cost {
        let c = procinfo::self_cost();
        Cost {
            paint_ms: c.age_secs * 1000.0,
            cpu_s: c.cpu_secs,
            read_mb: c.read_bytes as f64 / 1_048_576.0,
            mem_mb: c.peak_ws_bytes as f64 / 1_048_576.0,
        }
    }

    pub fn to_line(&self) -> String {
        format!("{:.1} {:.3} {:.2} {:.1}", self.paint_ms, self.cpu_s, self.read_mb, self.mem_mb)
    }

    pub fn from_line(s: &str) -> Option<Cost> {
        let v: Vec<f64> = s.split_whitespace().filter_map(|x| x.parse().ok()).collect();
        (v.len() == 4).then(|| Cost { paint_ms: v[0], cpu_s: v[1], read_mb: v[2], mem_mb: v[3] })
    }

    /// Per-field median of several runs.
    pub fn median(runs: &[Cost]) -> Option<Cost> {
        if runs.is_empty() {
            return None;
        }
        let med = |f: fn(&Cost) -> f64| {
            let mut v: Vec<f64> = runs.iter().map(f).collect();
            v.sort_by(|a, b| a.total_cmp(b));
            v[v.len() / 2]
        };
        Some(Cost {
            paint_ms: med(|c| c.paint_ms),
            cpu_s: med(|c| c.cpu_s),
            read_mb: med(|c| c.read_mb),
            mem_mb: med(|c| c.mem_mb),
        })
    }

    /// Extra startup seconds this toast costs: the larger of paint time and CPU time.
    pub fn startup_secs(&self) -> f64 {
        (self.paint_ms / 1000.0).max(self.cpu_s)
    }
}

/// Where a cost figure came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Install,
    Logon,
}

impl Source {
    pub fn label(self) -> &'static str {
        match self {
            Source::Install => "measured at install (warm cache; logon is slower)",
            Source::Logon => "measured at logon",
        }
    }
}

fn key(prefix: &str, kind: ToastKind) -> String {
    format!("{prefix}_{}", kind.key())
}

pub fn set_bench(state: &mut State, kind: ToastKind, cost: Cost) {
    state.set(&key("bench", kind), cost.to_line());
}

/// Fold a real-logon measurement into a rolling average.
pub fn record_logon(state: &mut State, kind: ToastKind, cost: Cost) {
    let k = key("logon", kind);
    let merged = match state.get(&k).and_then(Cost::from_line) {
        Some(old) => Cost {
            paint_ms: (old.paint_ms + cost.paint_ms) / 2.0,
            cpu_s: (old.cpu_s + cost.cpu_s) / 2.0,
            read_mb: (old.read_mb + cost.read_mb) / 2.0,
            mem_mb: (old.mem_mb + cost.mem_mb) / 2.0,
        },
        None => cost,
    };
    state.set(&k, merged.to_line());
}

/// Best known cost for a toast: real logon numbers win over the install benchmark.
pub fn cost_of(state: &State, kind: ToastKind) -> Option<(Cost, Source)> {
    if let Some(c) = state.get(&key("logon", kind)).and_then(Cost::from_line) {
        return Some((c, Source::Logon));
    }
    state.get(&key("bench", kind)).and_then(Cost::from_line).map(|c| (c, Source::Install))
}

/// Comparison between the two toasts.
pub struct Comparison {
    pub lite: Option<(Cost, Source)>,
    pub gpui: Option<(Cost, Source)>,
    /// Extra seconds GPUI adds over Lite (None if either is unmeasured).
    pub delta_secs: Option<f64>,
    /// `delta_secs` as a share of the learned startup estimate.
    pub delta_pct: Option<f64>,
    pub considerable: bool,
}

/// "Considerable" = GPUI adds more than this many seconds ...
pub const CONSIDERABLE_SECS: f64 = 0.5;
/// ... or more than this share of the startup estimate.
pub const CONSIDERABLE_SHARE: f64 = 0.02;

pub fn is_considerable(delta_secs: f64, estimate_secs: f64) -> bool {
    delta_secs > CONSIDERABLE_SECS || (estimate_secs > 0.0 && delta_secs / estimate_secs > CONSIDERABLE_SHARE)
}

pub fn compare(state: &State) -> Comparison {
    let lite = cost_of(state, ToastKind::Lite);
    let gpui = cost_of(state, ToastKind::Gpui);
    let delta_secs = match (lite, gpui) {
        (Some((l, _)), Some((g, _))) => Some((g.startup_secs() - l.startup_secs()).max(0.0)),
        _ => None,
    };
    let delta_pct = delta_secs.map(|d| 100.0 * d / state.estimate_secs.max(1.0));
    Comparison {
        lite,
        gpui,
        delta_secs,
        delta_pct,
        considerable: delta_secs.is_some_and(|d| is_considerable(d, state.estimate_secs)),
    }
}

impl Comparison {
    /// Console table, e.g. for `--install` and `--toast`.
    pub fn table(&self, estimate_secs: f64) -> String {
        let mut s = String::from("Logon toast      First paint   CPU       Disk read   Memory\n");
        for (kind, c) in [(ToastKind::Lite, self.lite), (ToastKind::Gpui, self.gpui)] {
            match c {
                Some((c, src)) => s += &format!(
                    "{:<16} {:>8.0} ms  {:>6.2} s  {:>7.1} MB  {:>5.0} MB   ({})\n",
                    kind.label(),
                    c.paint_ms,
                    c.cpu_s,
                    c.read_mb,
                    c.mem_mb,
                    src.label()
                ),
                None => s += &format!("{:<16} not measured\n", kind.label()),
            }
        }
        if let (Some(d), Some(p)) = (self.delta_secs, self.delta_pct) {
            s += &format!(
                "→ Rich toast adds ~{d:.1} s to every boot (≈{p:.1} % of your {estimate_secs:.0} s startup){}\n",
                if self.considerable { " — CONSIDERABLE, Lightweight recommended" } else { "" }
            );
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn considerable_threshold() {
        assert!(!is_considerable(0.3, 49.0));
        assert!(is_considerable(0.6, 49.0)); // > 0.5 s
        assert!(is_considerable(0.3, 10.0)); // 3 % of 10 s
    }

    #[test]
    fn cost_line_roundtrip_and_median() {
        let a = Cost { paint_ms: 10.0, cpu_s: 0.03, read_mb: 0.4, mem_mb: 9.0 };
        assert_eq!(Cost::from_line(&a.to_line()), Some(a));
        let b = Cost { paint_ms: 30.0, ..a };
        let c = Cost { paint_ms: 20.0, ..a };
        assert_eq!(Cost::median(&[a, b, c]).unwrap().paint_ms, 20.0);
    }
}
