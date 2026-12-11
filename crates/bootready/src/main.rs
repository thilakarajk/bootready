//! bootready — runs at logon, shows a small top-center progress toast until
//! startup apps/services have settled and CPU/disk are quiet, then exits.
//!
//! Usage:
//!   bootready --install [--toast lite|gpui]   copy exes, profile + benchmark, register
//!                                             logon task, open recommendations window
//!   bootready --uninstall                     remove logon task
//!   bootready --status                        estimate, toast, profile, recent log
//!   bootready --toast lite|gpui               switch logon toast (shows cost comparison)
//!   bootready --recommend                     open recommendations window
//!   bootready --analyse                       print recommendations to the console
//!   bootready --restore                       undo every applied recommendation
//!   bootready [--verbose]                     run the check now (manual)
//!   bootready --logon                         what the logon task runs
//!   bootready --bench                         render one off-screen frame, record cost
//!   bootready --apply-pending                 internal: elevated apply step

#![windows_subsystem = "windows"]

mod install;
mod overlay;

use std::process::Command;

use bootready_core::apply;
use bootready_core::estimate::State;
use bootready_core::session::Config;
use bootready_core::toast::{self, ToastKind};
use bootready_core::util;
use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, PROCESS_MODE_BACKGROUND_BEGIN, SetPriorityClass,
};
use windows_sys::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};

fn status() -> String {
    let dir = util::data_dir();
    let mut s = match State::load() {
        Some(st) => {
            let kind = ToastKind::current(&st);
            let cost = toast::cost_of(&st, kind).map_or("not measured yet".to_string(), |(c, src)| {
                format!("first paint {:.0} ms, CPU {:.2} s ({})", c.paint_ms, c.cpu_s, src.label())
            });
            format!(
                "Estimate: {:.0} s ({} learned logons{})\nLogon toast: {} — {}\nProfile: {}\nApplied recommendations: {} (undo: bootready --restore)\n",
                st.estimate_secs,
                st.samples,
                st.last_actual.map_or(String::new(), |a| format!(", last {a:.0} s")),
                kind.label(),
                cost,
                st.profile,
                apply::journal_count()
            )
        }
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

fn this_exe() -> std::path::PathBuf {
    std::env::current_exe().unwrap_or_else(|_| install::installed_exe(install::LITE_EXE))
}

fn restore() -> Result<String, String> {
    let rep = apply::restore(&this_exe());
    let mut s = format!("Restored {} change(s).", rep.done.len());
    for (id, e) in &rep.failed {
        s += &format!("\n  failed: {id}: {e}");
    }
    if !rep.skipped.is_empty() {
        s += &format!("\n  {} item(s) need administrator permission — run --restore again and accept the prompt.", rep.skipped.len());
    }
    Ok(s)
}

/// `--analyse`: the recommendations as text ([x] = pre-selected).
fn analyse_text() -> String {
    let recs = bootready_core::recommend::analyse();
    let mut s = format!("{} recommendation(s):\n", recs.len());
    for r in &recs {
        s += &format!(
            "  [{}] {:<11} {:<46} {:<12} {}\n      {}\n",
            if r.preselected { "x" } else { " " },
            r.target.change_label(),
            r.name,
            r.impact.label(),
            r.detail,
            r.reason
        );
    }
    s
}

fn recommend() -> Result<String, String> {
    let ui = this_exe().with_file_name(install::UI_EXE);
    let ui = if ui.exists() { ui } else { install::installed_exe(install::UI_EXE) };
    Command::new(&ui)
        .arg("--recommend")
        .spawn()
        .map(|_| "Opened recommendations window.".to_string())
        .map_err(|e| format!("cannot start {}: {e}", ui.display()))
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let has = |f: &str| args.iter().any(|a| a == f);
    let value_of = |f: &str| args.iter().position(|a| a == f).and_then(|i| args.get(i + 1)).cloned();

    if has("--apply-pending") {
        std::process::exit(apply::apply_pending());
    }
    let toast_arg = match value_of("--toast").map(|v| ToastKind::parse(&v).ok_or(v)) {
        Some(Ok(k)) => Some(k),
        Some(Err(v)) => std::process::exit(cli(Err(format!("unknown toast '{v}' (use lite or gpui)")))),
        None => None,
    };
    if has("--install") {
        std::process::exit(cli(install::install(toast_arg)));
    }
    if has("--uninstall") {
        std::process::exit(cli(install::uninstall()));
    }
    if has("--status") {
        std::process::exit(cli(Ok(status())));
    }
    if has("--restore") {
        std::process::exit(cli(restore()));
    }
    if has("--recommend") {
        std::process::exit(cli(recommend()));
    }
    if has("--analyse") {
        std::process::exit(cli(Ok(analyse_text())));
    }
    if let Some(kind) = toast_arg {
        std::process::exit(cli(install::set_toast(kind)));
    }

    // Lowest CPU, I/O and memory priority: never compete with startup work.
    unsafe {
        SetPriorityClass(GetCurrentProcess(), PROCESS_MODE_BACKGROUND_BEGIN);
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    overlay::run(
        Config { kind: ToastKind::Lite, logon: has("--logon"), verbose: has("--verbose") },
        has("--bench"),
    );
}
