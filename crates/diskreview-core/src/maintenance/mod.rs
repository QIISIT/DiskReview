use crate::inventory::MsiProduct;
use std::sync::atomic::AtomicBool;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "windows")]
pub(crate) mod windows;
#[cfg(windows)]
pub use windows::{system_dir, update_leftovers};

mod services;
pub use services::{Scenario, Service};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Automatic,
    Delayed,
    Manual,
    Disabled,
}

impl Mode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Automatic => crate::i18n::text("Автоматически"),
            Self::Delayed => crate::i18n::text("Отложенный запуск"),
            Self::Manual => crate::i18n::text("Вручную"),
            Self::Disabled => crate::i18n::text("Отключена"),
        }
    }

    #[cfg(any(target_os = "windows", test))]
    fn arg(self) -> &'static str {
        match self {
            Self::Automatic => "auto",
            Self::Delayed => "delayed-auto",
            Self::Manual => "demand",
            Self::Disabled => "disabled",
        }
    }

    #[cfg(any(target_os = "windows", test))]
    fn from_arg(value: &str) -> Option<Self> {
        [Self::Automatic, Self::Delayed, Self::Manual, Self::Disabled]
            .into_iter()
            .find(|mode| mode.arg() == value)
    }
}

pub struct ServiceInfo {
    pub name: String,
    pub key: String,
    pub status: &'static str,
    pub startup: &'static str,
    pub changeable: Option<Service>,
    pub can_apply: bool,
    pub saved: Option<Mode>,
}

pub struct ServiceList {
    pub rows: Vec<ServiceInfo>,
    pub notice: Option<String>,
    pub management_warning: Option<&'static str>,
}

#[derive(Clone, Copy, Debug)]
pub enum Component {
    OneDrive,
    Cortana,
    Solitaire,
}

impl Component {
    pub const ALL: [Self; 3] = [Self::OneDrive, Self::Cortana, Self::Solitaire];

    pub fn label(self) -> &'static str {
        match self {
            Self::OneDrive => "OneDrive",
            Self::Cortana => "Cortana",
            Self::Solitaire => "Microsoft Solitaire Collection",
        }
    }

    pub fn effect(self) -> &'static str {
        match self {
            Self::OneDrive => crate::i18n::text(
                "Синхронизация на этом компьютере прекратится. Дождитесь синхронизации и скачайте нужные офлайн-файлы.",
            ),
            Self::Cortana => crate::i18n::text(
                "Удаляется пакет текущего пользователя, если Windows разрешает удаление.",
            ),
            Self::Solitaire => crate::i18n::text(
                "Удаляется пакет текущего пользователя. Локальные настройки игры могут быть потеряны.",
            ),
        }
    }
}

pub enum Action {
    Service {
        service: Service,
        restore: bool,
    },
    Component {
        component: Component,
        elevated: bool,
    },
    Uninstall {
        product: MsiProduct,
        retry: bool,
    },
    InstalledApps,
    SystemProtection,
    Storage,
    DiskCleanup,
}

#[derive(Debug)]
pub struct Failure {
    pub message: String,
    pub retry_as_admin: Option<Component>,
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Self {
            message,
            retry_as_admin: None,
        }
    }
}

impl Component {
    pub fn admin_effect(self) -> Option<&'static str> {
        match self {
            Self::OneDrive => Some(crate::i18n::text(
                "Если OneDrive установлен на весь компьютер, удаление затронет всех пользователей. Папка OneDrive и её файлы сохранятся.",
            )),
            Self::Cortana => Some(crate::i18n::text(
                "PowerShell повторит удаление Cortana для исходной учётной записи Windows.",
            )),
            Self::Solitaire => None,
        }
    }
}

pub fn services() -> Result<ServiceList, String> {
    #[cfg(target_os = "windows")]
    {
        return windows::services();
    }
    #[cfg(target_os = "linux")]
    linux::services()
}

#[derive(Debug, PartialEq, Eq)]
pub enum Leftover {
    Folder(std::path::PathBuf),
    Registry(String),
}

pub struct LeftoverReport {
    pub name: String,
    pub entries: Vec<Leftover>,
    pub notes: Vec<String>,
}

pub struct Outcome {
    pub message: String,
    pub leftovers: Option<LeftoverReport>,
}

pub fn perform(
    action: Action,
    stop: &AtomicBool,
    progress: impl FnMut(&str),
) -> Result<String, Failure> {
    perform_with_review(action, stop, progress).map(|outcome| outcome.message)
}

pub fn perform_with_review(
    action: Action,
    stop: &AtomicBool,
    progress: impl FnMut(&str),
) -> Result<Outcome, Failure> {
    #[cfg(target_os = "windows")]
    {
        return windows::perform(action, stop, progress);
    }
    #[cfg(target_os = "linux")]
    {
        let _ = (action, stop, progress);
        Err(Failure::from(
            crate::i18n::text("Это действие доступно в Windows.").to_owned(),
        ))
    }
}

pub fn open_leftover_folder(path: &std::path::Path) -> std::io::Result<()> {
    #[cfg(windows)]
    return windows::open_leftover_folder(path);
    #[cfg(not(windows))]
    {
        let _ = path;
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            crate::i18n::text("Доступно в Windows."),
        ))
    }
}

