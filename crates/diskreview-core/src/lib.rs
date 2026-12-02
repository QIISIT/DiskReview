//! Read-only inspection and user preferences for DiskReview.

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
compile_error!("DiskReview supports Linux and Windows");

#[macro_use]
pub mod i18n;
pub mod custom_rules;
#[cfg(windows)]
pub mod install_monitor;
pub mod inventory;
pub mod maintenance;
pub mod operations;
mod permanent;
mod platform;
#[cfg(windows)]
pub mod privacy;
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
pub mod space_map;
#[cfg(windows)]
pub mod startup;
pub mod state;
pub mod volume;
