use crate::{
    platform,
    scan::{self, Candidate},
};
#[cfg(target_os = "linux")]
use std::collections::HashSet;
#[cfg(target_os = "linux")]
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Unverified {
    Missing,
    #[cfg(target_os = "linux")]
    DifferentFile,
}

impl std::fmt::Display for Unverified {
    fn fmt(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        fmt.write_str(crate::i18n::text(match self {
            Self::Missing => {
                "Исходный путь исчез, а запись в корзине не подтверждена. Файл мог быть уничтожен."
            }
            #[cfg(target_os = "linux")]
            Self::DifferentFile => {
                "Объект в корзине не совпадает с исходным файлом. Проверьте оба расположения."
            }
        }))
    }
}

impl std::error::Error for Unverified {}

fn missing_after_transfer(path: &Path, error: io::Error) -> io::Error {
    if matches!(path.symlink_metadata(), Err(error) if error.kind() == io::ErrorKind::NotFound) {
        return io::Error::other(Unverified::Missing);
    }
    error
}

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
        return Err(crate::i18n::text(
            "Корзина для этого диска отключена. Файл не удалён.",
        ));
    }
    if policy.max_bytes.is_some_and(|max| file_size > max) {
        return Err(crate::i18n::text(
            "Файл больше предела корзины. Он не удалён, чтобы система не стёрла его безвозвратно.",
        ));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
pub fn put(candidate: &Candidate) -> io::Result<()> {
    put_with(
        &mut std::process::Command::new("gio"),
        candidate.path(),
        None,
        Some(candidate),
    )
}

#[cfg(target_os = "linux")]
fn put_with(
    command: &mut std::process::Command,
    path: &Path,
    data_home: Option<&Path>,
    candidate: Option<&Candidate>,
) -> io::Result<()> {
    let roots = trash_roots(path, data_home);
    let before = trash_infos(&roots);
    let file = match candidate {
        Some(candidate) => scan::checked_for_recycle(candidate)?,
        None => platform::open_file(path)?,
    };
    let size = file.metadata()?.len();
    let result = command.args(["trash", "--"]).arg(path).output()?;
    if !result.status.success() {
        let message = String::from_utf8_lossy(&result.stderr);
        let message = message.trim();
        return Err(missing_after_transfer(
            path,
            io::Error::other(if message.is_empty() {
                crate::i18n::text("Корзина не приняла файл. Он оставлен на месте.").into()
            } else {
                localized_format!(
                    "Корзина не приняла файл. Он оставлен на месте. {message}",
                    message = message
                )
            }),
        ));
    }
    match newly_trashed(path, &file, size, &roots, &before)? {
        TrashProof::Verified => {}
        TrashProof::Different => return Err(io::Error::other(Unverified::DifferentFile)),
        TrashProof::Missing => {
            return Err(missing_after_transfer(
                path,
                io::Error::other(crate::i18n::text(
                    "Файл не найден в корзине. Удаление без корзины не выполняется.",
                )),
            ));
        }
    }
    if path
        .symlink_metadata()
        .is_ok_and(|meta| meta.is_file() || crate::platform::special(&meta))
    {
        return Err(io::Error::other(crate::i18n::text(
            "Файл остался на месте. Корзина не забрала его.",
        )));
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
                .ok_or(io::Error::other(crate::i18n::text("нет папки")))?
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
#[derive(Debug, PartialEq, Eq)]
enum TrashProof {
    Missing,
    Different,
    Verified,
}

#[cfg(target_os = "linux")]
fn newly_trashed(
    path: &Path,
    original: &fs::File,
    size: u64,
    roots: &[PathBuf],
    before: &HashSet<PathBuf>,
) -> io::Result<TrashProof> {
    use std::os::unix::fs::MetadataExt;
    let original = original.metadata()?;
    let mut proof = TrashProof::Missing;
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
            let directory = root.join("files");
            let trashed = directory.join(base);
            let Ok(file) = platform::checked_directory(&directory)
                .and_then(|()| platform::open_file(&trashed))
            else {
                continue;
            };
            let Ok(meta) = file.metadata() else {
                continue;
            };
            if meta.is_file()
                && !platform::special(&meta)
                && platform::owned(&trashed, &meta)
                && meta.len() == size
                && (meta.dev(), meta.ino()) == (original.dev(), original.ino())
            {
                return Ok(TrashProof::Verified);
            }
            proof = TrashProof::Different;
        }
    }
    Ok(proof)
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

#[cfg(any(test, target_os = "linux"))]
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
pub fn put(candidate: &Candidate) -> io::Result<()> {
    recycle_decision(candidate.size(), read_policy(candidate.path())?).map_err(io::Error::other)?;
    recycle_item(candidate)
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
    use winreg::{HKCU, HKLM, RegKey};

    fn optional_dword(root: &RegKey, path: &str, name: &str) -> io::Result<Option<u32>> {
        let read = root
            .open_subkey(path)
            .and_then(|key| key.get_value::<u32, _>(name));
        match read {
            Ok(value) => Ok(Some(value)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(io::Error::other(localized_format!(
                r"Не удалось прочитать настройку корзины {path}\{name}. {error}",
                path = path,
                name = name,
                error = error
            ))),
        }
    }

    let root = volume_root(path);
    let volume = bitbucket_volume_key(path)?;
    let base = r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket";
    let policy = r"Software\Microsoft\Windows\CurrentVersion\Policies\Explorer";
    let mut nuke = false;
    let mut max_bytes = None;
    for hive in [HKCU, HKLM] {
        for (key, name) in [
            (policy, "NoRecycleFiles"),
            (base, "NukeOnDelete"),
            (&volume, "NukeOnDelete"),
        ] {
            nuke |= optional_dword(hive, key, name)?.is_some_and(|value| value != 0);
        }
        if let Some(value) = optional_dword(hive, &volume, "MaxCapacity")? {
            let bytes = u64::from(value) * 1024 * 1024;
            max_bytes = Some(max_bytes.map_or(bytes, |current: u64| current.min(bytes)));
        }
    }
    if !nuke && max_bytes.is_none() {
        let root_wide: Vec<_> = root.as_os_str().encode_wide().chain([0]).collect();
        let mut total = 0u64;
        unsafe { GetDiskFreeSpaceExW(PCWSTR(root_wide.as_ptr()), None, Some(&mut total), None) }
            .map_err(io::Error::other)?;
        max_bytes = Some(total / 20);
    }
    Ok(RecyclePolicy { nuke, max_bytes })
}

#[cfg(target_os = "windows")]
pub(crate) fn pin_parents(path: &Path) -> io::Result<Vec<std::fs::File>> {
    use std::fs::OpenOptions;
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other(crate::i18n::text("Папка файла недоступна.")))?;
    let mut pinned = Vec::new();
    // Keep every directory in the absolute path open without delete sharing.
    // Open top-down and inspect handles, so parents cannot be exchanged for junctions.
    for dir in parent
        .ancestors()
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .filter(|d| d.has_root())
    {
        let handle = OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES.0)
            .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
            .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0)
            .open(dir)?;
        let meta = handle.metadata()?;
        if !meta.is_dir() || platform::special(&meta) {
            return Err(io::Error::other(crate::i18n::text(
                "Путь содержит перенаправление.",
            )));
        }
        pinned.push(handle);
    }
    Ok(pinned)
}

