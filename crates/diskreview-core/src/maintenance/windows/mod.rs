use super::{Action, Component, Mode, Service, ServiceInfo};
use crate::state::State;
use std::ffi::{OsStr, OsString};
use std::io::{self, Read};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0};
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CreateMutexW, ReleaseMutex, WaitForSingleObject,
};
use winreg::{RegKey, enums::*};

mod msi;
pub(super) use msi::uninstall;
pub(crate) use msi::valid_product;

pub fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
}

pub fn system_dir() -> io::Result<PathBuf> {
    let mut buf = [0u16; 32768];
    let length = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if length == 0 || length >= buf.len() {
        return Err(io::Error::last_os_error());
    }
    Ok(OsString::from_wide(&buf[..length]).into())
}

pub fn explorer() -> io::Result<PathBuf> {
    let system = system_dir()?;
    Ok(system
        .parent()
        .ok_or_else(|| io::Error::other("папка Windows недоступна"))?
        .join("explorer.exe"))
}

fn system_settings(uri: &str) -> Result<String, String> {
    Command::new(explorer().map_err(|error| error.to_string())?)
        .arg(uri)
        .spawn()
        .map_err(|error| error.to_string())?;
    Ok("Открыты системные настройки Windows.".into())
}

pub fn expand(value: &str) -> String {
    use windows_sys::Win32::System::Environment::ExpandEnvironmentStringsW;
    let input = wide(OsStr::new(value));
    let mut out = [0u16; 32768];
    let n = unsafe { ExpandEnvironmentStringsW(input.as_ptr(), out.as_mut_ptr(), out.len() as u32) }
        as usize;
    if n == 0 || n > out.len() {
        value.into()
    } else {
        String::from_utf16_lossy(&out[..n - 1])
    }
}

pub fn powershell(
    script: &str,
    timeout: Option<Duration>,
    stop: Option<&AtomicBool>,
) -> io::Result<String> {
    let prefix = "[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false);";
    let mut child = Command::new(system_dir()?.join("WindowsPowerShell/v1.0/powershell.exe"))
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &format!("{prefix}{script}"),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()?;
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let read = |pipe: Box<dyn Read + Send>| {
        thread::spawn(move || {
            let mut data = Vec::new();
            pipe.take(4 * 1024 * 1024).read_to_end(&mut data)?;
            Ok::<_, io::Error>(String::from_utf8_lossy(&data).trim().to_owned())
        })
    };
    let stdout = read(Box::new(stdout));
    let stderr = read(Box::new(stderr));
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if timeout.is_some_and(|limit| start.elapsed() >= limit)
            || stop.is_some_and(|stop| stop.load(Ordering::Relaxed))
        {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::other("чтение данных Windows остановлено"));
        }
        thread::sleep(Duration::from_millis(100));
    };
    let out = stdout
        .join()
        .map_err(|_| io::Error::other("ошибка чтения ответа Windows"))??;
    let error = stderr
        .join()
        .map_err(|_| io::Error::other("ошибка чтения ответа Windows"))??;
    if status.success() {
        Ok(out)
    } else {
        Err(io::Error::other(format!(
            "Код {}. {}",
            status.code().unwrap_or(-1),
            error
        )))
    }
}

pub fn services() -> Result<Vec<ServiceInfo>, String> {
    let state = State::open().map_err(|error| error.to_string())?;
    Service::ALL
        .into_iter()
        .map(|service| {
            let saved = state
                .preference(&format!("service.{}", service.key()))
                .map_err(|error| error.to_string())?;
            Ok(ServiceInfo {
                service,
                current: service_mode(service)?,
                saved: saved.as_deref().and_then(Mode::from_arg),
            })
        })
        .collect()
}

fn service_mode(service: Service) -> Result<Option<Mode>, String> {
    let key = RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey(format!(
        r"SYSTEM\CurrentControlSet\Services\{}",
        service.key()
    ));
    let key = match key {
        Ok(key) => key,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    let start: u32 = key.get_value("Start").map_err(|error| error.to_string())?;
    Ok(match start {
        2 if key.get_value::<u32, _>("DelayedAutoStart").unwrap_or(0) != 0 => Some(Mode::Delayed),
        2 => Some(Mode::Automatic),
        3 => Some(Mode::Manual),
        4 => Some(Mode::Disabled),
        _ => None,
    })
}

struct ServiceLock(HANDLE);

impl ServiceLock {
    fn acquire() -> Result<Self, String> {
        let name = wide(OsStr::new(r"Local\DiskReviewServiceEdit"));
        let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error().to_string());
        }
        if !matches!(
            unsafe { WaitForSingleObject(handle, 0) },
            WAIT_OBJECT_0 | WAIT_ABANDONED
        ) {
            unsafe {
                CloseHandle(handle);
            }
            return Err("Другой экземпляр DiskReview меняет режим службы.".into());
        }
        Ok(Self(handle))
    }
}

