use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Whether the recycle bin would keep a file or destroy it.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RecyclePolicy {
    pub nuke: bool,
    pub max_bytes: Option<u64>,
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn recycle_decision(file_size: u64, policy: RecyclePolicy) -> Result<(), &'static str> {
    if policy.nuke {
        return Err("Корзина для этого диска отключена. Файл не удалён.");
    }
    if policy.max_bytes.is_some_and(|max| file_size > max) {
        return Err(
            "Файл больше предела корзины. Он не удалён, чтобы система не стёрла его безвозвратно.",
        );
    }
    Ok(())
}

#[cfg(target_os = "linux")]
pub fn put(path: &Path) -> io::Result<()> {
    put_with(&mut std::process::Command::new("gio"), path, None)
}

#[cfg(target_os = "linux")]
fn put_with(
    command: &mut std::process::Command,
    path: &Path,
    data_home: Option<&Path>,
) -> io::Result<()> {
    let roots = trash_roots(path, data_home);
    let before = trash_infos(&roots);
    let result = command.args(["trash", "--"]).arg(path).output()?;
    if !result.status.success() {
        let message = String::from_utf8_lossy(&result.stderr);
        let message = message.trim();
        return Err(io::Error::other(if message.is_empty() {
            "Корзина не приняла файл. Он оставлен на месте.".into()
        } else {
            format!("Корзина не приняла файл. Он оставлен на месте. {message}")
        }));
    }
    if !newly_trashed(path, &roots, &before) {
        return Err(io::Error::other(
            "Файл не найден в корзине. Удаление без корзины не выполняется.",
        ));
    }
    if path
        .symlink_metadata()
        .is_ok_and(|meta| meta.is_file() || crate::platform::special(&meta))
    {
        return Err(io::Error::other(
            "Файл остался на месте. Корзина не забрала его.",
        ));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn trash_roots(path: &Path, data_home: Option<&Path>) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    let data = data_home.map(PathBuf::from).unwrap_or_else(data_home_dir);
    roots.push(data.join("Trash"));
    if let Some(mount) = foreign_mount(path) {
        let uid = unsafe { libc::geteuid() };
        roots.push(mount.join(format!(".Trash-{uid}")));
        roots.push(mount.join(".Trash").join(uid.to_string()));
    }
    roots
}

#[cfg(target_os = "linux")]
fn data_home_dir() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| directories::BaseDirs::new().map(|base| base.home_dir().join(".local/share")))
        .unwrap_or_else(|| PathBuf::from(".local/share"))
}

#[cfg(target_os = "linux")]
fn foreign_mount(path: &Path) -> Option<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let file_dev = fs::metadata(path)
        .or_else(|_| {
            path.parent()
                .ok_or(io::Error::other("нет папки"))?
                .metadata()
        })
        .ok()?
        .dev();
    let home = directories::BaseDirs::new()?;
    if fs::metadata(home.home_dir()).is_ok_and(|meta| meta.dev() == file_dev) {
        return None;
    }
    let mut mount = path.parent()?.to_path_buf();
    while let Some(parent) = mount.parent() {
        if fs::metadata(parent).is_ok_and(|meta| meta.dev() != file_dev) {
            break;
        }
        if parent.as_os_str().is_empty() {
            break;
        }
        mount = parent.to_path_buf();
    }
    Some(mount)
}

#[cfg(target_os = "linux")]
fn trash_infos(roots: &[PathBuf]) -> HashSet<PathBuf> {
    let mut found = HashSet::new();
    for root in roots {
        let Ok(entries) = fs::read_dir(root.join("info")) else {
            continue;
        };
        for entry in entries.take(8192).flatten() {
            if entry
                .path()
                .extension()
                .is_some_and(|ext| ext == "trashinfo")
            {
                found.insert(entry.path());
            }
        }
    }
    found
}

#[cfg(target_os = "linux")]
fn newly_trashed(path: &Path, roots: &[PathBuf], before: &HashSet<PathBuf>) -> bool {
    let wanted = std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str());
    for root in roots {
        let Ok(entries) = fs::read_dir(root.join("info")) else {
            continue;
        };
        for entry in entries.take(8192).flatten() {
            let info = entry.path();
            if before.contains(&info) || info.extension().is_none_or(|ext| ext != "trashinfo") {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(&info) else {
                continue;
            };
            if !meta.is_file() || crate::platform::special(&meta) || meta.len() > 65_536 {
                continue;
            }
            let Ok(text) = fs::read_to_string(&info) else {
                continue;
            };
            if trashinfo_path(&text).as_deref() != Some(wanted) {
                continue;
            }
            let Some(name) = info.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            let Some(base) = name.strip_suffix(".trashinfo") else {
                continue;
            };
            let trashed = root.join("files").join(base);
            if fs::symlink_metadata(&trashed)
                .is_ok_and(|meta| meta.is_file() && !crate::platform::special(&meta))
            {
                return true;
            }
        }
    }
    false
}