#[cfg(windows)]
fn recycle_item(candidate: &Candidate) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
    use windows::Win32::UI::Shell::{
        BHID_Transfer, FOLDERID_RecycleBinFolder, IShellItem, ITransferSource, KF_FLAG_DEFAULT,
        SHCreateItemFromParsingName, SHGetKnownFolderItem,
    };
    use windows::core::PCWSTR;

    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { CoUninitialize() }
        }
    }
    let path = candidate.path();
    let _pinned = pin_parents(path)?;
    let name: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .map(|unit| {
            if unit == u16::from(b'/') {
                u16::from(b'\\')
            } else {
                unit
            }
        })
        .chain([0])
        .collect();
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED)
            .ok()
            .map_err(io::Error::other)?;
        let _apartment = Apartment;
        let item: IShellItem =
            SHCreateItemFromParsingName(PCWSTR(name.as_ptr()), None).map_err(io::Error::other)?;
        if !scan::same_location(path, &shell_file_path(&item)?) {
            return Err(io::Error::other(crate::i18n::text(
                "Проводник указал другой исходный путь.",
            )));
        }
        let bin: IShellItem =
            SHGetKnownFolderItem(&FOLDERID_RecycleBinFolder, KF_FLAG_DEFAULT, None)
                .map_err(io::Error::other)?;
        let shell_parent = item.GetParent().map_err(io::Error::other)?;
        let transfer: ITransferSource = shell_parent
            .BindToHandler(None, &BHID_Transfer)
            .map_err(io::Error::other)?;

        // Confirm identity and policy again within the same operation that hands
        // the item to the Recycle Bin. The original handle stays open until proof.
        recycle_decision(candidate.size(), read_policy(path)?).map_err(io::Error::other)?;
        let confirmed = scan::checked_for_recycle(candidate)?;
        let original_id = platform::identity(&confirmed, &confirmed.metadata()?)?;
        // The explicit RecycleItem operation must never fall back to deleting.
        let proof = transfer
            .RecycleItem(&item, &bin, 0)
            .map_err(io::Error::other)
            .and_then(|entry| shell_file_path(&entry))
            .and_then(|destination| {
                verify_windows_entry(path, candidate.size(), original_id, &destination)
            });
        proof.map_err(|error| missing_after_transfer(path, error))?;
        if !matches!(path.symlink_metadata(), Err(error) if error.kind() == io::ErrorKind::NotFound)
        {
            return Err(io::Error::other(crate::i18n::text(
                "Исходный путь остался доступен после переноса.",
            )));
        }
    }
    Ok(())
}

