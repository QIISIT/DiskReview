use crate::inventory::MsiProduct;
use std::sync::atomic::AtomicBool;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "windows")]
pub(crate) mod windows;
#[cfg(windows)]
pub use windows::system_dir;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Service {
    Print,
    Fax,
}

impl Service {
    pub const ALL: [Self; 2] = [Self::Print, Self::Fax];

    pub fn label(self) -> &'static str {
        match self {
            Self::Print => "Печать",
            Self::Fax => "Факс",
        }
    }

    pub fn effect(self) -> &'static str {
        match self {
            Self::Print => {
                "Затронет принтеры и печать в PDF. Новый режим действует при следующем запуске службы."
            }
            Self::Fax => {
                "Затронет приём и отправку факсов. Новый режим действует при следующем запуске службы."
            }
        }
    }

    #[cfg(any(target_os = "windows", test))]
    fn key(self) -> &'static str {
        match self {
            Self::Print => "Spooler",
            Self::Fax => "Fax",
        }
    }
}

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
            Self::Automatic => "Автоматически",
            Self::Delayed => "Отложенный запуск",
            Self::Manual => "Вручную",
            Self::Disabled => "Отключена",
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
    pub can_disable: bool,
    pub saved: Option<Mode>,
}

pub struct ServiceList {
    pub rows: Vec<ServiceInfo>,
    pub notice: Option<String>,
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
            Self::OneDrive => {
                "Синхронизация на этом компьютере прекратится. Дождитесь синхронизации и скачайте нужные офлайн-файлы."
            }
            Self::Cortana => {
                "Удаляется пакет текущего пользователя, если Windows разрешает удаление."
            }
            Self::Solitaire => {
                "Удаляется пакет текущего пользователя. Локальные настройки игры могут быть потеряны."
            }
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
            Self::OneDrive => Some(
                "Если OneDrive установлен на весь компьютер, удаление затронет всех пользователей. Папка OneDrive и её файлы сохранятся.",
            ),
            Self::Cortana => {
                Some("PowerShell повторит удаление Cortana для исходной учётной записи Windows.")
            }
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
        Err(Failure::from("Это действие доступно в Windows.".to_owned()))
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
            "Доступно в Windows.",
        ))
    }
}

#[cfg(any(target_os = "windows", test))]
fn edit_service(
    state: &crate::state::State,
    service: Service,
    restore: bool,
    mut read: impl FnMut() -> Result<Option<Mode>, String>,
    mut write: impl FnMut(Mode) -> Result<(), String>,
) -> Result<Mode, String> {
    let key = format!("service.{}", service.key());
    let current = read()?.ok_or("Служба отсутствует или тип запуска недоступен.")?;
    let saved = state
        .preference(&key)
        .map_err(|error| error.to_string())?
        .as_deref()
        .and_then(Mode::from_arg);
    let target = if restore {
        let target = saved
            .filter(|mode| *mode != Mode::Disabled)
            .ok_or("Исходный режим не записан.")?;
        if current != Mode::Disabled && current != target {
            return Err("Режим службы изменён вне DiskReview. Восстановление остановлено.".into());
        }
        target
    } else {
        if current == Mode::Disabled {
            return Ok(current);
        }
        if saved.is_some_and(|mode| mode != current) {
            return Err("Режим службы изменён вне DiskReview.".into());
        }
        state
            .set_preference(&key, Some(current.arg()))
            .map_err(|error| error.to_string())?;
        Mode::Disabled
    };
    if current != target {
        if read()? != Some(current) {
            return Err("Режим службы изменился. Обновите сведения.".into());
        }
        write(target)?;
    }
    if read()? != Some(target) {
        return Err("Windows не подтвердила выбранный режим.".into());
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
            Some("delayed-auto")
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
}