#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ServiceBackup {
    before: Mode,
    applied: Mode,
}

#[cfg(any(windows, test))]
impl ServiceBackup {
    fn decode(value: &str) -> Result<Self, String> {
        let (before, applied) = value.split_once(':').unwrap_or((value, "disabled"));
        let before = Mode::from_arg(before);
        let applied = Mode::from_arg(applied);
        match (before, applied) {
            (Some(before), Some(applied @ (Mode::Manual | Mode::Disabled)))
                if before != applied && before != Mode::Disabled =>
            {
                Ok(Self { before, applied })
            }
            _ => Err(crate::i18n::text("Сохранённый исходный режим повреждён.").into()),
        }
    }

    fn read(state: &crate::state::State, service: Service) -> Result<Option<Self>, String> {
        state
            .preference(&format!("service.{}", service.key()))
            .map_err(|error| error.to_string())?
            .as_deref()
            .map(Self::decode)
            .transpose()
    }

    fn restore_from(self, current: Mode) -> bool {
        current == self.applied || current == self.before
    }
}

#[cfg(any(windows, test))]
fn edit_service(
    state: &crate::state::State,
    service: Service,
    restore: bool,
    mut read: impl FnMut() -> Result<Option<Mode>, String>,
    mut write: impl FnMut(Mode) -> Result<(), String>,
) -> Result<Mode, String> {
    let key = format!("service.{}", service.key());
    let current = read()?.ok_or(crate::i18n::text(
        "Служба отсутствует или тип запуска недоступен.",
    ))?;
    let backup = ServiceBackup::read(state, service)?;
    let target = if restore {
        let backup = backup.ok_or(crate::i18n::text("Исходный режим не записан."))?;
        if !backup.restore_from(current) {
            return Err(crate::i18n::text(
                "Режим службы изменён вне DiskReview. Восстановление остановлено.",
            )
            .into());
        }
        backup.before
    } else {
        let applied = service.recommendation().target;
        if current == applied {
            return Ok(current);
        }
        if current == Mode::Disabled {
            return Err(crate::i18n::text("Служба уже отключена вне этого действия.").into());
        }
        if backup.is_some_and(|backup| backup.before != current || backup.applied != applied) {
            return Err(crate::i18n::text("Режим службы изменён вне DiskReview.").into());
        }
        let previous = format!("{}:{}", current.arg(), applied.arg());
        state
            .set_preference(&key, Some(&previous))
            .map_err(|error| error.to_string())?;
        applied
    };
    if current != target {
        if read()? != Some(current) {
            return Err(crate::i18n::text("Режим службы изменился. Обновите сведения.").into());
        }
        write(target)?;
    }
    if read()? != Some(target) {
        return Err(crate::i18n::text("Windows не подтвердила выбранный режим.").into());
    }
    if restore {
        state
            .set_preference(&key, None)
            .map_err(|error| error.to_string())?;
    }
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn service_retains_precise_mode_across_uac_refusal_and_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("settings.sqlite3");
        let state = crate::state::State::open_at(&db).unwrap();
        let mode = Cell::new(Mode::Delayed);
        let read = || Ok(Some(mode.get()));
        let accept = |target| {
            mode.set(target);
            Ok(())
        };
        assert!(
            edit_service(&state, Service::Print, false, read, |_| Err(
                "UAC отменён".into()
            ))
            .is_err()
        );
        assert_eq!(mode.get(), Mode::Delayed);
        assert_eq!(
            state.preference("service.Spooler").unwrap().as_deref(),
            Some("delayed-auto:disabled")
        );
        drop(state);
        let state = crate::state::State::open_at(&db).unwrap();
        assert_eq!(
            edit_service(&state, Service::Print, false, read, accept).unwrap(),
            Mode::Disabled
        );
        mode.set(Mode::Manual);
        assert!(edit_service(&state, Service::Print, true, read, accept).is_err());
        mode.set(Mode::Disabled);
        assert_eq!(
            edit_service(&state, Service::Print, true, read, accept).unwrap(),
            Mode::Delayed
        );
        assert!(state.preference("service.Spooler").unwrap().is_none());
    }
    #[test]
    fn manual_change_tracks_its_target_and_legacy_restore_remains_available() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::state::State::open_at(&dir.path().join("test.sqlite3")).unwrap();
        let mode = Cell::new(Mode::Automatic);
        let read = || Ok(Some(mode.get()));
        let accept = |target| {
            mode.set(target);
            Ok(())
        };
        assert_eq!(
            edit_service(&state, Service::Search, false, read, accept).unwrap(),
            Mode::Manual
        );
        assert_eq!(
            state.preference("service.WSearch").unwrap().as_deref(),
            Some("auto:demand")
        );
        mode.set(Mode::Disabled);
        assert!(edit_service(&state, Service::Search, true, read, accept).is_err());
        mode.set(Mode::Manual);
        assert_eq!(
            edit_service(&state, Service::Search, true, read, accept).unwrap(),
            Mode::Automatic
        );
        state
            .set_preference("service.Fax", Some("delayed-auto"))
            .unwrap();
        mode.set(Mode::Disabled);
        assert_eq!(
            edit_service(&state, Service::Fax, true, read, accept).unwrap(),
            Mode::Delayed
        );
    }
}