#[cfg(windows)]
fn shell_file_path(item: &windows::Win32::UI::Shell::IShellItem) -> io::Result<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::SIGDN_FILESYSPATH;

    unsafe {
        let display = item
            .GetDisplayName(SIGDN_FILESYSPATH)
            .map_err(io::Error::other)?;
        if display.is_null() {
            return Err(io::Error::other(crate::i18n::text(
                "Проводник не вернул файловый путь.",
            )));
        }
        let path = PathBuf::from(OsString::from_wide(display.as_wide()));
        CoTaskMemFree(Some(display.0.cast()));
        Ok(path)
    }
}

#[cfg(windows)]
fn verify_windows_entry(
    original: &Path,
    size: u64,
    original_id: platform::Identity,
    destination: &Path,
) -> io::Result<()> {
    use std::ffi::OsString;
    use std::io::Read;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};

    let unproven = || {
        io::Error::other(crate::i18n::text(
            "Не подтверждена запись корзины для этого файла.",
        ))
    };
    let recycle_root = volume_root(original).join("$Recycle.Bin");
    let user_bin = destination.parent().ok_or_else(unproven)?;
    if !user_bin
        .parent()
        .is_some_and(|parent| scan::same_location(parent, &recycle_root))
        || !user_bin
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("S-1-"))
    {
        return Err(io::Error::other(crate::i18n::text(
            "Проводник вернул путь вне корзины исходного диска.",
        )));
    }
    for directory in [recycle_root.as_path(), user_bin] {
        let meta = directory.symlink_metadata()?;
        if !meta.is_dir() || platform::special(&meta) {
            return Err(unproven());
        }
    }
    let payload = platform::open_file(destination)?;
    let metadata = payload.metadata()?;
    if !metadata.is_file()
        || platform::special(&metadata)
        || metadata.len() != size
        || platform::identity(&payload, &metadata)? != original_id
    {
        return Err(io::Error::other(crate::i18n::text(
            "Данные корзины не совпали с исходным файлом.",
        )));
    }
    let mut info_name: Vec<_> = destination
        .file_name()
        .ok_or_else(unproven)?
        .encode_wide()
        .collect();
    if info_name.len() <= 2 || info_name[..2] != [u16::from(b'$'), u16::from(b'R')] {
        return Err(io::Error::other(crate::i18n::text(
            "У записи корзины нет парного имени метаданных.",
        )));
    }
    info_name[1] = u16::from(b'I');
    let info_path = user_bin.join(OsString::from_wide(&info_name));
    let info = platform::open_file(&info_path)?;
    let info_meta = info.metadata()?;
    if !info_meta.is_file() || platform::special(&info_meta) || info_meta.len() > 65_600 {
        return Err(unproven());
    }
    let mut bytes = Vec::new();
    info.take(65_601).read_to_end(&mut bytes)?;
    let (recorded_size, recorded_path) = windows_info(&bytes).ok_or_else(unproven)?;
    let recorded_path = PathBuf::from(OsString::from_wide(&recorded_path));
    if recorded_size != size || !scan::same_location(&recorded_path, original) {
        return Err(io::Error::other(crate::i18n::text(
            "Исходный путь или размер в метаданных корзины не совпали.",
        )));
    }
    Ok(())
}