impl Drop for ServiceLock {
    fn drop(&mut self) {
        unsafe {
            ReleaseMutex(self.0);
            CloseHandle(self.0);
        }
    }
}

fn set_mode(service: Service, mode: Mode) -> Result<(), String> {
    use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows::core::{PCWSTR, w};
    let command = system_dir()
        .map_err(|error| error.to_string())?
        .join("sc.exe");
    let file = wide(command.as_os_str());
    let args = wide(OsStr::new(&format!(
        "config {} start= {}",
        service.key(),
        mode.arg()
    )));
    let mut execute = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(args.as_ptr()),
        nShow: 0,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut execute) }.map_err(|error| error.to_string())?;
    let handle = execute.hProcess.0;
    if handle.is_null() {
        return Err("Windows не вернула результат изменения службы.".into());
    }
    let code = unsafe {
        use windows_sys::Win32::System::Threading::{GetExitCodeProcess, INFINITE};
        let wait = WaitForSingleObject(handle, INFINITE);
        let mut code = u32::MAX;
        let ok = wait == WAIT_OBJECT_0 && GetExitCodeProcess(handle, &mut code) != 0;
        CloseHandle(handle);
        if ok { code } else { u32::MAX }
    };
    if code == 0 {
        Ok(())
    } else {
        Err(format!("Windows отклонила изменение службы (код {code})."))
    }
}

fn remove_component(component: Component) -> Result<String, String> {
    if let Component::OneDrive = component {
        let winget = directories::BaseDirs::new()
            .ok_or("Профиль Windows недоступен.")?
            .data_local_dir()
            .join("Microsoft/WindowsApps/winget.exe");
        if !winget.exists() {
            return Err("WinGet недоступен. Откройте установленные приложения Windows.".into());
        }
        let package = [
            "--id",
            "Microsoft.OneDrive",
            "--exact",
            "--source",
            "winget",
        ];
        let status = Command::new(&winget)
            .arg("uninstall")
            .args(package)
            .arg("--interactive")
            .status()
            .map_err(|error| format!("Не удалось запустить удаление OneDrive. {error}"))?;
        let code = status.code().unwrap_or(-1) as u32;
        let check = if code == 0 {
            Some(
                Command::new(winget)
                    .arg("list")
                    .args(package)
                    .arg("--disable-interactivity")
                    .creation_flags(CREATE_NO_WINDOW)
                    .output()
                    .map_err(|error| {
                        format!("Деинсталлятор завершился. Проверка OneDrive недоступна. {error}")
                    })?
                    .status
                    .code()
                    .unwrap_or(-1) as u32,
            )
        } else {
            None
        };
        return onedrive_result(code, check);
    }
    let id = match component {
        Component::Cortana => "Microsoft.549981C3F5F10",
        Component::Solitaire => "Microsoft.MicrosoftSolitaireCollection",
        Component::OneDrive => unreachable!(),
    };
    let script = format!(
        r#"
        $ErrorActionPreference='Stop'
        $p=@(Get-AppxPackage -Name '{id}' | Where-Object PackageFamilyName -eq '{id}_8wekyb3d8bbwe')
        if(!$p.Count){{ 'absent'; exit 0 }}
        if($p.Count -ne 1 -or $p[0].NonRemovable){{ 'protected'; exit 0 }}
        Remove-AppxPackage -Package $p[0].PackageFullName -ErrorAction Stop
        if(Get-AppxPackage -Name '{id}' | Where-Object PackageFamilyName -eq '{id}_8wekyb3d8bbwe'){{ 'unknown'; exit 0 }}
        'removed'
    "#
    );
    let result = powershell(&script, None, None).map_err(|error| error.to_string())?;
    appx_result(component, result.lines().last().unwrap_or_default())
}

const WINGET_NO_APPLICATIONS_FOUND: u32 = 0x8A150014;

