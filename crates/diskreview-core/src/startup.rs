mod tasks;

use crate::maintenance::windows::wide;
use crate::platform;
use crate::registry_cleanup::windows::{Transaction, known_folder, native_name, open_physical};
use crate::state::State;
use directories::BaseDirs;
use serde::{Deserialize, Serialize};
use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use windows::Win32::UI::Shell::{FOLDERID_CommonStartup, FOLDERID_Startup};
use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_WRITE_THROUGH, MoveFileExW};
use windows_sys::Win32::System::Registry::HKEY;
use winreg::{RegKey, RegValue, enums::*};

const RUN_PARENT: &str = r"Software\Microsoft\Windows\CurrentVersion";
const MAX_BACKUP: u64 = 2 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Source {
    UserRun {
        name: String,
        bytes: Vec<u8>,
        expand: bool,
    },
    Shortcut {
        name: String,
        stamp: Stamp,
    },
    Task(tasks::Task),
    ReadOnly,
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub name: String,
    pub location: String,
    pub target: String,
    pub enabled: bool,
    pub editable: bool,
    pub delay: Option<String>,
    source: Source,
}

#[derive(Clone, Debug)]
pub struct Undo {
    pub name: String,
    pub path: PathBuf,
}

#[derive(Clone, Copy, Debug)]
pub enum Change {
    Disable,
    Enable,
    Delay,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Stamp {
    volume: u64,
    file: u64,
    size: u64,
    modified: std::time::SystemTime,
}

#[derive(Debug, Serialize, Deserialize)]
enum Previous {
    UserRun {
        name: String,
        bytes: Vec<u8>,
        expand: bool,
    },
    Shortcut {
        name: String,
        folder: PathBuf,
        stamp: Stamp,
    },
    Task {
        previous: tasks::Snapshot,
        enabled: bool,
        delay: Option<String>,
    },
}

#[derive(Debug, Serialize, Deserialize)]
struct Backup {
    version: u8,
    name: String,
    previous: Previous,
}

#[derive(Default)]
pub struct Report {
    pub entries: Vec<Entry>,
    pub backups: Vec<Undo>,
    pub notes: Vec<String>,
}

pub fn scan() -> Report {
    let mut report = Report::default();
    for (key, flags, location, editable) in [
        (
            HKEY_CURRENT_USER,
            0,
            crate::i18n::text("Run · текущий пользователь"),
            true,
        ),
        (
            HKEY_LOCAL_MACHINE,
            KEY_WOW64_64KEY,
            crate::i18n::text("Run · компьютер (64 бита)"),
            false,
        ),
        (
            HKEY_LOCAL_MACHINE,
            KEY_WOW64_32KEY,
            crate::i18n::text("Run · компьютер (32 бита)"),
            false,
        ),
    ] {
        if let Err(error) = read_run(key, flags, location, editable, &mut report.entries) {
            report.notes.push(format!("{location}: {error}"));
        }
    }
    for (folder, editable) in [
        (known_folder(&FOLDERID_Startup), true),
        (known_folder(&FOLDERID_CommonStartup), false),
    ] {
        if let Some(folder) = folder
            && let Err(error) = read_folder(&folder, editable, &mut report.entries)
        {
            report.notes.push(format!("{}: {error}", folder.display()));
        }
    }
    match tasks::scan() {
        Ok(tasks) => report.entries.extend(tasks.into_iter().map(|task| Entry {
            name: task.name.clone(),
            location: crate::i18n::text("Планировщик заданий").into(),
            target: format!("{}{}", task.path, task.name),
            editable: task.editable,
            enabled: task.enabled,
            delay: task.delay.clone(),
            source: Source::Task(task),
        })),
        Err(error) => report.notes.push(localized_format!(
            "Планировщик заданий: {error}",
            error = error
        )),
    }
    report.entries.sort_unstable_by(|a, b| {
        a.location
            .cmp(&b.location)
            .then_with(|| a.name.cmp(&b.name))
    });
    match directory().and_then(|path| list_backups(&path)) {
        Ok(backups) => report.backups = backups,
        Err(error) => report
            .notes
            .push(localized_format!("Резервные копии: {error}", error = error)),
    }
    report
}

fn run_parent(root: &RegKey) -> io::Result<RegKey> {
    let mut result = None;
    for part in RUN_PARENT.split('\\') {
        result = Some(open_physical(result.as_ref().unwrap_or(root), part)?);
    }
    result.ok_or_else(|| io::Error::other(crate::i18n::text("Раздел Run недоступен.")))
}

fn read_run(
    hive: HKEY,
    flags: u32,
    location: &str,
    editable: bool,
    entries: &mut Vec<Entry>,
) -> io::Result<()> {
    let root = RegKey::predef(hive);
    let opened = if editable {
        run_parent(&root).and_then(|parent| open_physical(&parent, "Run"))
    } else {
        root.open_subkey_with_flags(format!(r"{RUN_PARENT}\Run"), KEY_READ | flags)
    };
    let key = match opened {
        Ok(key) => key,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for (name, raw) in key.enum_values().take(256).flatten() {
        if !valid_value(&name, &raw) {
            continue;
        }
        let target = String::from_utf16_lossy(
            &raw.bytes
                .chunks_exact(2)
                .map(|unit| u16::from_le_bytes([unit[0], unit[1]]))
                .take_while(|&unit| unit != 0)
                .collect::<Vec<_>>(),
        );
        let source = if editable {
            Source::UserRun {
                name: name.clone(),
                bytes: raw.bytes.into_owned(),
                expand: raw.vtype == REG_EXPAND_SZ,
            }
        } else {
            Source::ReadOnly
        };
        entries.push(Entry {
            name,
            location: location.into(),
            target,
            enabled: true,
            editable,
            delay: None,
            source,
        });
    }
    Ok(())
}

fn valid_value(name: &str, raw: &RegValue<'_>) -> bool {
    !name.is_empty()
        && name.len() <= 512
        && !name.contains('\0')
        && matches!(raw.vtype, REG_SZ | REG_EXPAND_SZ)
        && raw.bytes.len() <= 65_536
}

fn read_folder(folder: &Path, editable: bool, entries: &mut Vec<Entry>) -> io::Result<()> {
    match platform::checked_directory(folder) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
        Ok(()) => {}
    }
    for file in fs::read_dir(folder)?.take(256).flatten() {
        let Some(name) = file
            .file_name()
            .to_str()
            .filter(|name| ordinary_startup_name(name))
            .map(str::to_owned)
        else {
            continue;
        };
        let Ok(stamp) = stamp(&file.path()) else {
            continue;
        };
        let can_edit = editable && shortcut(&name);
        entries.push(Entry {
            location: if editable {
                crate::i18n::text("Папка автозапуска пользователя")
            } else {
                crate::i18n::text("Общая папка автозапуска")
            }
            .into(),
            target: file.path().display().to_string(),
            enabled: true,
            editable: can_edit,
            delay: None,
            source: if can_edit {
                Source::Shortcut {
                    name: name.clone(),
                    stamp,
                }
            } else {
                Source::ReadOnly
            },
            name,
        });
    }
    Ok(())
}

fn ordinary_startup_name(name: &str) -> bool {
    let path = Path::new(name);
    let mut parts = path.components();
    matches!(parts.next(), Some(Component::Normal(unit)) if unit == OsStr::new(name))
        && parts.next().is_none()
        && !name.contains(':')
        && !name.eq_ignore_ascii_case("desktop.ini")
}

fn shortcut(name: &str) -> bool {
    ordinary_startup_name(name)
        && Path::new(name)
            .extension()
            .and_then(OsStr::to_str)
            .is_some_and(|ext| ext.eq_ignore_ascii_case("lnk") || ext.eq_ignore_ascii_case("url"))
}

fn stamp(path: &Path) -> io::Result<Stamp> {
    let parent = path.parent().ok_or_else(changed)?;
    platform::checked_directory(parent)?;
    let parent = platform::directory_identity(parent)?;
    let file = platform::open_idle_file(path)?;
    let meta = file.metadata()?;
    let id = platform::identity(&file, &meta)?;
    if !meta.is_file() || platform::special(&meta) || id.links != 1 || id.volume != parent.volume {
        return Err(changed());
    }
    Ok(Stamp {
        volume: id.volume,
        file: id.entry,
        size: meta.len(),
        modified: meta.modified()?,
    })
}

fn directory() -> io::Result<PathBuf> {
    let base = BaseDirs::new()
        .ok_or_else(|| io::Error::other(crate::i18n::text("Профиль недоступен.")))?;
    let data = base.data_local_dir();
    platform::checked_directory(data)?;
    Ok(data.join("DiskReview").join("startup-backups"))
}

fn save(directory: &Path, name: &str, previous: Previous) -> io::Result<PathBuf> {
    let profile = directory.parent().ok_or_else(blocked)?;
    platform::checked_directory(profile.parent().ok_or_else(blocked)?)?;
    for path in [profile, directory] {
        match fs::create_dir(path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
        platform::checked_directory(path)?;
    }
    let mut file = tempfile::Builder::new()
        .prefix("startup-")
        .suffix(".tmp")
        .tempfile_in(directory)?;
    serde_json::to_writer(
        file.as_file_mut(),
        &Backup {
            version: 1,
            name: name.into(),
            previous,
        },
    )?;
    file.as_file_mut().flush()?;
    file.as_file().sync_all()?;
    let saved = file.path().with_extension("json");
    file.persist_noclobber(&saved)
        .map_err(|error| error.error)?;
    Ok(saved)
}

fn load(path: &Path) -> io::Result<Backup> {
    let meta = path.symlink_metadata()?;
    if !meta.is_file() || platform::special(&meta) || meta.len() > MAX_BACKUP {
        return Err(io::Error::other(crate::i18n::text(
            "Копия автозапуска недоступна.",
        )));
    }
    let file = platform::open_file(path)?;
    let backup: Backup = serde_json::from_reader(file.take(MAX_BACKUP))?;
    if backup.version != 1 {
        return Err(io::Error::other(crate::i18n::text(
            "Формат копии не поддерживается.",
        )));
    }
    Ok(backup)
}

fn backup_name(name: &OsStr) -> bool {
    name.to_str()
        .is_some_and(|name| name.starts_with("startup-") && name.ends_with(".json"))
}

fn list_backups(directory: &Path) -> io::Result<Vec<Undo>> {
    match platform::checked_directory(directory) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    }
    let mut files: Vec<_> = fs::read_dir(directory)?
        .take(1024)
        .flatten()
        .filter(|file| backup_name(&file.file_name()))
        .filter_map(|file| {
            let time = file.metadata().ok()?.created().ok()?;
            let path = file.path();
            (!path.with_extension("restored").exists()).then_some((time, path))
        })
        .collect();
    files.sort_unstable_by(|a, b| b.cmp(a));
    Ok(files
        .into_iter()
        .take(100)
        .filter_map(|(_, path)| {
            load(&path).ok().map(|backup| Undo {
                name: backup.name,
                path,
            })
        })
        .collect())
}

fn changed() -> io::Error {
    io::Error::other(crate::i18n::text(
        "Запись изменилась после проверки или её место уже занято.",
    ))
}

fn blocked() -> io::Error {
    io::Error::other(crate::i18n::text("Действие для этой записи недоступно."))
}

pub fn apply(entry: &Entry, change: Change) -> Result<(), String> {
    let state = State::open().map_err(|error| error.to_string())?;
    let _lock = state.cleanup_lock().map_err(|error| error.to_string())?;
    apply_at(
        &directory().map_err(|error| error.to_string())?,
        entry,
        change,
    )
    .map_err(|error| error.to_string())
}

fn apply_at(directory: &Path, entry: &Entry, change: Change) -> io::Result<()> {
    match (&entry.source, change) {
        (
            Source::UserRun {
                name,
                bytes,
                expand,
            },
            Change::Disable,
        ) => {
            let parent = run_parent(&RegKey::predef(HKEY_CURRENT_USER))?;
            let transaction = Transaction::new()?;
            let key = transaction.key(&parent, &native_name(&parent)?, "Run")?;
            let raw = raw_value(bytes, *expand);
            if !valid_value(name, &raw) || key.get_raw_value(name)? != raw {
                return Err(changed());
            }
            save(
                directory,
                &entry.name,
                Previous::UserRun {
                    name: name.clone(),
                    bytes: bytes.clone(),
                    expand: *expand,
                },
            )?;
            key.delete_value(name)?;
            transaction.commit()
        }
        (
            Source::Shortcut {
                name,
                stamp: expected,
            },
            Change::Disable,
        ) => {
            let source = user_shortcut(name)?;
            if !crate::scan::same_location(&source, Path::new(&entry.target))
                || stamp(&source)? != *expected
            {
                return Err(changed());
            }
            let backup = save(
                directory,
                &entry.name,
                Previous::Shortcut {
                    name: name.clone(),
                    folder: source.parent().ok_or_else(blocked)?.to_owned(),
                    stamp: expected.clone(),
                },
            )?;
            if stamp(&source)? != *expected {
                return Err(changed());
            }
            move_file(&source, &backup.with_extension("entry"))
        }
        (Source::Task(task), _) if task.editable => {
            let current = tasks::snapshot(task)?;
            if current.task != *task {
                return Err(changed());
            }
            let (enabled, delay) = match change {
                Change::Disable if task.enabled => (false, task.delay.clone()),
                Change::Enable if !task.enabled => (true, task.delay.clone()),
                Change::Delay if task.delay.as_deref().is_some_and(|delay| delay != "PT2M") => {
                    (task.enabled, Some("PT2M".into()))
                }
                _ => return Err(blocked()),
            };
            save(
                directory,
                &entry.name,
                Previous::Task {
                    previous: current.clone(),
                    enabled,
                    delay: delay.clone(),
                },
            )?;
            tasks::change(&current, enabled, delay.as_deref())
        }
        _ => Err(blocked()),
    }
}

pub fn restore(path: &Path) -> Result<(), String> {
    let state = State::open().map_err(|error| error.to_string())?;
    let _lock = state.cleanup_lock().map_err(|error| error.to_string())?;
    restore_at(&directory().map_err(|error| error.to_string())?, path)
        .map_err(|error| error.to_string())
}

fn restore_at(directory: &Path, path: &Path) -> io::Result<()> {
    platform::checked_directory(directory)?;
    if path.parent() != Some(directory)
        || !path.file_name().is_some_and(backup_name)
        || path.with_extension("restored").try_exists()?
    {
        return Err(blocked());
    }
    let backup = load(path)?;
    match backup.previous {
        Previous::UserRun {
            name,
            bytes,
            expand,
        } => {
            let raw = raw_value(&bytes, expand);
            if !valid_value(&name, &raw) {
                return Err(blocked());
            }
            let parent = run_parent(&RegKey::predef(HKEY_CURRENT_USER))?;
            let transaction = Transaction::new()?;
            let key = transaction.key(&parent, &native_name(&parent)?, "Run")?;
            match key.get_raw_value(&name) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
                Ok(_) => return Err(changed()),
            }
            key.set_raw_value(name, &raw)?;
            transaction.commit()?;
        }
        Previous::Shortcut {
            name,
            folder,
            stamp: expected,
        } => {
            let parked = path.with_extension("entry");
            let target = user_shortcut(&name)?;
            if stamp(&parked)? != expected
                || !target
                    .parent()
                    .is_some_and(|parent| crate::scan::same_location(parent, &folder))
            {
                return Err(changed());
            }
            move_file(&parked, &target)?;
        }
        Previous::Task {
            previous,
            enabled,
            delay,
        } => {
            let current = tasks::snapshot(&previous.task)?;
            if current.fingerprint != previous.fingerprint
                || current.task.enabled != enabled
                || current.task.delay != delay
            {
                return Err(changed());
            }
            save(
                directory,
                &backup.name,
                Previous::Task {
                    previous: current.clone(),
                    enabled: previous.task.enabled,
                    delay: previous.task.delay.clone(),
                },
            )?;
            tasks::change(
                &current,
                previous.task.enabled,
                previous.task.delay.as_deref(),
            )?;
        }
    }
    OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(path.with_extension("restored"))?
        .sync_all()
}

