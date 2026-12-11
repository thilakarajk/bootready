//! bootready-ui — GPUI front end for bootready.
//!
//!   bootready-ui [--recommend]           "Speed up startup" recommendations window
//!   bootready-ui --toast [--logon] [--verbose]   rich logon toast
//!   bootready-ui --bench                 render one off-screen toast frame, record cost

#![windows_subsystem = "windows"]

mod look;
mod recommend_view;
mod toast_view;

use bootready_core::session::Config;
use bootready_core::toast::ToastKind;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, PROCESS_MODE_BACKGROUND_BEGIN, SetPriorityClass,
};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let has = |f: &str| args.iter().any(|a| a == f);

    if has("--toast") || has("--bench") {
        // Same rule as the lightweight toast: never compete with startup work.
        unsafe { SetPriorityClass(GetCurrentProcess(), PROCESS_MODE_BACKGROUND_BEGIN) };
        toast_view::run(
            Config { kind: ToastKind::Gpui, logon: has("--logon"), verbose: has("--verbose") },
            has("--bench"),
        );
    } else {
        recommend_view::run();
    }
}
