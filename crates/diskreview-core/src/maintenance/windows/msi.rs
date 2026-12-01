use super::{Removal, system_dir, wide};
use crate::inventory::MsiProduct;
use crate::platform;
use regex::Regex;
use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs::File;
use std::io::Read;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{FILETIME, HANDLE, HWND, LPARAM, WAIT_OBJECT_0};
use windows_sys::Win32::System::ApplicationInstallationAndServicing::*;
use windows_sys::Win32::System::RestartManager::*;
use windows_sys::Win32::System::Threading::*;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowThreadProcessId, IsWindow, IsWindowVisible, PostMessageW, WM_CLOSE,
};

pub fn valid_product(code: &str, name: &str) -> bool {
    let lower = name.to_lowercase();
    !name.trim().is_empty()
        && !["defender", "защитник", "antimalware", "endpoint protection"]
            .iter()
            .any(|part| lower.contains(part))
        && code
            .strip_prefix('{')
            .and_then(|code| code.strip_suffix('}'))
            .is_some_and(|inner| {
                inner.len() == 36
                    && inner.bytes().enumerate().all(|(index, byte)| {
                        if matches!(index, 8 | 13 | 18 | 23) {
                            byte == b'-'
                        } else {
                            byte.is_ascii_hexdigit()
                        }
                    })
            })
}

fn product_text(code: &str, field: &str) -> (u32, String) {
    let code = wide(OsStr::new(code));
    let field = wide(OsStr::new(field));
    let mut size = 0;
    let status = unsafe {
        MsiGetProductInfoW(
            code.as_ptr(),
            field.as_ptr(),
            std::ptr::null_mut(),
            &mut size,
        )
    };
    if !matches!(status, 0 | 234) {
        return (status, String::new());
    }
    size += 1;
    let mut data = vec![0; size as usize];
    let status =
        unsafe { MsiGetProductInfoW(code.as_ptr(), field.as_ptr(), data.as_mut_ptr(), &mut size) };
    (
        status,
        if status == 0 {
            String::from_utf16_lossy(&data[..size as usize])
        } else {
            String::new()
        },
    )
}

fn registered(product: &MsiProduct) -> bool {
    valid_product(&product.code, &product.name)
        && product_text(&product.code, "ProductName").1.to_lowercase()
            == product.name.to_lowercase()
}

fn uninstall_once(product: &MsiProduct) -> Result<(u32, Option<PathBuf>), String> {
    let dir = tempfile::Builder::new()
        .prefix("diskreview-msi-")
        .tempdir()
        .map_err(|error| error.to_string())?;
    let log = dir.path().join("installer.log");
    let status = Command::new(
        system_dir()
            .map_err(|error| error.to_string())?
            .join("msiexec.exe"),
    )
    .args(["/x", &product.code, "/norestart", "/Lwe"])
    .arg(&log)
    .status()
    .map_err(|error| error.to_string())?
    .code()
    .unwrap_or(-1) as u32;
    let path = if matches!(status, 32 | 33 | 1603) {
        read_log(&log).and_then(|log| locked_path(&log))
    } else {
        None
    };
    Ok((status, path))
}

fn read_log(path: &Path) -> Option<String> {
    let mut data = Vec::new();
    File::open(path)
        .ok()?
        .take(8 * 1024 * 1024)
        .read_to_end(&mut data)
        .ok()?;
    if data.starts_with(&[255, 254]) || data.iter().take(128).any(|&byte| byte == 0) {
        let data = data.strip_prefix(&[255, 254]).unwrap_or(&data);
        let units: Vec<_> = data
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        return Some(String::from_utf16_lossy(&units));
    }
    use windows_sys::Win32::Globalization::{CP_ACP, MultiByteToWideChar};
    let size = unsafe {
        MultiByteToWideChar(
            CP_ACP,
            0,
            data.as_ptr(),
            data.len() as i32,
            std::ptr::null_mut(),
            0,
        )
    };
    if size <= 0 {
        return None;
    }
    let mut units = vec![0; size as usize];
    if unsafe {
        MultiByteToWideChar(
            CP_ACP,
            0,
            data.as_ptr(),
            data.len() as i32,
            units.as_mut_ptr(),
            size,
        )
    } <= 0
    {
        return None;
    }
    Some(String::from_utf16_lossy(&units))
}