#[cfg(target_os = "linux")]
fn trashinfo_path(text: &str) -> Option<Vec<u8>> {
    let line = text.lines().find_map(|line| {
        let line = line.trim();
        line.strip_prefix("Path=")
            .or_else(|| line.strip_prefix("Path ="))
    })?;
    Some(percent_decode(line.trim()))
}

fn percent_decode(input: &str) -> Vec<u8> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let Ok(value) = u8::from_str_radix(
                std::str::from_utf8(&bytes[index + 1..index + 3]).unwrap_or(""),
                16,
            )
        {
            out.push(value);
            index += 3;
            continue;
        }
        out.push(bytes[index]);
        index += 1;
    }
    out
}

#[cfg(target_os = "windows")]
pub fn put(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() || crate::platform::special(&meta) {
        return Err(io::Error::other(
            "В корзину можно отправить только обычный файл.",
        ));
    }
    recycle_decision(meta.len(), read_policy(path)?).map_err(io::Error::other)?;
    let volume = volume_root(path);
    let before = bin_counts(&volume)?;
    recycle_item(path)?;
    if path.symlink_metadata().is_ok() {
        return Err(io::Error::other(
            "Файл остался на месте. Корзина не забрала его.",
        ));
    }
    let (items, _) = bin_counts(&volume)?;
    if items <= before.0 {
        return Err(io::Error::other(
            "Windows не поместила файл в корзину. Если файл исчез, проверьте его вручную.",
        ));
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn bitbucket_volume_key(path: &Path) -> io::Result<String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::GetVolumeNameForVolumeMountPointW;
    use windows::core::PCWSTR;

    let root = volume_root(path);
    let root_wide: Vec<u16> = root.as_os_str().encode_wide().chain([0]).collect();
    let mut volume = [0u16; 64];
    unsafe { GetVolumeNameForVolumeMountPointW(PCWSTR(root_wide.as_ptr()), &mut volume) }
        .map_err(io::Error::other)?;
    let end = volume
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(volume.len());
    let volume = String::from_utf16_lossy(&volume[..end]);
    let guid = volume.trim_start_matches(r"\\?\Volume").trim_matches('\\');
    Ok(format!(
        r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\{guid}"
    ))
}

#[cfg(target_os = "windows")]
fn volume_root(path: &Path) -> PathBuf {
    path.ancestors()
        .last()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from(r"C:\"))
}

#[cfg(target_os = "windows")]
fn read_policy(path: &Path) -> io::Result<RecyclePolicy> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    use windows::core::PCWSTR;
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;

    let root = volume_root(path);
    let root_wide: Vec<u16> = root.as_os_str().encode_wide().chain([0]).collect();
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let base = r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket";
    let volume_key = hkcu
        .open_subkey(bitbucket_volume_key(path).map_err(io::Error::other)?)
        .ok();
    let global = hkcu.open_subkey(base).ok();
    if volume_key.is_none() && global.is_none() {
        return Err(io::Error::other(
            "Не удалось прочитать настройки корзины. Файл не удалён.",
        ));
    }
    let dword = |key: &RegKey, name: &str| key.get_value::<u32, _>(name).ok();
    let nuke = volume_key
        .as_ref()
        .and_then(|key| dword(key, "NukeOnDelete"))
        .or_else(|| global.as_ref().and_then(|key| dword(key, "NukeOnDelete")))
        .unwrap_or(0)
        != 0;
    let max_bytes = if let Some(megabytes) = volume_key
        .as_ref()
        .and_then(|key| dword(key, "MaxCapacity"))
    {
        Some(u64::from(megabytes).saturating_mul(1024 * 1024))
    } else {
        let mut total = 0u64;
        unsafe {
            GetDiskFreeSpaceExW(
                PCWSTR(root_wide.as_ptr()),
                None,
                Some(std::ptr::addr_of_mut!(total)),
                None,
            )
            .map_err(io::Error::other)?;
        }
        Some(total / 20)
    };
    Ok(RecyclePolicy { nuke, max_bytes })
}

#[cfg(target_os = "windows")]
fn recycle_item(path: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Component, Prefix};
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
        CoUninitialize,
    };
    use windows::Win32::UI::Shell::{
        FOF_ALLOWUNDO, FOF_NO_UI, FOF_WANTNUKEWARNING, FOFX_RECYCLEONDELETE, FileOperation,
        IFileOperation, IShellItem, SHCreateItemFromParsingName,
    };
    use windows::core::PCWSTR;

    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { CoUninitialize() }
        }
    }
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED)
            .ok()
            .map_err(io::Error::other)?;
        let _apartment = Apartment;
        // Rust file APIs accept both separators in ordinary drive paths. The
        // Shell parser rejects the mixed paths produced by cache discovery.
        let normalize = matches!(
            path.components().next(),
            Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_))
        );
        let name: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .map(|unit| {
                if normalize && unit == u16::from(b'/') {
                    u16::from(b'\\')
                } else {
                    unit
                }
            })
            .chain([0])
            .collect();
        let item: IShellItem =
            SHCreateItemFromParsingName(PCWSTR(name.as_ptr()), None).map_err(io::Error::other)?;
        let operation: IFileOperation =
            CoCreateInstance(&FileOperation, None, CLSCTX_INPROC_SERVER)
                .map_err(io::Error::other)?;
        operation
            .SetOperationFlags(
                FOFX_RECYCLEONDELETE | FOF_ALLOWUNDO | FOF_WANTNUKEWARNING | FOF_NO_UI,
            )
            .map_err(io::Error::other)?;
        operation
            .DeleteItem(&item, None)
            .map_err(io::Error::other)?;
        operation.PerformOperations().map_err(io::Error::other)?;
        if operation
            .GetAnyOperationsAborted()
            .map_err(io::Error::other)?
            .as_bool()
        {
            return Err(io::Error::other("Windows не приняла объект в корзину"));
        }
    }
    Ok(())
}

