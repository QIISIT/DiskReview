//! Read-only inspection and user preferences for DiskReview.

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
compile_error!("DiskReview supports Linux and Windows");

pub mod custom_rules;
pub mod inventory;
pub mod maintenance;
pub mod operations;
#[cfg(windows)]
pub mod privacy;
mod platform;
mod recycle;
pub mod registry_cleanup;
#[cfg(windows)]
pub mod registry_editor;
#[cfg(windows)]
pub mod registry_snapshot;
#[cfg(windows)]
mod registry_values;
mod rules;
pub mod scan;
#[cfg(windows)]
pub mod startup;
pub mod state;