fn raw_value(bytes: &[u8], expand: bool) -> RegValue<'_> {
    RegValue {
        bytes: bytes.into(),
        vtype: if expand { REG_EXPAND_SZ } else { REG_SZ },
    }
}

fn user_shortcut(name: &str) -> io::Result<PathBuf> {
    let folder = known_folder(&FOLDERID_Startup).ok_or_else(blocked)?;
    let base = BaseDirs::new().ok_or_else(blocked)?;
    if !shortcut(name) || !platform::contains(base.home_dir(), &folder) {
        return Err(blocked());
    }
    platform::checked_directory(&folder)?;
    Ok(folder.join(name))
}

fn move_file(from: &Path, to: &Path) -> io::Result<()> {
    let from = wide(from.as_os_str());
    let to = wide(to.as_os_str());
    let result = unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_WRITE_THROUGH) };
    if result == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shortcut_moves_never_replace_an_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("a.lnk");
        let occupied = dir.path().join("b.lnk");
        fs::write(&from, b"original").unwrap();
        fs::write(&occupied, b"another shortcut").unwrap();
        assert!(move_file(&from, &occupied).is_err());
        assert_eq!(fs::read(&from).unwrap(), b"original");
        assert_eq!(fs::read(&occupied).unwrap(), b"another shortcut");
        for invalid in [
            r"..\escape.lnk",
            r"C:\other.lnk",
            "item:stream.lnk",
            "other.exe",
        ] {
            assert!(!shortcut(invalid));
        }
    }

    #[test]
    fn lists_regular_startup_items_and_limits_changes_to_shortcuts() {
        let fixture = tempfile::tempdir().unwrap();
        for name in ["fixture.lnk", "fixture.cmd", "desktop.ini"] {
            fs::write(fixture.path().join(name), b"synthetic").unwrap();
        }
        let mut entries = Vec::new();
        read_folder(fixture.path(), true, &mut entries).unwrap();
        assert_eq!(entries.len(), 2);
        assert!(
            entries
                .iter()
                .any(|entry| entry.name == "fixture.lnk" && entry.editable)
        );
        assert!(
            entries
                .iter()
                .any(|entry| entry.name == "fixture.cmd" && !entry.editable)
        );
    }

    #[test]
    fn empty_slot_restore_preserves_raw_registry_type() {
        let stored = raw_value(b"test raw data", true);
        assert_eq!(stored.vtype, REG_EXPAND_SZ);
        assert_eq!(stored.bytes.as_ref(), b"test raw data");
        assert!(!valid_value("", &stored));
    }
}