// Windows stores restoration metadata next to the returned $R payload.
// Accept both formats and stop on malformed or unsupported records.
#[cfg(any(windows, test))]
fn windows_info(bytes: &[u8]) -> Option<(u64, Vec<u16>)> {
    let version = u64::from_le_bytes(bytes.get(..8)?.try_into().ok()?);
    let size = u64::from_le_bytes(bytes.get(8..16)?.try_into().ok()?);
    let encoded = match version {
        1 if bytes.len() == 24 + 260 * 2 => bytes.get(24..)?,
        2 => {
            let length = u32::from_le_bytes(bytes.get(24..28)?.try_into().ok()?) as usize;
            if !(2..=32_768).contains(&length) {
                return None;
            }
            let encoded = bytes.get(28..)?;
            if encoded.len() != length * 2 {
                return None;
            }
            encoded
        }
        _ => return None,
    };
    let path: Vec<_> = encoded
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .collect();
    let end = path.iter().position(|&unit| unit == 0)?;
    if end == 0 || path[end..].iter().any(|&unit| unit != 0) {
        return None;
    }
    Some((size, path[..end].to_vec()))
}

#[cfg(all(test, target_os = "windows"))]
pub(crate) fn windows_test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|error| error.into_inner())
}

#[cfg(all(test, target_os = "windows"))]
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
        let temp = crate::platform::test_tempdir();
        let data = temp.path().join("data");
        let path = temp.path().join("cache-sample");
        fs::create_dir(&data).unwrap();
        fs::write(&path, b"original cache fixture").unwrap();
        let mut command = Command::new("gio");
        command.env("XDG_DATA_HOME", &data);
        put_with(&mut command, &path, Some(&data), None).unwrap();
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
        let temp = crate::platform::test_tempdir();
        let path = temp.path().join("cache-sample");
        fs::write(&path, b"keep").unwrap();
        let mut command = Command::new("false");
        assert!(put_with(&mut command, &path, Some(temp.path()), None).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"keep");
    }

    #[test]
    fn a_path_swapped_before_gio_is_never_reported_in_trash() {
        let temp = crate::platform::test_tempdir();
        let data = temp.path().join("data");
        fs::create_dir(&data).unwrap();
        let path = temp.path().join("cache-sample");
        let original = temp.path().join("original");
        fs::write(&path, b"original").unwrap();
        let mut command = Command::new("sh");
        command.args(["-euc", "mv -- \"$ORIGINAL_PATH\" \"$HELD_PATH\"; printf replaced > \"$ORIGINAL_PATH\"; gio \"$@\"", "fixture"])
            .env("XDG_DATA_HOME", &data)
            .env("ORIGINAL_PATH", &path)
            .env("HELD_PATH", &original);
        let error = put_with(&mut command, &path, Some(&data), None).unwrap_err();
        assert_eq!(
            error
                .get_ref()
                .and_then(|error| error.downcast_ref::<Unverified>()),
            Some(&Unverified::DifferentFile),
        );
        assert_eq!(fs::read(&original).unwrap(), b"original");
        assert_eq!(
            fs::read(data.join("Trash/files/cache-sample")).unwrap(),
            b"replaced"
        );
    }

    #[test]
    fn success_requires_a_new_trashinfo_for_this_path() {
        let temp = crate::platform::test_tempdir();
        let data = temp.path().join("data");
        let path = temp.path().join("cache sample");
        fs::create_dir_all(data.join("Trash/files")).unwrap();
        fs::create_dir_all(data.join("Trash/info")).unwrap();
        fs::write(&path, b"payload").unwrap();
        let roots = trash_roots(&path, Some(&data));
        let before = trash_infos(&roots);
        let original = fs::File::open(&path).unwrap();
        assert_eq!(
            newly_trashed(&path, &original, 7, &roots, &before).unwrap(),
            TrashProof::Missing
        );
        fs::write(
            data.join("Trash/info/cache sample.trashinfo"),
            format!(
                "[Trash Info]\nPath={}\n",
                path.display().to_string().replace(' ', "%20")
            ),
        )
        .unwrap();
        fs::rename(&path, data.join("Trash/files/cache sample")).unwrap();
        assert_eq!(
            newly_trashed(&path, &original, 7, &roots, &before).unwrap(),
            TrashProof::Verified
        );
        assert_eq!(
            newly_trashed(&path, &original, 8, &roots, &before).unwrap(),
            TrashProof::Different
        );
    }
}