#[cfg(all(test, target_os = "windows"))]
pub(crate) fn windows_test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|error| error.into_inner())
}

#[cfg(target_os = "windows")]
pub(crate) fn bin_counts(root: &Path) -> io::Result<(i64, i64)> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::UI::Shell::{SHQUERYRBINFO, SHQueryRecycleBinW};
    use windows::core::PCWSTR;

    let name: Vec<_> = root.as_os_str().encode_wide().chain([0]).collect();
    let mut info = SHQUERYRBINFO {
        cbSize: std::mem::size_of::<SHQUERYRBINFO>() as u32,
        ..Default::default()
    };
    unsafe { SHQueryRecycleBinW(PCWSTR(name.as_ptr()), &mut info) }.map_err(io::Error::other)?;
    Ok((info.i64NumItems, info.i64Size))
}

pub fn open() -> io::Result<()> {
    #[cfg(target_os = "linux")]
    let result = std::process::Command::new("gio")
        .args(["open", "trash:///"])
        .output()?;
    #[cfg(target_os = "windows")]
    let result = std::process::Command::new(crate::maintenance::windows::explorer()?)
        .arg("shell:RecycleBinFolder")
        .spawn()?;
    #[cfg(target_os = "linux")]
    if !result.status.success() {
        return Err(io::Error::other(
            String::from_utf8_lossy(&result.stderr).trim().to_owned(),
        ));
    }
    #[cfg(target_os = "windows")]
    drop(result);
    Ok(())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::fs;
    use std::process::Command;

    #[test]
    fn gio_moves_fixture_and_restores_with_desktop_backend() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        let path = temp.path().join("cache-sample");
        fs::create_dir(&data).unwrap();
        fs::write(&path, b"original cache fixture").unwrap();
        let mut command = Command::new("gio");
        command.env("XDG_DATA_HOME", &data);
        put_with(&mut command, &path, Some(&data)).unwrap();
        let info = data.join("Trash/info/cache-sample.trashinfo");
        let recorded = fs::read_to_string(&info).unwrap();
        assert_eq!(
            trashinfo_path(&recorded).as_deref(),
            Some(std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str()))
        );
        let trashed = data.join("Trash/files/cache-sample");
        assert_eq!(fs::read(&trashed).unwrap(), b"original cache fixture");
        assert!(!path.exists());

        if std::env::var_os("DISKREVIEW_TEST_GVFS").is_none() {
            return;
        }

        fs::write(&path, b"existing replacement").unwrap();
        let restore = || {
            Command::new("dbus-run-session")
                .env("XDG_DATA_HOME", &data)
                .args(["--", "gio", "trash", "--restore", "trash:///cache-sample"])
                .output()
                .unwrap()
        };
        assert!(!restore().status.success());
        assert_eq!(fs::read(&path).unwrap(), b"existing replacement");
        assert!(trashed.exists());
        fs::remove_file(&path).unwrap();
        let result = restore();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(fs::read(&path).unwrap(), b"original cache fixture");
    }

    #[test]
    fn a_failed_trash_command_leaves_the_file_in_place() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("cache-sample");
        fs::write(&path, b"keep").unwrap();
        let mut command = Command::new("false");
        assert!(put_with(&mut command, &path, Some(temp.path())).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"keep");
    }

    #[test]
    fn success_requires_a_new_trashinfo_for_this_path() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        let path = temp.path().join("cache sample");
        fs::create_dir_all(data.join("Trash/files")).unwrap();
        fs::create_dir_all(data.join("Trash/info")).unwrap();
        fs::write(&path, b"payload").unwrap();
        let roots = trash_roots(&path, Some(&data));
        let before = trash_infos(&roots);
        assert!(!newly_trashed(&path, &roots, &before));
        fs::write(data.join("Trash/files/cache sample"), b"payload").unwrap();
        fs::write(
            data.join("Trash/info/cache sample.trashinfo"),
            format!(
                "[Trash Info]\nPath={}\n",
                path.display().to_string().replace(' ', "%20")
            ),
        )
        .unwrap();
        assert!(newly_trashed(&path, &roots, &before));
        fs::remove_file(&path).unwrap();
        assert!(newly_trashed(&path, &roots, &before));
    }
}

