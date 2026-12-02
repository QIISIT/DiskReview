use super::{Action, Failure, Mode, Outcome, Service, ServiceList};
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

mod components;
mod leftovers;
mod management;
mod msi;
mod service_list;
pub mod update_leftovers;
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
        .ok_or_else(|| io::Error::other(crate::i18n::text("папка Windows недоступна")))?
        .join("explorer.exe"))
}

fn system_settings(uri: &str) -> Result<String, String> {
    Command::new(explorer().map_err(|error| error.to_string())?)
        .arg(uri)
        .spawn()
        .map_err(|error| error.to_string())?;
    Ok(crate::i18n::text("Открыты системные настройки Windows.").into())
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
            return Err(io::Error::other(crate::i18n::text(
                "чтение данных Windows остановлено",
            )));
        }
        thread::sleep(Duration::from_millis(100));
    };
    let out = stdout
        .join()
        .map_err(|_| io::Error::other(crate::i18n::text("ошибка чтения ответа Windows")))??;
    let error = stderr
        .join()
        .map_err(|_| io::Error::other(crate::i18n::text("ошибка чтения ответа Windows")))??;
    if status.success() {
        Ok(out)
    } else {
        Err(io::Error::other(localized_format!(
            "Код {}. {}",
            status.code().unwrap_or(-1),
            error
        )))
    }
}

pub fn services() -> Result<ServiceList, String> {
    service_list::read()
}

fn device_push_available() -> bool {
    service_mode(Service::DiagTrack.key()).ok().flatten() == Some(Mode::Disabled)
}

fn service_mode(name: &str) -> Result<Option<Mode>, String> {
    let key = RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey(format!(r"SYSTEM\CurrentControlSet\Services\{}", name));
    let key = match key {
        Ok(key) => key,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    let start: u32 = key.get_value("Start").map_err(|error| error.to_string())?;
    Ok(match start {
        2 => match key.get_value::<u32, _>("DelayedAutoStart") {
            Ok(0) => Some(Mode::Automatic),
            Ok(_) => Some(Mode::Delayed),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Some(Mode::Automatic),
            Err(error) => return Err(error.to_string()),
        },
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
            return Err(
                crate::i18n::text("Другой экземпляр DiskReview меняет режим службы.").into(),
            );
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

const RESTORE_POINT_CANCELLED: u32 = 0x4452_5201;

fn restore_point_script() -> String {
    let english = if crate::i18n::english() {
        "$true"
    } else {
        "$false"
    };
    format!(
        "$ErrorActionPreference = 'Stop'\n$diskReviewEnglish = {english}\n{}\n",
        include_str!("scripts/restore-point.ps1")
    )
}

fn restore_point_cancelled() -> &'static str {
    crate::i18n::text("Системное изменение отменено после проверки точки восстановления.")
}

/// Used by the already elevated registry worker before it opens an HKLM write transaction.
pub(crate) fn before_machine_change() -> Result<(), String> {
    let script = restore_point_script()
        + "if (Confirm-DiskReviewRestorePoint) { 'allowed' } else { 'declined' }";
    match powershell(&script, None, None)
        .map_err(|error| error.to_string())?
        .as_str()
    {
        "allowed" => Ok(()),
        "declined" => Err(restore_point_cancelled().into()),
        _ => Err(
            crate::i18n::text("Windows не подтвердила продолжение системного изменения.").into(),
        ),
    }
}

fn run_after_restore_point(operation: &str) -> Result<u32, String> {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let script = restore_point_script()
        + &format!("if (!(Confirm-DiskReviewRestorePoint)) {{ exit {RESTORE_POINT_CANCELLED} }}\n")
        + operation;
    let bytes: Vec<_> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let arguments = format!(
        "-NoProfile -NonInteractive -EncodedCommand {}",
        STANDARD.encode(bytes)
    );
    let powershell = system_dir()
        .map_err(|error| error.to_string())?
        .join(r"WindowsPowerShell\v1.0\powershell.exe");
    let code = run_elevated(&powershell, OsStr::new(&arguments))?;
    if code == RESTORE_POINT_CANCELLED {
        Err(restore_point_cancelled().into())
    } else {
        Ok(code)
    }
}

fn set_mode(service: Service, mode: Mode) -> Result<(), String> {
    // Service key and mode are fixed enum values, never shell input.
    let args = format!(
        "& (Join-Path ([Environment]::SystemDirectory) 'sc.exe') config {} start= {}\nexit $LASTEXITCODE",
        service.key(),
        mode.arg()
    );
    let code = run_after_restore_point(&args)?;
    if code == 0 {
        Ok(())
    } else {
        Err(localized_format!(
            "Windows отклонила изменение службы (код {code}).",
            code = code
        ))
    }
}

pub(crate) fn run_elevated(command: &Path, args: &OsStr) -> Result<u32, String> {
    use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows::core::{PCWSTR, w};

    let file = wide(command.as_os_str());
    let args = wide(args);
    let directory = command.parent().ok_or(crate::i18n::text(
        "Папка системного инструмента недоступна.",
    ))?;
    let directory = wide(directory.as_os_str());
    let mut execute = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(args.as_ptr()),
        lpDirectory: PCWSTR(directory.as_ptr()),
        nShow: 0,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut execute) }.map_err(|error| {
        if error.code().0 as u32 == 0x800704c7 {
            crate::i18n::text("Запрос прав администратора отменён.").into()
        } else {
            error.to_string()
        }
    })?;
    let handle = execute.hProcess.0;
    if handle.is_null() {
        return Err(crate::i18n::text("Windows не вернула результат запуска.").into());
    }
    let code = unsafe {
        use windows_sys::Win32::System::Threading::{GetExitCodeProcess, INFINITE};
        let wait = WaitForSingleObject(handle, INFINITE);
        let mut code = u32::MAX;
        let ok = wait == WAIT_OBJECT_0 && GetExitCodeProcess(handle, &mut code) != 0;
        CloseHandle(handle);
        if ok { code } else { u32::MAX }
    };
    Ok(code)
}

fn system_command(exe: &Path, arg: Option<&str>) -> Result<String, String> {
    Command::new(system_dir().map_err(|error| error.to_string())?.join(exe))
        .args(arg)
        .spawn()
        .map_err(|error| error.to_string())?;
    Ok(crate::i18n::text("Открыт системный инструмент Windows.").into())
}

#[derive(Debug)]
pub(super) struct Removal {
    message: String,
    verified: bool,
}

impl Removal {
    fn verified(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            verified: true,
        }
    }

    fn unconfirmed(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            verified: false,
        }
    }

    fn review(self, plan: leftovers::ReviewPlan) -> Outcome {
        Outcome {
            message: self.message,
            leftovers: self.verified.then(|| plan.collect()),
        }
    }
}

