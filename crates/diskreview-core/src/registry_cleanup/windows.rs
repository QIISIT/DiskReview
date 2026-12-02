#[path = "machine.rs"]
mod machine;
#[path = "references.rs"]
mod references;
pub use machine::machine_action;
#[path = "uninstall.rs"]
mod uninstall;

use super::{RegistryCleanup, RegistryEntry, RegistryRestore};
use crate::{platform, state::State};
use directories::BaseDirs;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::io::{self, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf, Prefix};
use std::{fs, ptr};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{
    FOLDERID_ProgramFiles, FOLDERID_ProgramFilesX86, KF_FLAG_DEFAULT, SHGetKnownFolderPath,
};
use windows::core::GUID;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CommitTransaction, CreateTransaction, GetDriveTypeW,
};
use windows_sys::Win32::System::Registry::{HKEY, RegOpenKeyTransactedW};
use winreg::enums::{KEY_READ, KEY_SET_VALUE, REG_OPTION_OPEN_LINK, REG_SZ};
use winreg::{HKCU, RegKey};

const APP_PATHS: &str = r"Software\Microsoft\Windows\CurrentVersion\App Paths";
const BACKUP_PREFIX: &str = "app-paths-";
const MAX_ENTRIES: usize = 256;
const MAX_BACKUP: u64 = 512 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Backup {
    version: u32,
    entries: Vec<RegistryEntry>,
}

pub fn scan() -> Result<Vec<RegistryEntry>, String> {
    scan_with_stop(&std::sync::atomic::AtomicBool::new(false))
}

pub fn scan_with_stop(stop: &std::sync::atomic::AtomicBool) -> Result<Vec<RegistryEntry>, String> {
    use std::sync::atomic::Ordering::Relaxed;
    let cancelled = || crate::i18n::text("Операция остановлена.").to_string();
    if stop.load(Relaxed) {
        return Err(cancelled());
    }
    let (paths, _) = locations()?;
    let registry = RegistryRoots::current().map_err(|error| error.to_string())?;
    let mut entries = Vec::new();
    for (root, stale) in [
        (registry.app_paths.as_ref(), stale_entry as StaleCheck),
        (
            registry.uninstall.as_ref(),
            uninstall::stale_entry as StaleCheck,
        ),
    ] {
        if let Some(root) = root {
            entries.extend(
                root.enum_keys()
                    .take_while(|_| !stop.load(Relaxed))
                    .take(8192)
                    .filter_map(Result::ok)
                    .filter_map(|name| {
                        let key = open_physical(root, &name).ok()?;
                        stale(&key, &name, &paths)
                    })
                    .take(MAX_ENTRIES / 2),
            );
        }
    }
    entries
        .sort_by_cached_key(|entry| (entry.uninstall.is_some(), entry.name.to_ascii_lowercase()));
    references::scan(&paths, &mut entries, stop);
    entries.extend(machine::scan(stop));
    if stop.load(Relaxed) {
        return Err(cancelled());
    }
    Ok(entries)
}

type StaleCheck = fn(&RegKey, &str, &[PathBuf]) -> Option<RegistryEntry>;

#[derive(Default)]
struct RegistryRoots {
    app_paths: Option<RegKey>,
    uninstall: Option<RegKey>,
}

impl RegistryRoots {
    fn current() -> io::Result<Self> {
        Ok(Self {
            app_paths: open_root(APP_PATHS)?,
            uninstall: open_root(uninstall::REGISTRY_PATH)?,
        })
    }

    fn for_entry(&self, entry: &RegistryEntry) -> Option<&RegKey> {
        if entry.uninstall.is_some() {
            self.uninstall.as_ref()
        } else {
            self.app_paths.as_ref()
        }
    }
}

pub fn clean(entries: &[RegistryEntry]) -> Result<RegistryCleanup, String> {
    if entries
        .iter()
        .any(|e| e.reference.as_ref().is_some_and(|r| r.machine))
    {
        return machine::clean(entries);
    }
    let (roots, backup_dir) = locations()?;
    let state = State::open().map_err(|error| error.to_string())?;
    let _lock = state.cleanup_lock().map_err(|error| error.to_string())?;
    let registry = RegistryRoots::current().map_err(|error| error.to_string())?;
    clean_at(&registry, &roots, &backup_dir, entries).map_err(|error| error.to_string())
}

