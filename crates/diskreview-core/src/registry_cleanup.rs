//! Reversible cleanup of stale per-user launch and uninstall registrations.

#[cfg(target_os = "linux")]
use std::path::Path;
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "windows", derive(serde::Serialize, serde::Deserialize))]
pub struct RegistryEntry {
    pub name: String,
    pub path: PathBuf,
    #[cfg_attr(windows, serde(default, skip_serializing_if = "Option::is_none"))]
    pub uninstall: Option<UninstallRegistration>,
    #[cfg_attr(windows, serde(default, skip_serializing_if = "Option::is_none"))]
    pub reference: Option<Reference>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(windows, derive(serde::Serialize, serde::Deserialize))]
pub struct UninstallRegistration {
    pub title: String,
    pub values: Vec<UninstallValue>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(windows, derive(serde::Serialize, serde::Deserialize))]
pub struct UninstallValue {
    pub name: String,
    pub code: u8,
    pub bytes: Vec<u8>,
}

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub enum Category {
    AppPaths,
    Uninstall,
    TypedPaths,
    Mui,
    SharedDlls,
    Associations,
    Com,
}

impl Category {
    pub const ALL: [Self; 7] = [
        Self::AppPaths,
        Self::Uninstall,
        Self::TypedPaths,
        Self::Mui,
        Self::SharedDlls,
        Self::Associations,
        Self::Com,
    ];

    pub fn advanced(self) -> bool {
        matches!(self, Self::Associations | Self::Com | Self::SharedDlls)
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::AppPaths => crate::i18n::text("App Paths · Проверить"),
            Self::Uninstall => crate::i18n::text("Остатки удаления · Проверить"),
            Self::TypedPaths => crate::i18n::text("Пути файлов и папок · Безопасно"),
            Self::Mui => crate::i18n::text("Кэш MUI · Безопасно"),
            Self::SharedDlls => crate::i18n::text("Общие DLL · Расширенный"),
            Self::Associations => crate::i18n::text("Ассоциации и ProgID · Расширенный"),
            Self::Com => crate::i18n::text("COM и ActiveX · Расширенный"),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reference {
    #[serde(default)]
    pub machine: bool,
    pub category: Category,
    pub child: String,
    pub value: String,
    pub kind: u32,
    pub data: Vec<u8>,
}

impl RegistryEntry {
    pub fn category(&self) -> Category {
        self.reference
            .as_ref()
            .map(|r| r.category)
            .unwrap_or_else(|| {
                if self.uninstall.is_some() {
                    Category::Uninstall
                } else {
                    Category::AppPaths
                }
            })
    }

    pub fn label(&self) -> String {
        if let Some(r) = &self.reference {
            let reason = if r.category == Category::Associations {
                crate::i18n::text("ProgID отсутствует")
            } else {
                crate::i18n::text("целевой путь отсутствует")
            };
            return format!("{} · {} · {reason}", r.category.title(), self.name);
        }
        self.uninstall.as_ref().map_or_else(
            || localized_format!("App Paths · программа отсутствует · {}", self.name),
            |record| {
                localized_format!(
                    "Запись удаления · папка и деинсталлятор отсутствуют · {}",
                    record.title
                )
            },
        )
    }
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
pub use windows::{backups, clean, machine_action, restore, scan, scan_with_stop};

#[cfg(target_os = "linux")]
const UNSUPPORTED: &str = "Очистка реестра доступна в Windows.";

#[cfg(target_os = "linux")]
pub fn scan() -> Result<Vec<RegistryEntry>, String> {
    Err(crate::i18n::text(UNSUPPORTED).into())
}

#[cfg(target_os = "linux")]
pub fn scan_with_stop(_: &std::sync::atomic::AtomicBool) -> Result<Vec<RegistryEntry>, String> {
    scan()
}

#[cfg(target_os = "linux")]
pub fn clean(_: &[RegistryEntry]) -> Result<RegistryCleanup, String> {
    Err(crate::i18n::text(UNSUPPORTED).into())
}

#[cfg(target_os = "linux")]
pub fn restore(_: &Path) -> Result<RegistryRestore, String> {
    Err(crate::i18n::text(UNSUPPORTED).into())
}

#[cfg(target_os = "linux")]
pub fn backups() -> Result<Vec<PathBuf>, String> {
    Err(crate::i18n::text(UNSUPPORTED).into())
}

pub fn latest_backup() -> Result<Option<PathBuf>, String> {
    Ok(list_backups()?.into_iter().next())
}

pub fn list_backups() -> Result<Vec<PathBuf>, String> {
    backups()
}

pub fn restore_latest() -> Result<RegistryRestore, String> {
    let path = latest_backup()?.ok_or(crate::i18n::text("Резервных копий реестра пока нет."))?;
    restore(&path)
}
