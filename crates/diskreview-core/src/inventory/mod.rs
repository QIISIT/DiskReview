use chrono::{DateTime, Utc};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "windows")]
mod windows;

pub struct Application {
    pub name: String,
    pub detail: String,
    pub activity: Option<DateTime<Utc>>,
    pub path: Option<PathBuf>,
    pub(crate) msi: Option<MsiProduct>,
}

#[derive(Clone)]
pub struct MsiProduct {
    #[cfg(target_os = "windows")]
    pub(crate) code: String,
    #[cfg(target_os = "windows")]
    pub(crate) name: String,
    #[cfg(target_os = "windows")]
    pub(crate) image: PathBuf,
}

impl Application {
    pub fn msi_product(&self) -> Option<&MsiProduct> {
        self.msi.as_ref()
    }

    pub fn activity_text(&self) -> String {
        self.activity
            .map(|date| date.format("%d.%m.%Y").to_string())
            .unwrap_or_else(|| "Нет данных".into())
    }

    pub fn rarely_used(&self, now: DateTime<Utc>) -> bool {
        self.activity
            .is_some_and(|date| (now - date).num_days() >= 90)
    }
}

pub struct Backup {
    pub name: String,
    pub kind: &'static str,
    pub detail: String,
    pub path: Option<PathBuf>,
}

#[derive(Default)]
pub struct Inventory {
    pub apps: Vec<Application>,
    pub backups: Vec<Backup>,
    pub notes: Vec<String>,
}

pub fn read(stop: &AtomicBool, mut progress: impl FnMut(&str)) -> Inventory {
    #[cfg(target_os = "linux")]
    use linux as platform;
    #[cfg(target_os = "windows")]
    use windows as platform;
    let mut data = Inventory::default();
    progress("Читаем сведения о приложениях…");
    platform::apps(stop, &mut data);
    if !stop.load(std::sync::atomic::Ordering::Relaxed) {
        progress("Ищем доступные резервные копии…");
        platform::backups(stop, &mut data);
    }
    data.apps
        .sort_by_cached_key(|item| item.name.to_lowercase());
    data.backups
        .sort_by_cached_key(|item| item.name.to_lowercase());
    data
}

pub fn open_location(path: &Path) -> std::io::Result<()> {
    #[cfg(target_os = "linux")]
    let mut command = std::process::Command::new("xdg-open");
    #[cfg(target_os = "windows")]
    let mut command = std::process::Command::new(crate::maintenance::windows::explorer()?);
    if !path.is_absolute() {
        return Err(std::io::Error::other("расположение недоступно"));
    }
    let directory = if path.is_dir() {
        path
    } else {
        path.parent()
            .filter(|parent| parent.is_dir())
            .ok_or_else(|| std::io::Error::other("расположение недоступно"))?
    };
    command.arg(directory).spawn()?;
    Ok(())
}