pub fn restore(path: &Path) -> Result<RegistryRestore, String> {
    if let Some(id) = machine::session_id(path) {
        return machine::restore(id);
    }
    let (roots, directory) = locations()?;
    let state = State::open().map_err(|error| error.to_string())?;
    let _lock = state.cleanup_lock().map_err(|error| error.to_string())?;
    let registry = RegistryRoots::current().map_err(|error| error.to_string())?;
    restore_at(&registry, &roots, &directory, path).map_err(|error| error.to_string())
}

pub fn backups() -> Result<Vec<PathBuf>, String> {
    let (_, directory) = locations()?;
    let files = match fs::read_dir(&directory) {
        Ok(files) => files,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(machine::backups()),
        Err(error) => return Err(error.to_string()),
    };
    platform::checked_directory(&directory).map_err(|error| error.to_string())?;
    let mut backups: Vec<_> = files
        .filter_map(Result::ok)
        .filter(|file| backup_name(&file.file_name()))
        .filter_map(|file| {
            let path = file.path();
            let metadata = path.symlink_metadata().ok()?;
            (metadata.is_file() && !platform::special(&metadata))
                .then(|| (metadata.created().ok(), path))
        })
        .collect();
    backups.sort_unstable_by(|a, b| b.cmp(a));
    let mut files: Vec<_> = backups.into_iter().take(100).map(|(_, p)| p).collect();
    files.extend(machine::backups());
    Ok(files)
}

fn open_root(path: &str) -> io::Result<Option<RegKey>> {
    let mut current = None;
    for part in path.split('\\') {
        match open_physical(current.as_ref().unwrap_or(HKCU), part) {
            Ok(key) => current = Some(key),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        }
    }
    Ok(current)
}

pub(crate) fn open_physical(root: &RegKey, name: &str) -> io::Result<RegKey> {
    let key = root.open_subkey_with_options_flags(name, REG_OPTION_OPEN_LINK, KEY_READ)?;
    match key.get_raw_value("SymbolicLinkValue") {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(key),
        Err(error) => Err(error),
        Ok(_) => Err(io::Error::other(crate::i18n::text(
            "В разделе реестра обнаружена ссылка.",
        ))),
    }
}

fn locations() -> Result<(Vec<PathBuf>, PathBuf), String> {
    let base = BaseDirs::new().ok_or(crate::i18n::text("Локальный профиль Windows недоступен."))?;
    let data = base.data_local_dir();
    Ok((
        program_roots(),
        data.join("DiskReview").join("registry-backups"),
    ))
}

pub(crate) fn program_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(base) = BaseDirs::new() {
        roots.push(base.data_local_dir().join("Programs"));
    }
    roots.extend(
        [FOLDERID_ProgramFiles, FOLDERID_ProgramFilesX86]
            .iter()
            .filter_map(known_folder),
    );
    roots
}

pub(crate) fn known_folder(id: &GUID) -> Option<PathBuf> {
    unsafe {
        let folder = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let result = folder.to_string().ok().map(PathBuf::from);
        CoTaskMemFree(Some(folder.0.cast()));
        result
    }
}

fn valid_name(name: &str) -> bool {
    name.len() <= 128
        && name
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && name.to_ascii_lowercase().ends_with(".exe")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b' ' | b'.' | b'-' | b'_'))
        && ![
            "cmd.exe",
            "conhost.exe",
            "explorer.exe",
            "msiexec.exe",
            "powershell.exe",
            "reg.exe",
            "regedit.exe",
            "rundll32.exe",
            "services.exe",
            "svchost.exe",
        ]
        .iter()
        .any(|system| name.eq_ignore_ascii_case(system))
}

fn allowed_root<'a>(roots: &'a [PathBuf], name: &str, path: &Path) -> Option<&'a Path> {
    if !valid_name(name)
        || !path.is_absolute()
        || path.as_os_str().encode_wide().count() >= 260
        || !path
            .file_name()
            .and_then(OsStr::to_str)
            .is_some_and(|file| file.eq_ignore_ascii_case(name))
        || path.as_os_str().to_str()?.contains('/')
    {
        return None;
    }
    if !matches!(path.components().next(), Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_)))
    {
        return None;
    }
    let root = roots
        .iter()
        .find(|root| path != *root && platform::contains(root, path))?;
    for component in path.components().skip(root.components().count()) {
        let Component::Normal(name) = component else {
            return None;
        };
        let name = name.to_str()?;
        if name.trim() != name
            || name.ends_with('.')
            || name.chars().any(|ch| {
                ch.is_control() || matches!(ch, '~' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
            })
            || ["WindowsApps", "ModifiableWindowsApps", "Common Files"]
                .iter()
                .any(|excluded| name.eq_ignore_ascii_case(excluded))
        {
            return None;
        }
    }
    Some(root)
}