fn onedrive_result(code: u32, check: Option<u32>) -> Result<String, String> {
    match (code, check) {
        (0, Some(WINGET_NO_APPLICATIONS_FOUND)) => Ok("OneDrive удалён.".into()),
        (0, Some(0)) => Err(
            "Деинсталлятор завершился. OneDrive по-прежнему в списке установленных приложений."
                .into(),
        ),
        (0, Some(code)) => Err(format!(
            "Деинсталлятор завершился. Проверка OneDrive вернула код 0x{code:08X}."
        )),
        (0, None) => {
            Err("Деинсталлятор завершился. Подтверждение удаления OneDrive недоступно.".into())
        }
        (WINGET_NO_APPLICATIONS_FOUND, _) => {
            Ok("WinGet не обнаружил установленный OneDrive.".into())
        }
        (0x800704C7 | 0x8A15010C, _) => Err("Удаление OneDrive отменено.".into()),
        (code, _) => Err(format!(
            "Деинсталлятор OneDrive завершился с кодом 0x{code:08X}."
        )),
    }
}

fn appx_result(component: Component, status: &str) -> Result<String, String> {
    match status {
        "removed" => Ok(format!(
            "Приложение {} удалено из текущего профиля.",
            component.label()
        )),
        "absent" => Ok(format!(
            "Приложение {} уже отсутствует в текущем профиле.",
            component.label()
        )),
        "protected" => Err("Пакет защищён Windows или запись неоднозначна.".into()),
        _ => Err("Windows не подтвердила удаление. Проверьте список приложений.".into()),
    }
}

fn system_command(exe: &Path, arg: Option<&str>) -> Result<String, String> {
    Command::new(system_dir().map_err(|error| error.to_string())?.join(exe))
        .args(arg)
        .spawn()
        .map_err(|error| error.to_string())?;
    Ok("Открыт системный инструмент Windows.".into())
}

pub fn perform(
    action: Action,
    stop: &AtomicBool,
    progress: impl FnMut(&str),
) -> Result<String, String> {
    if stop.load(Ordering::Relaxed) {
        return Ok("Операция отменена до запуска.".into());
    }
    match action {
        Action::Service { service, restore } => {
            let _lock = ServiceLock::acquire()?;
            let state = State::open().map_err(|error| error.to_string())?;
            let mode = super::edit_service(
                &state,
                service,
                restore,
                || service_mode(service),
                |mode| set_mode(service, mode),
            )?;
            Ok(format!(
                "{} · {}. Режим действует при следующем запуске службы.",
                service.label(),
                mode.label()
            ))
        }
        Action::Component(component) => remove_component(component),
        Action::Uninstall { product, retry } => uninstall(&product, retry, stop, progress),
        Action::InstalledApps => system_settings("ms-settings:appsfeatures"),
        Action::SystemProtection => {
            system_command(Path::new("SystemPropertiesProtection.exe"), None)
        }
        Action::Storage => system_settings("ms-settings:storagesense"),
        Action::DiskCleanup => system_command(Path::new("cleanmgr.exe"), None),
    }
}

#[cfg(test)]
mod component_tests {
    use super::*;

    #[test]
    fn onedrive_reports_absence_after_uninstall_and_errors_for_unconfirmed_results() {
        assert_eq!(
            onedrive_result(0, Some(WINGET_NO_APPLICATIONS_FOUND)).unwrap(),
            "OneDrive удалён."
        );
        assert!(onedrive_result(0, Some(0)).is_err());
        assert!(onedrive_result(0, Some(1)).is_err());
        assert!(onedrive_result(0, None).is_err());
        assert!(
            onedrive_result(0x800704C7, None)
                .unwrap_err()
                .contains("отменено")
        );
        assert!(
            onedrive_result(WINGET_NO_APPLICATIONS_FOUND, None)
                .unwrap()
                .contains("не обнаружил")
        );
    }

    #[test]
    fn cortana_reports_removed_absent_and_protected() {
        assert!(
            appx_result(Component::Cortana, "removed")
                .unwrap()
                .contains("удалено")
        );
        assert!(
            appx_result(Component::Cortana, "absent")
                .unwrap()
                .contains("отсутствует")
        );
        assert!(appx_result(Component::Cortana, "protected").is_err());
        assert!(appx_result(Component::Cortana, "unknown").is_err());
    }
}