fn locked_path(log: &str) -> Option<PathBuf> {
    let record = Regex::new(r"(?m)\b1:\s*1306\s+2:\s*(.+?)(?:\s+3:|\s*$)").unwrap();
    let quoted =
        Regex::new(r#"(?m)\b1306\b[^\r\n]*?['"«]([A-Za-z]:[\\/][^'"»\r\n]+)['"»]"#).unwrap();
    record
        .captures_iter(log)
        .chain(quoted.captures_iter(log))
        .filter_map(|captures| captures.get(1))
        .map(|value| PathBuf::from(value.as_str().trim_matches([' ', '\'', '"', '\r', '\n'])))
        .find(|path| platform::valid_path(path))
}

struct MsiHandle(u32);

impl Drop for MsiHandle {
    fn drop(&mut self) {
        if self.0 != 0 {
            unsafe {
                MsiCloseHandle(self.0);
            }
        }
    }
}

pub(super) fn package_image(product: &MsiProduct) -> bool {
    if !platform::valid_path(&product.image)
        || !product
            .image
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
    {
        return false;
    }
    let local = product_text(&product.code, "LocalPackage").1;
    if local.is_empty() {
        return false;
    }
    let local = wide(OsStr::new(&local));
    let code = wide(OsStr::new(&product.code));
    let query = wide(OsStr::new("SELECT `ComponentId` FROM `Component`"));
    let mut db = MsiHandle(0);
    let mut view = MsiHandle(0);
    if unsafe { MsiOpenDatabaseW(local.as_ptr(), std::ptr::null(), &mut db.0) } != 0
        || unsafe { MsiDatabaseOpenViewW(db.0, query.as_ptr(), &mut view.0) } != 0
        || unsafe { MsiViewExecute(view.0, 0) } != 0
    {
        return false;
    }
    let mut buffer = vec![0; 32768];
    loop {
        let mut record = MsiHandle(0);
        if unsafe { MsiViewFetch(view.0, &mut record.0) } != 0 {
            return false;
        }
        let mut id = [0u16; 64];
        let mut size = id.len() as u32;
        if unsafe { MsiRecordGetStringW(record.0, 1, id.as_mut_ptr(), &mut size) } != 0 || size == 0
        {
            continue;
        }
        let mut size = buffer.len() as u32;
        if unsafe {
            MsiGetComponentPathW(code.as_ptr(), id.as_ptr(), buffer.as_mut_ptr(), &mut size)
        } == INSTALLSTATE_LOCAL
        {
            let path = PathBuf::from(String::from_utf16_lossy(&buffer[..size as usize]));
            if same_path(&path, &product.image) {
                return true;
            }
        }
    }
}

fn same_path(a: &Path, b: &Path) -> bool {
    platform::contains(a, b) && platform::contains(b, a)
}

fn filetime(time: FILETIME) -> u64 {
    (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime)
}

struct RestartSession(u32);

impl Drop for RestartSession {
    fn drop(&mut self) {
        unsafe {
            RmEndSession(self.0);
        }
    }
}

fn lock_owners(resource: &Path) -> HashMap<u32, u64> {
    let mut handle = 0;
    let mut key = [0u16; 33];
    if unsafe { RmStartSession(&mut handle, 0, key.as_mut_ptr()) } != 0 {
        return HashMap::new();
    }
    let session = RestartSession(handle);
    let resource = wide(resource.as_os_str());
    if unsafe {
        RmRegisterResources(
            session.0,
            1,
            [resource.as_ptr()].as_ptr(),
            0,
            std::ptr::null(),
            0,
            std::ptr::null(),
        )
    } != 0
    {
        return HashMap::new();
    }
    let mut records = vec![RM_PROCESS_INFO::default(); 64];
    let mut needed = 0;
    let mut found = records.len() as u32;
    let mut reason = 0;
    if unsafe {
        RmGetList(
            session.0,
            &mut needed,
            &mut found,
            records.as_mut_ptr(),
            &mut reason,
        )
    } != 0
    {
        return HashMap::new();
    }
    records
        .into_iter()
        .take(found as usize)
        .filter(|item| [RmUnknownApp, RmMainWindow, RmOtherWindow].contains(&item.ApplicationType))
        .map(|item| {
            (
                item.Process.dwProcessId,
                filetime(item.Process.ProcessStartTime),
            )
        })
        .collect()
}

fn token_info(process: HANDLE) -> Option<Vec<usize>> {
    use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TokenUser};
    let mut token = std::ptr::null_mut();
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 {
        return None;
    }
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    let mut size = 0;
    unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            std::ptr::null_mut(),
            0,
            &mut size,
        );
    }
    if size == 0 || size > 65536 {
        return None;
    }
    let mut data = vec![0usize; (size as usize).div_ceil(std::mem::size_of::<usize>())];
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            data.as_mut_ptr().cast(),
            size,
            &mut size,
        )
    } == 0
    {
        return None;
    }
    Some(data)
}

fn process_matches(process: HANDLE, started: u64, image: &Path, own_token: &[usize]) -> bool {
    use windows_sys::Win32::Security::{EqualSid, TOKEN_USER};
    let mut creation = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    if unsafe { GetProcessTimes(process, &mut creation, &mut exit, &mut kernel, &mut user) } == 0
        || filetime(creation) != started
    {
        return false;
    }
    let mut path = vec![0u16; 32768];
    let mut size = path.len() as u32;
    if unsafe { QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut size) } == 0
        || !same_path(
            &PathBuf::from(String::from_utf16_lossy(&path[..size as usize])),
            image,
        )
    {
        return false;
    }
    let Some(token) = token_info(process) else {
        return false;
    };
    unsafe {
        let theirs = &*token.as_ptr().cast::<TOKEN_USER>();
        let ours = &*own_token.as_ptr().cast::<TOKEN_USER>();
        EqualSid(theirs.User.Sid, ours.User.Sid) != 0
    }
}