#[cfg(test)]
mod policy_tests {
    use super::*;

    #[test]
    fn a_missing_source_without_proof_warns_of_possible_destruction() {
        let fixture = tempfile::tempdir().unwrap();
        let path = fixture.path().join("original");
        let inspect = || missing_after_transfer(&path, io::Error::other("fixture"));
        assert_eq!(
            inspect()
                .get_ref()
                .and_then(|error| error.downcast_ref::<Unverified>()),
            Some(&Unverified::Missing)
        );
        std::fs::write(&path, b"untouched").unwrap();
        assert_eq!(inspect().to_string(), "fixture");
    }

    #[test]
    fn accepts_exact_recycle_record_and_rejects_inconsistent_lengths() {
        let path: Vec<_> = r"C:\Users\Example\sample.tmp".encode_utf16().collect();
        let mut record = Vec::new();
        record.extend(2u64.to_le_bytes());
        record.extend(95u64.to_le_bytes());
        record.extend(0u64.to_le_bytes());
        record.extend(((path.len() + 1) as u32).to_le_bytes());
        for unit in path.iter().copied().chain([0]) {
            record.extend(unit.to_le_bytes());
        }
        assert_eq!(windows_info(&record), Some((95, path)));
        record.pop();
        assert!(windows_info(&record).is_none());
    }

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
        let dir =
            crate::platform::test_tempdir_in(directories::BaseDirs::new().unwrap().home_dir());
        let path = dir.path().join("ordinary.tmp");
        fs::write(&path, b"keep").unwrap();

        {
            let _guard = DwordGuard::set(&path, "NukeOnDelete", 1);
            let candidate = scan::personal_snapshot(&path).unwrap().0;
            let error = put(&candidate).unwrap_err();
            assert_eq!(fs::read(&path).unwrap(), b"keep");
            assert!(error.to_string().contains("отключена"), "{error}");
            crate::operations::RemovalMode::PermanentReviewed
                .remove(&candidate)
                .unwrap();
            assert!(!path.exists());
            fs::write(&path, b"keep").unwrap();
        }
        {
            let _enable = DwordGuard::set(&path, "NukeOnDelete", 0);
            let _limit = DwordGuard::set(&path, "MaxCapacity", 0);
            let candidate = scan::personal_snapshot(&path).unwrap().0;
            let error = put(&candidate).unwrap_err();
            assert_eq!(fs::read(&path).unwrap(), b"keep");
            assert!(error.to_string().contains("предела"), "{error}");
        }
    }
}
