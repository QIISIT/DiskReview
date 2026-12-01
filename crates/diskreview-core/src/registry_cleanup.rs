//! Reversible cleanup of confirmed stale per-user App Paths registrations.

#[cfg(target_os = "linux")]
use std::path::Path;
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "windows", derive(serde::Serialize, serde::Deserialize))]
pub struct RegistryEntry {
    pub name: String,
    pub path: PathBuf,
}

pub struct RegistryCleanup {
    pub removed: usize,
    pub skipped: usize,
    pub backup: PathBuf,
    pub notes: Vec<String>,
}

pub struct RegistryRestore {
    pub restored: usize,
    pub skipped: usize,
    pub notes: Vec<String>,
}

#[cfg(target_os = "windows")]
#[path = "registry_cleanup/windows.rs"]
pub(crate) mod windows;
#[cfg(target_os = "windows")]
pub use windows::{backups, clean, restore, scan};

#[cfg(target_os = "linux")]
const UNSUPPORTED: &str = "Очистка реестра доступна в Windows.";

#[cfg(target_os = "linux")]
pub fn scan() -> Result<Vec<RegistryEntry>, String> {
    Err(UNSUPPORTED.into())
}

#[cfg(target_os = "linux")]
pub fn clean(_: &[RegistryEntry]) -> Result<RegistryCleanup, String> {
    Err(UNSUPPORTED.into())
}

#[cfg(target_os = "linux")]
pub fn restore(_: &Path) -> Result<RegistryRestore, String> {
    Err(UNSUPPORTED.into())
}

#[cfg(target_os = "linux")]
pub fn backups() -> Result<Vec<PathBuf>, String> {
    Err(UNSUPPORTED.into())
}

pub fn latest_backup() -> Result<Option<PathBuf>, String> {
    Ok(list_backups()?.into_iter().next())
}

pub fn list_backups() -> Result<Vec<PathBuf>, String> {
    backups()
}

pub fn restore_latest() -> Result<RegistryRestore, String> {
    let path = latest_backup()?.ok_or("Резервных копий реестра пока нет.")?;
    restore(&path)
}
