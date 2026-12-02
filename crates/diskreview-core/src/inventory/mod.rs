use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use time::{Date, OffsetDateTime};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "windows")]
mod windows;

pub struct Application {
    pub name: String,
    pub detail: String,
    pub activity: Option<OffsetDateTime>,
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
            .map(|date| date_text(date.date()))
            .unwrap_or_else(|| crate::i18n::text("Нет данных").into())
    }

    pub fn rarely_used(&self, now: OffsetDateTime) -> bool {
        self.activity
            .is_some_and(|date| (now - date).whole_days() >= 90)
    }
}

fn date_text(date: Date) -> String {
    format!(
        "{:02}.{:02}.{:04}",
        date.day(),
        u8::from(date.month()),
        date.year()
    )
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
    progress(crate::i18n::text("Читаем сведения о приложениях…"));
    platform::apps(stop, &mut data);
    if !stop.load(std::sync::atomic::Ordering::Relaxed) {
        progress(crate::i18n::text("Ищем доступные резервные копии…"));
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
        return Err(std::io::Error::other(crate::i18n::text(
            "расположение недоступно",
        )));
    }
    let directory = if path.is_dir() {
        path
    } else {
        path.parent()
            .filter(|parent| parent.is_dir())
            .ok_or_else(|| std::io::Error::other(crate::i18n::text("расположение недоступно")))?
    };
    command.arg(directory).spawn()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activity_keeps_utc_format_and_ninety_day_threshold() {
        let activity = OffsetDateTime::from_unix_timestamp(0).unwrap();
        let application = Application {
            name: String::new(),
            detail: String::new(),
            activity: Some(activity),
            path: None,
            msi: None,
        };
        assert_eq!(application.activity_text(), "01.01.1970");
        assert!(application.rarely_used(activity + time::Duration::days(90)));
        assert!(!application.rarely_used(activity + time::Duration::seconds(90 * 86_400 - 1)));
    }
}