pub(super) fn open_leftover_folder(path: &Path) -> io::Result<()> {
    leftovers::open_folder(path)
}

pub fn perform(
    action: Action,
    stop: &AtomicBool,
    progress: impl FnMut(&str),
) -> Result<Outcome, Failure> {
    if stop.load(Ordering::Relaxed) {
        return Ok(Outcome {
            message: crate::i18n::text("Операция отменена до запуска.").into(),
            leftovers: None,
        });
    }
    let result = match action {
        Action::Service { service, restore } => {
            let _lock = ServiceLock::acquire()?;
            if !restore && service == Service::DevicePush && !device_push_available() {
                return Err(
                    crate::i18n::text("Сначала подтвердите отключение DiagTrack.")
                        .to_owned()
                        .into(),
                );
            }
            let state = State::open().map_err(|error| error.to_string())?;
            let mode = super::edit_service(
                &state,
                service,
                restore,
                || service_mode(service.key()),
                |mode| set_mode(service, mode),
            )?;
            Ok(localized_format!(
                "{} · {}. Режим действует при следующем запуске службы.",
                service.key(),
                mode.label()
            ))
        }
        Action::Component {
            component,
            elevated,
        } => {
            let plan = leftovers::ReviewPlan::component(component);
            return components::remove(component, elevated).map(|result| result.review(plan));
        }
        Action::Uninstall { product, retry } => {
            let plan = leftovers::ReviewPlan::msi(&product);
            let result = msi::uninstall(&product, retry, stop, progress)?;
            return Ok(result.review(plan));
        }
        Action::InstalledApps => system_settings("ms-settings:appsfeatures"),
        Action::SystemProtection => {
            system_command(Path::new("SystemPropertiesProtection.exe"), None)
        }
        Action::Storage => system_settings("ms-settings:storagesense"),
        Action::DiskCleanup => system_command(Path::new("cleanmgr.exe"), None),
    };
    result
        .map(|message| Outcome {
            message,
            leftovers: None,
        })
        .map_err(Failure::from)
}