fn definitely_missing(anchor: &Path, path: &Path) -> bool {
    let Some(drive) = path.ancestors().last() else {
        return false;
    };
    let drive: Vec<_> = drive.as_os_str().encode_wide().chain([0]).collect();
    // Only a usable local disk can distinguish a removed app from an offline drive.
    if unsafe { GetDriveTypeW(drive.as_ptr()) } != 3 || platform::checked_directory(anchor).is_err()
    {
        return false;
    }
    let mut current = anchor.to_owned();
    let mut remaining = path
        .components()
        .skip(anchor.components().count())
        .peekable();
    while let Some(component) = remaining.next() {
        current.push(component.as_os_str());
        match current.symlink_metadata() {
            Err(error) if matches!(error.raw_os_error(), Some(2 | 3)) => return true,
            Ok(metadata)
                if remaining.peek().is_some()
                    && metadata.is_dir()
                    && !platform::special(&metadata) =>
            {
                ()
            }
            _ => return false,
        }
    }
    false
}

fn stale_entry(key: &RegKey, name: &str, roots: &[PathBuf]) -> Option<RegistryEntry> {
    let shape = key.query_info().ok()?;
    if shape.values != 1
        || shape.sub_keys != 0
        || shape.max_value_name_len != 0
        || shape.max_value_len > 520
    {
        return None;
    }
    let value = key.get_raw_value("").ok()?;
    if value.vtype != REG_SZ || value.bytes.len() > 520 || !value.bytes.len().is_multiple_of(2) {
        return None;
    }
    let mut units: Vec<_> = value
        .bytes
        .chunks_exact(2)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .collect();
    // Re-encoding this canonical REG_SZ on restore yields the original bytes.
    if units.pop() != Some(0) || units.contains(&0) {
        return None;
    }
    let path = PathBuf::from(String::from_utf16(&units).ok()?);
    let anchor = allowed_root(roots, name, &path)?;
    definitely_missing(anchor, &path).then(|| RegistryEntry {
        name: name.into(),
        path,
        uninstall: None,
        reference: None,
    })
}

pub(crate) struct Transaction(HANDLE);