unsafe extern "system" fn collect_window(window: HWND, state: LPARAM) -> i32 {
    if unsafe { IsWindowVisible(window) } != 0 {
        let mut pid = 0;
        unsafe {
            GetWindowThreadProcessId(window, &mut pid);
        }
        let handles = unsafe { &mut *(state as *mut Vec<(HWND, u32)>) };
        handles.push((window, pid));
    }
    1
}

fn close_verified_windows(product: &MsiProduct, resource: &Path, stop: &AtomicBool) -> bool {
    if !package_image(product) {
        return false;
    }
    let owners = lock_owners(resource);
    if owners.is_empty() {
        return false;
    }
    let Some(token) = token_info(unsafe { GetCurrentProcess() }) else {
        return false;
    };
    let mut windows = Vec::<(HWND, u32)>::new();
    if unsafe {
        EnumWindows(
            Some(collect_window),
            (&mut windows as *mut Vec<(HWND, u32)>) as LPARAM,
        )
    } == 0
    {
        return false;
    }
    let mut processes = HashMap::new();
    for (window, pid) in windows {
        let Some(&started) = owners.get(&pid) else {
            continue;
        };
        if pid == std::process::id() || stop.load(Ordering::Relaxed) {
            continue;
        }
        let handle =
            unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | 0x0010_0000, 0, pid) };
        if handle.is_null() {
            continue;
        }
        let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
        if !process_matches(handle.as_raw_handle(), started, &product.image, &token) {
            continue;
        }
        let mut current = 0;
        if unsafe { IsWindow(window) } == 0 {
            continue;
        }
        unsafe {
            GetWindowThreadProcessId(window, &mut current);
        }
        if current == pid && unsafe { PostMessageW(window, WM_CLOSE, 0, 0) } != 0 {
            processes.entry(pid).or_insert(handle);
        }
    }
    if processes.is_empty() {
        return false;
    }
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(25) && !stop.load(Ordering::Relaxed) {
        if processes.values().all(
            |handle| unsafe { WaitForSingleObject(handle.as_raw_handle(), 0) } == WAIT_OBJECT_0,
        ) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    false
}

pub(super) fn uninstall(
    product: &MsiProduct,
    retry: bool,
    stop: &AtomicBool,
    mut progress: impl FnMut(&str),
) -> Result<Removal, String> {
    if !registered(product) {
        return Err("Не удалось подтвердить выбранную запись Windows Installer.".into());
    }
    if stop.load(Ordering::Relaxed) {
        return Ok(Removal::unconfirmed("Удаление отменено до запуска."));
    }
    let (mut status, locked) = uninstall_once(product)?;
    if retry
        && !stop.load(Ordering::Relaxed)
        && let Some(path) = locked
        && registered(product)
    {
        progress("Подтверждаем владельца блокировки и запрашиваем закрытие окна приложения…");
        if !close_verified_windows(product, &path, stop) {
            return Err(
                "Закрытие программы не подтверждено. Сохраните документы и закройте её вручную."
                    .into(),
            );
        }
        if stop.load(Ordering::Relaxed) {
            return Ok(Removal::unconfirmed(
                "Программа закрыта. Повтор удаления отменён.",
            ));
        }
        if !registered(product) {
            return Err("Запись установки изменилась. Обновите список.".into());
        }
        progress("Программа закрыта. Запускаем один повтор удаления.");
        status = uninstall_once(product)?.0;
    }
    match status {
        0 if product_text(&product.code, "ProductName").0 == 1605 => Ok(Removal::verified(
            format!("Удаление {} подтверждено Windows Installer.", product.name),
        )),
        0 => Ok(Removal::unconfirmed(
            "Установщик завершился. Исчезновение записи установки ещё не подтверждено.",
        )),
        1602 => Ok(Removal::unconfirmed(
            "Удаление отменено в Windows Installer.",
        )),
        1618 => Err("Windows Installer занят другой операцией.".into()),
        1641 | 3010 => Ok(Removal::unconfirmed(
            "Windows Installer завершил операцию. Windows требует перезагрузку.",
        )),
        code => Err(format!("Windows Installer завершился с кодом {code}.")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_msi_guids_and_named_1306_files_are_accepted() {
        assert!(valid_product(
            "{FAAA0000-0000-0000-0000-000000000001}",
            "Издатель"
        ));
        assert!(!valid_product("{AAAA}", "Издатель"));
        assert!(!valid_product(
            "{FAAA0000-0000-0000-0000-000000000001}",
            "Windows Defender"
        ));
        assert_eq!(
            locked_path("MSI Note: 1: 1306 2: C:\\Apps\\Editor.exe 3: 32"),
            Some(PathBuf::from(r"C:\Apps\Editor.exe"))
        );
        assert!(locked_path("MSI error 1603 while uninstalling").is_none());
    }
}
