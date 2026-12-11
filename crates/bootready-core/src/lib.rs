//! Shared logic for bootready: readiness checks, system analysis,
//! startup-time estimate, toast sessions, recommendations and the
//! apply/undo journal.

pub mod apply;
pub mod checker;
pub mod estimate;
pub mod log;
pub mod metrics;
pub mod procinfo;
pub mod recommend;
pub mod services;
pub mod session;
pub mod startup_apps;
pub mod toast;
pub mod util;