impl Transaction {
    pub(crate) fn new() -> io::Result<Self> {
        let handle = unsafe {
            CreateTransaction(
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                0,
                0,
                30_000,
                ptr::null(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(handle))
    }

    pub(crate) fn key(&self, root: &RegKey, native_root: &str, name: &str) -> io::Result<RegKey> {
        // RegOpenKeyTransactedW has no documented no-follow option. Verify the
        // resulting handle still points to the one allowed native key.
        let units: Vec<_> = OsStr::new(name).encode_wide().chain([0]).collect();
        let mut handle: HKEY = ptr::null_mut();
        let status = unsafe {
            RegOpenKeyTransactedW(
                root.raw_handle(),
                units.as_ptr(),
                0,
                KEY_READ | KEY_SET_VALUE,
                &mut handle,
                self.0,
                ptr::null(),
            )
        };
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        let key = RegKey::predef(handle);
        if !native_name(&key)?.eq_ignore_ascii_case(&format!(r"{native_root}\{name}")) {
            return Err(io::Error::other(crate::i18n::text(
                "В записи запуска обнаружена ссылка.",
            )));
        }
        Ok(key)
    }

    pub(crate) fn commit(self) -> io::Result<()> {
        if unsafe { CommitTransaction(self.0) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

impl Drop for Transaction {
    fn drop(&mut self) {
        // An uncommitted transaction is rolled back when its last handle closes.
        unsafe { CloseHandle(self.0) };
    }
}

pub(crate) fn native_name(key: &RegKey) -> io::Result<String> {
    // KEY_NAME_INFORMATION is a byte length followed by the UTF-16 path.
    windows::core::link!("ntdll.dll" "system" fn NtQueryKey(key: HKEY, class: u32, buffer: *mut core::ffi::c_void, length: u32, needed: *mut u32) -> i32);
    let mut data = [0u32; 512];
    let mut needed = 0;
    let status = unsafe {
        NtQueryKey(
            key.raw_handle(),
            3,
            data.as_mut_ptr().cast(),
            2048,
            &mut needed,
        )
    };
    let name_bytes = data[0];
    if status < 0 || name_bytes > 2044 || needed < name_bytes + 4 || !name_bytes.is_multiple_of(2) {
        return Err(io::Error::other(localized_format!(
            "Не удалось проверить путь записи реестра (0x{status:08x}).",
            status = status
        )));
    }
    let units: Vec<_> = data[1..]
        .iter()
        .flat_map(|word| [*word as u16, (*word >> 16) as u16])
        .take(name_bytes as usize / 2)
        .collect();
    String::from_utf16(&units).map_err(io::Error::other)
}

fn clean_at(
    registry: &RegistryRoots,
    roots: &[PathBuf],
    directory: &Path,
    entries: &[RegistryEntry],
) -> io::Result<RegistryCleanup> {
    if entries.len() > MAX_ENTRIES {
        return Err(io::Error::other(crate::i18n::text(
            "Слишком много выбранных записей реестра.",
        )));
    }
    let tx = Transaction::new()?;
    let mut verified = Vec::new();
    let mut notes = Vec::new();
    let mut seen = BTreeSet::new();
    let mut extra = Vec::new();
    for entry in entries {
        if let Some(reference) = &entry.reference {
            if entry.uninstall.is_some()
                || !seen.insert((
                    format!("{:?}", reference.category),
                    reference.child.to_lowercase(),
                    reference.value.to_lowercase(),
                ))
            {
                continue;
            }
            match references::checked(&tx, entry, roots, false) {
                Ok(key) => extra.push((key, entry)),
                Err(error) => note(&mut notes, entry, &error),
            }
            continue;
        }
        let uninstall_record = entry.uninstall.is_some();
        let valid = if uninstall_record {
            uninstall::valid_name(&entry.name)
        } else {
            valid_name(&entry.name)
        };
        if !valid
            || !seen.insert((
                format!("{uninstall_record}"),
                entry.name.to_ascii_lowercase(),
                String::new(),
            ))
        {
            continue;
        }
        let checked = (|| {
            let root = registry
                .for_entry(entry)
                .ok_or_else(|| io::Error::other(crate::i18n::text("Раздел больше недоступен.")))?;
            let key = tx.key(root, &native_name(root)?, &entry.name)?;
            let current = if uninstall_record {
                uninstall::stale_entry(&key, &entry.name, roots)
            } else {
                stale_entry(&key, &entry.name, roots)
            };
            if current.as_ref() != Some(entry) {
                return Err(io::Error::other(crate::i18n::text(
                    "Запись или файл изменились после проверки.",
                )));
            }
            Ok::<_, io::Error>(key)
        })();
        match checked {
            Ok(key) => verified.push((key, entry)),
            Err(error) => note(&mut notes, entry, &error),
        }
    }
    verified.extend(extra);
    let count = verified.len();
    let backup = if count == 0 {
        PathBuf::new()
    } else {
        let backup = save_backup(
            directory,
            verified.iter().map(|(_, entry)| (*entry).clone()).collect(),
        )?;
        for (key, entry) in verified {
            if let Some(reference) = &entry.reference {
                key.delete_value(&reference.value)?;
            } else if let Some(registration) = &entry.uninstall {
                for value in &registration.values {
                    key.delete_value(&value.name)?;
                }
            } else {
                key.delete_value("")?;
            }
        }
        tx.commit()?;
        backup
    };
    Ok(RegistryCleanup {
        removed: count,
        skipped: entries.len() - count,
        backup,
        notes,
    })
}

fn backup_name(name: &OsStr) -> bool {
    name.to_str()
        .and_then(|name| name.strip_prefix(BACKUP_PREFIX)?.strip_suffix(".json"))
        .is_some_and(|name| {
            !name.is_empty() && name.bytes().all(|byte| byte.is_ascii_alphanumeric())
        })
}

fn save_backup(directory: &Path, entries: Vec<RegistryEntry>) -> io::Result<PathBuf> {
    let app_state = directory
        .parent()
        .ok_or_else(|| io::Error::other(crate::i18n::text("Папка копий недоступна.")))?;
    platform::checked_directory(
        app_state
            .parent()
            .ok_or_else(|| io::Error::other(crate::i18n::text("Локальный профиль недоступен.")))?,
    )?;
    for folder in [app_state, directory] {
        match fs::create_dir(folder) {
            Ok(()) => (),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
            Err(error) => return Err(error),
        }
        platform::checked_directory(folder)?;
    }
    let mut file = tempfile::Builder::new()
        .prefix(BACKUP_PREFIX)
        .suffix(".tmp")
        .tempfile_in(directory)?;
    let version = if entries.iter().any(|entry| entry.reference.is_some()) {
        3
    } else if entries.iter().any(|entry| entry.uninstall.is_some()) {
        2
    } else {
        1
    };
    let bytes = serde_json::to_vec(&Backup { version, entries }).map_err(io::Error::other)?;
    if bytes.len() as u64 > MAX_BACKUP {
        return Err(io::Error::other(crate::i18n::text(
            "Копия слишком велика. Проверьте меньше записей за один раз.",
        )));
    }
    file.write_all(&bytes)?;
    file.flush()?;
    file.as_file().sync_all()?;
    // Only complete, synchronized copies are eligible for listing and restore.
    let path = file.path().with_extension("json");
    file.persist_noclobber(&path).map_err(io::Error::other)?;
    Ok(path)
}

fn restore_at(
    registry: &RegistryRoots,
    roots: &[PathBuf],
    directory: &Path,
    path: &Path,
) -> io::Result<RegistryRestore> {
    platform::checked_directory(directory)?;
    if !path
        .parent()
        .is_some_and(|parent| crate::scan::same_location(parent, directory))
        || !path.file_name().is_some_and(backup_name)
    {
        return Err(io::Error::other(crate::i18n::text(
            "Выберите резервную копию из профиля DiskReview.",
        )));
    }
    let file = platform::open_file(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || platform::special(&metadata) || metadata.len() > MAX_BACKUP {
        return Err(io::Error::other(crate::i18n::text(
            "Некорректная резервная копия реестра.",
        )));
    }
    let mut bytes = Vec::new();
    file.take(MAX_BACKUP + 1).read_to_end(&mut bytes)?;
    let backup: Backup = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
    if bytes.len() as u64 > MAX_BACKUP
        || !matches!(backup.version, 1..=3)
        || backup.entries.len() > MAX_ENTRIES
    {
        return Err(io::Error::other(crate::i18n::text(
            "Формат резервной копии реестра не поддерживается.",
        )));
    }
    let mut restored = 0;
    let mut notes = Vec::new();
    for entry in &backup.entries {
        let valid = if entry.reference.is_some() {
            backup.version == 3 && entry.uninstall.is_none() && references::valid(entry, roots)
        } else if entry.uninstall.is_some() {
            backup.version >= 2 && uninstall::valid_backup(entry, roots)
        } else {
            allowed_root(roots, &entry.name, &entry.path).is_some()
        };
        if !valid {
            return Err(io::Error::other(crate::i18n::text(
                "Резервная копия содержит неподдерживаемую запись.",
            )));
        }
    }
    for entry in &backup.entries {
        let result = (|| {
            if let Some(r) = &entry.reference {
                let tx = Transaction::new()?;
                let key = references::checked(&tx, entry, roots, true)?;
                crate::registry_values::Value {
                    name: r.value.clone(),
                    kind: r.kind,
                    bytes: r.data.clone(),
                }
                .write(&key)?;
                drop(key);
                return tx.commit();
            }
            let root = registry
                .for_entry(entry)
                .ok_or_else(|| io::Error::other(crate::i18n::text("Раздел больше недоступен.")))?;
            let tx = Transaction::new()?;
            let key = tx.key(root, &native_name(root)?, &entry.name)?;
            let shape = key.query_info()?;
            if shape.values != 0 || shape.sub_keys != 0 {
                return Err(io::Error::other(crate::i18n::text(
                    "В записи уже есть данные.",
                )));
            }
            if let Some(registration) = &entry.uninstall {
                for value in &registration.values {
                    let raw = uninstall::raw(value).ok_or_else(|| {
                        io::Error::other(crate::i18n::text("Некорректное значение копии."))
                    })?;
                    key.set_raw_value(&value.name, &raw)?;
                }
            } else {
                let path = entry.path.to_str().ok_or_else(|| {
                    io::Error::other(crate::i18n::text("В копии повреждён путь."))
                })?;
                key.set_value("", &path)?;
            }
            drop(key);
            tx.commit()
        })();
        match result {
            Ok(()) => restored += 1,
            Err(error) => note(&mut notes, entry, &error),
        }
    }
    Ok(RegistryRestore {
        restored,
        skipped: backup.entries.len() - restored,
        notes,
    })
}

fn note(notes: &mut Vec<String>, entry: &RegistryEntry, error: &io::Error) {
    if notes.len() < 12 {
        notes.push(format!("{} — {error}", entry.name));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        temp: tempfile::TempDir,
        tree: String,
        root: RegKey,
        installed: PathBuf,
        copies: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let temp = tempfile::tempdir_in(BaseDirs::new().unwrap().data_local_dir()).unwrap();
            let tree = format!(
                r"Software\DiskReview.Test.{}",
                temp.path().file_name().unwrap().to_string_lossy()
            );
            let (root, _) = HKCU.create_subkey(&tree).unwrap();
            let installed = temp.path().join("Programs");
            let copies = temp.path().join("DiskReview").join("registry-backups");
            fs::create_dir(&installed).unwrap();
            Self {
                temp,
                tree,
                root,
                installed,
                copies,
            }
        }

        fn entry(&self, name: &str) -> (RegistryEntry, RegKey) {
            let entry = RegistryEntry {
                name: name.into(),
                path: self.installed.join(name),
                reference: None,
                uninstall: None,
            };
            let (key, _) = self.root.create_subkey(name).unwrap();
            key.set_value("", &entry.path.to_str().unwrap()).unwrap();
            (entry, key)
        }

        fn registry(&self) -> RegistryRoots {
            RegistryRoots {
                app_paths: Some(HKCU.open_subkey(&self.tree).unwrap()),
                uninstall: Some(HKCU.open_subkey(&self.tree).unwrap()),
            }
        }

        fn roots(&self) -> &[PathBuf] {
            std::slice::from_ref(&self.installed)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = HKCU.delete_subkey_all(&self.tree);
        }
    }

    #[test]
    fn cancelled_registry_scan_never_returns_actionable_entries() {
        assert!(super::scan_with_stop(&std::sync::atomic::AtomicBool::new(true)).is_err());
    }

    #[test]
    fn backs_up_only_the_stale_registration_and_restores_its_exact_value() {
        let fixture = Fixture::new();
        let (stale, key) = fixture.entry("removed-tool.exe");
        let scanned_key = open_physical(&fixture.root, &stale.name).unwrap();
        let before = key.get_raw_value("").unwrap();
        let (present, _) = fixture.entry("present-tool.exe");
        fs::write(&present.path, []).unwrap();
        let (changed, changed_key) = fixture.entry("changed-tool.exe");
        assert!(stale_entry(&scanned_key, &stale.name, fixture.roots()).is_some());
        drop(scanned_key);
        changed_key.set_value("Path", &"new-data").unwrap();

        let result = clean_at(
            &fixture.registry(),
            fixture.roots(),
            &fixture.copies,
            &[stale.clone(), present.clone(), changed.clone()],
        )
        .unwrap();
        assert_eq!(
            (result.removed, result.skipped),
            (1, 2),
            "{:?}",
            result.notes
        );
        assert!(result.backup.is_file());
        assert!(backup_name(result.backup.file_name().unwrap()));
        assert!(!result.backup.with_extension("tmp").exists());
        assert!(key.get_raw_value("").is_err());
        assert!(fixture.root.open_subkey(&stale.name).is_ok());
        assert!(
            fixture
                .root
                .open_subkey(&present.name)
                .unwrap()
                .get_raw_value("")
                .is_ok()
        );
        assert_eq!(
            changed_key.get_value::<String, _>("Path").unwrap(),
            "new-data"
        );

        let restored = restore_at(
            &fixture.registry(),
            fixture.roots(),
            &fixture.copies,
            &result.backup,
        )
        .unwrap();
        assert_eq!(
            (restored.restored, restored.skipped),
            (1, 0),
            "{:?}",
            restored.notes
        );
        assert_eq!(key.get_raw_value("").unwrap(), before);

        key.set_value("", &"new default value").unwrap();
        let repeated = restore_at(
            &fixture.registry(),
            fixture.roots(),
            &fixture.copies,
            &result.backup,
        )
        .unwrap();
        assert_eq!((repeated.restored, repeated.skipped), (0, 1));
        assert_eq!(key.get_value::<String, _>("").unwrap(), "new default value");
    }

    #[test]
    fn stale_uninstall_registration_preserves_every_supported_value_and_refuses_conflict() {
        let fixture = Fixture::new();
        let name = "Removed-Demo";
        let (key, _) = fixture.root.create_subkey(name).unwrap();
        let install = fixture.installed.join("removed app");
        let command = format!("\"{}\" /quiet", install.join("uninstall.exe").display());
        key.set_value("DisplayName", &"Removed Demo").unwrap();
        key.set_value("InstallLocation", &install.to_str().unwrap())
            .unwrap();
        key.set_value("UninstallString", &command).unwrap();
        key.set_value("EstimatedSize", &42u32).unwrap();
        key.set_value("Publisher", &"Example").unwrap();
        let entry = uninstall::stale_entry(&key, name, fixture.roots()).unwrap();
        let copy_names = [
            "DisplayName",
            "InstallLocation",
            "UninstallString",
            "EstimatedSize",
            "Publisher",
        ];
        let before: Vec<_> = copy_names
            .iter()
            .map(|name| key.get_raw_value(name).unwrap())
            .collect();

        fs::create_dir(&install).unwrap();
        assert!(uninstall::stale_entry(&key, name, fixture.roots()).is_none());
        fs::remove_dir(&install).unwrap();
        key.set_value("WindowsInstaller", &1u32).unwrap();
        assert!(uninstall::stale_entry(&key, name, fixture.roots()).is_none());
        key.delete_value("WindowsInstaller").unwrap();

        let result = clean_at(
            &fixture.registry(),
            fixture.roots(),
            &fixture.copies,
            &[entry],
        )
        .unwrap();
        assert_eq!(result.removed, 1, "{:?}", result.notes);
        assert_eq!(key.query_info().unwrap().values, 0);
        key.set_value("DisplayName", &"New application").unwrap();
        let conflict = restore_at(
            &fixture.registry(),
            fixture.roots(),
            &fixture.copies,
            &result.backup,
        )
        .unwrap();
        assert_eq!((conflict.restored, conflict.skipped), (0, 1));
        assert_eq!(
            key.get_value::<String, _>("DisplayName").unwrap(),
            "New application"
        );
        key.delete_value("DisplayName").unwrap();
        let restored = restore_at(
            &fixture.registry(),
            fixture.roots(),
            &fixture.copies,
            &result.backup,
        )
        .unwrap();
        assert_eq!(
            (restored.restored, restored.skipped),
            (1, 0),
            "{:?}",
            restored.notes
        );
        for (name, previous) in copy_names.iter().zip(before) {
            assert_eq!(key.get_raw_value(name).unwrap(), previous);
        }
    }

    #[test]
    fn failed_backup_rolls_back_all_registry_changes() {
        let fixture = Fixture::new();
        let (entry, key) = fixture.entry("keep-on-error.exe");
        let before = key.get_raw_value("").unwrap();
        let blocked = fixture.temp.path().join("blocked");
        fs::write(&blocked, []).unwrap();
        assert!(
            clean_at(
                &fixture.registry(),
                fixture.roots(),
                &blocked.join("copies"),
                &[entry]
            )
            .is_err()
        );
        assert_eq!(key.get_raw_value("").unwrap(), before);
    }

    #[test]
    fn rejects_ambiguous_launch_values() {
        let fixture = Fixture::new();
        let (entry, key) = fixture.entry("sample.exe");
        for source in [
            format!("\"{}\"", entry.path.display()),
            format!("{} --run", entry.path.display()),
            r"\\server\share\sample.exe".into(),
            format!("{}:unused", entry.path.display()),
            fixture.installed.join("Other.exe").display().to_string(),
        ] {
            key.set_value("", &source).unwrap();
            assert!(
                stale_entry(&key, &entry.name, fixture.roots()).is_none(),
                "{source}"
            );
        }
    }
}