#[cfg(test)]
mod policy_tests {
    use super::*;

    #[test]
    fn refuses_a_disabled_bin_and_an_oversized_file_without_deleting() {
        let disabled = RecyclePolicy {
            nuke: true,
            max_bytes: Some(1024),
        };
        assert!(
            recycle_decision(1, disabled)
                .unwrap_err()
                .contains("отключена")
        );
        let limited = RecyclePolicy {
            nuke: false,
            max_bytes: Some(1024),
        };
        assert!(
            recycle_decision(1025, limited)
                .unwrap_err()
                .contains("предела")
        );
        assert!(recycle_decision(1024, limited).is_ok());
        assert!(
            recycle_decision(
                50,
                RecyclePolicy {
                    nuke: false,
                    max_bytes: None
                }
            )
            .is_ok()
        );
    }

    #[test]
    fn percent_decoding_keeps_plain_bytes_and_escapes() {
        assert_eq!(percent_decode("a%20b%2f"), b"a b/");
        assert_eq!(percent_decode("%zz"), b"%zz");
    }
}

#[cfg(all(test, target_os = "windows"))]
mod windows_policy {
    use super::*;
    use std::fs;
    use winreg::RegKey;
    use winreg::enums::{HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, RegDisposition};

    struct DwordGuard {
        path: String,
        name: &'static str,
        previous: Option<u32>,
        delete_key: bool,
    }

    impl DwordGuard {
        fn set(sample: &Path, name: &'static str, value: u32) -> Self {
            let path = bitbucket_volume_key(sample).unwrap();
            let hkcu = RegKey::predef(HKEY_CURRENT_USER);
            let (key, disposition) = hkcu.create_subkey(&path).unwrap();
            let previous = key.get_value(name).ok();
            key.set_value(name, &value).unwrap();
            Self {
                path,
                name,
                previous,
                delete_key: disposition == RegDisposition::REG_CREATED_NEW_KEY,
            }
        }
    }

    impl Drop for DwordGuard {
        fn drop(&mut self) {
            let hkcu = RegKey::predef(HKEY_CURRENT_USER);
            if self.delete_key {
                let _ = hkcu.delete_subkey_all(&self.path);
                return;
            }
            if let Ok(key) = hkcu.open_subkey_with_flags(&self.path, KEY_READ | KEY_SET_VALUE) {
                if let Some(value) = self.previous {
                    let _ = key.set_value(self.name, &value);
                } else {
                    let _ = key.delete_value(self.name);
                }
            }
        }
    }

    #[test]
    fn registry_nuke_and_zero_capacity_keep_the_file() {
        let _lock = windows_test_lock();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ordinary.tmp");
        fs::write(&path, b"keep").unwrap();

        {
            let _guard = DwordGuard::set(&path, "NukeOnDelete", 1);
            let error = put(&path).unwrap_err();
            assert_eq!(fs::read(&path).unwrap(), b"keep");
            assert!(error.to_string().contains("отключена"), "{error}");
        }
        {
            let _enable = DwordGuard::set(&path, "NukeOnDelete", 0);
            let _limit = DwordGuard::set(&path, "MaxCapacity", 0);
            let error = put(&path).unwrap_err();
            assert_eq!(fs::read(&path).unwrap(), b"keep");
            assert!(error.to_string().contains("предела"), "{error}");
        }
    }
}
