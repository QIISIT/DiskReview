//! Read-only inspection and user preferences for DiskReview.

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
compile_error!("DiskReview supports Linux and Windows");

mod platform;
mod rules;
pub mod scan;
pub mod state;
