//! Search and transactional, reversible editing of existing registry values.

use crate::{
    platform,
    registry_cleanup::windows::{Transaction, native_name},
    registry_snapshot::{RegistryPath, compare_names, describe, scan_live, value_name},
    registry_values::{self, Value},
    state::State,
};
use serde::{Deserialize, Serialize};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use winreg::RegKey;

const MAX_VALUE_BYTES: usize = 4096;
const MAX_BACKUP_BYTES: u64 = 64 * 1024;
const MAX_MATCHES: usize = 2_000;

#[derive(Clone)]
pub struct Entry {
    pub path: String,
    value: Option<Value>,
}

impl Entry {
    pub fn label(&self) -> String {
        self.value.as_ref().map_or_else(
            || self.path.clone(),
            |value| format!("{} · {}", self.path, value_name(&value.name)),
        )
    }

    pub fn details(&self) -> String {
        let detail = self
            .value
            .as_ref()
            .map_or_else(|| crate::i18n::text("Раздел реестра").into(), describe);
        let risk =
            RegistryPath::parse(&self.path).is_ok_and(|path| executes(&path, self.value.as_ref()));
        if risk {
            return localized_format!(
                "{detail} · Опасно: Windows или приложение может запускать код из этой записи. Изменения заблокированы.",
                detail = detail
            );
        }
        detail
    }

    pub fn editable_text(&self) -> Option<String> {
        let path = RegistryPath::parse(&self.path).ok()?;
        let value = self.value.as_ref()?;
        editor_allows(&path, value)
            .then(|| edit_text(value))
            .flatten()
    }
}

pub struct Matches {
    pub entries: Vec<Entry>,
    pub limited: bool,
}

pub fn search(branch: &str, query: &str, stop: &AtomicBool) -> Result<Matches, String> {
    let result = scan_live(branch, stop).map_err(|error| error.to_string())?;
    let search = query.to_lowercase();
    let contains = |text: &str| text.to_lowercase().contains(&search);
    let mut entries = Vec::new();
    for key in result.keys {
        if stop.load(Ordering::Relaxed) {
            return Err(crate::i18n::text("Поиск остановлен.").into());
        }
        let key_match = contains(&key.path);
        if key_match {
            entries.push(Entry {
                path: key.path.clone(),
                value: None,
            });
        }
        for value in key.values {
            if key_match
                || contains(&value.name)
                || contains(&describe(&value))
                || matches_data(&value, &contains)
            {
                entries.push(Entry {
                    path: key.path.clone(),
                    value: Some(value),
                });
            }
            if entries.len() > MAX_MATCHES {
                break;
            }
        }
        if entries.len() > MAX_MATCHES {
            entries.truncate(MAX_MATCHES);
            return Ok(Matches {
                entries,
                limited: true,
            });
        }
    }
    Ok(Matches {
        entries,
        limited: false,
    })
}

fn matches_data(value: &Value, matches: &impl Fn(&str) -> bool) -> bool {
    let utf16 = || {
        let units: Vec<_> = value
            .bytes
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        String::from_utf16_lossy(&units)
    };
    match value.kind {
        1 | 2 | 7 => matches(&utf16()),
        3 => {
            use std::fmt::Write as _;
            let mut hex = String::new();
            for byte in &value.bytes {
                let _ = write!(&mut hex, "{byte:02x}");
            }
            matches(&hex)
        }
        _ => false,
    }
}

fn executes(path: &RegistryPath, value: Option<&Value>) -> bool {
    const EXECUTION_KEYS: &[&str] = &[
        "Command Processor",
        "Windows Script Host",
        "Classes",
        "Run",
        "RunOnce",
        "RunOnceEx",
        "RunServices",
        "RunServicesOnce",
        "Active Setup",
        "App Paths",
        "Winlogon",
        "Image File Execution Options",
        "Shell Extensions",
        "StartupApproved",
        "TaskCache",
        "Environment",
        "AeDebug",
        "SilentProcessExit",
        "Shell Folders",
        "User Shell Folders",
    ];
    const EXECUTION_VALUES: &[&str] = &[
        "AutoRun",
        "AppInit_DLLs",
        "BootExecute",
        "Debugger",
        "DelegateExecute",
        "DllName",
        "Executable",
        "ImagePath",
        "Load",
        "Script",
        "Shell",
        "Userinit",
        "StubPath",
    ];
    path.subkey.split('\\').any(|part| {
        EXECUTION_KEYS
            .iter()
            .any(|key| compare_names(key, part).is_eq())
    }) || value.is_some_and(|value| {
        EXECUTION_VALUES
            .iter()
            .any(|name| compare_names(name, &value.name).is_eq())
    })
}

fn editor_allows(path: &RegistryPath, value: &Value) -> bool {
    // A general-purpose registry search cannot establish that arbitrary
    // application settings are inert. Write only to dedicated DiskReview data.
    editable_path(path)
        && !executes(path, Some(value))
        && path.subkey.split('\\').nth(1).is_some_and(|part| {
            ["DiskReview", "DiskReviewEditorTest"]
                .iter()
                .any(|name| compare_names(name, part).is_eq())
        })
}

pub(crate) fn editable_path(path: &RegistryPath) -> bool {
    let allowed = path.hive == "HKCU"
        && path
            .subkey
            .split_once('\\')
            .is_some_and(|(root, _)| compare_names(root, "Software").is_eq());
    if !allowed || executes(path, None) {
        return false;
    }
    const READ_ONLY: &[&str] = &[
        "Classes",
        "Policies",
        "Policy",
        "PolicyManager",
        "Group Policy",
        "Run",
        "RunOnce",
        "RunOnceEx",
        "RunServices",
        "RunServicesOnce",
        "StartupApproved",
        "Winlogon",
        "Active Setup",
        "Services",
        "Service",
        "Drivers",
        "Driver",
        "Boot",
        "BootExecute",
        "BCD00000000",
        "Security",
        "SecurityCenter",
        "SAM",
        "Windows NT",
        "Windows Defender",
        "Shell Extensions",
        "Image File Execution Options",
        "Explorer",
        "System",
        "Windows",
        "WindowsUpdate",
    ];
    !path.subkey.split('\\').skip(1).any(|part| {
        READ_ONLY
            .iter()
            .any(|name| compare_names(part, name).is_eq())
    })
}

fn edit_text(value: &Value) -> Option<String> {
    if value.bytes.len() > MAX_VALUE_BYTES || value.name.contains('\0') {
        return None;
    }
    let text = match value.kind {
        1 | 2 if value.bytes.len().is_multiple_of(2) => {
            let mut units: Vec<_> = value
                .bytes
                .chunks_exact(2)
                .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                .collect();
            if units.pop() != Some(0) || units.contains(&0) {
                return None;
            }
            let text = String::from_utf16(&units).ok()?;
            if text.chars().any(char::is_control) {
                return None;
            }
            text
        }
        4 => u32::from_le_bytes(value.bytes.as_slice().try_into().ok()?).to_string(),
        11 => u64::from_le_bytes(value.bytes.as_slice().try_into().ok()?).to_string(),
        _ => return None,
    };
    Some(text)
}

fn encode(before: &Value, input: &str) -> io::Result<Value> {
    let bytes = match before.kind {
        1 | 2 if !input.chars().any(char::is_control) => input
            .encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect(),
        4 => input
            .trim()
            .parse::<u32>()
            .map_err(io::Error::other)?
            .to_le_bytes()
            .to_vec(),
        11 => input
            .trim()
            .parse::<u64>()
            .map_err(io::Error::other)?
            .to_le_bytes()
            .to_vec(),
        _ => {
            return Err(io::Error::other(crate::i18n::text(
                "Этот тип или формат доступен для просмотра.",
            )));
        }
    };
    if bytes.len() > MAX_VALUE_BYTES {
        return Err(io::Error::other(crate::i18n::text(
            "Значение слишком велико.",
        )));
    }
    Ok(Value {
        name: before.name.clone(),
        kind: before.kind,
        bytes,
    })
}

#[derive(Deserialize, Serialize)]
struct Edit {
    version: u32,
    path: String,
    before: Value,
    after: Value,
}

#[derive(Clone)]
pub struct Backup {
    file: PathBuf,
    pub label: String,
}

fn directory() -> io::Result<PathBuf> {
    registry_values::backup_directory("registry-edits")
}

pub fn backups() -> Result<Vec<Backup>, String> {
    let run = || -> io::Result<Vec<Backup>> {
        let dir = directory()?;
        let paths = registry_values::backups(&dir)?;
        Ok(paths
            .into_iter()
            .filter_map(|file| {
                let edit = registry_values::read::<Edit>(&file, MAX_BACKUP_BYTES).ok()?;
                let name = file.file_stem()?.to_string_lossy();
                let label = format!("{} · {} · {name}", edit.path, value_name(&edit.before.name));
                Some(Backup { file, label })
            })
            .collect())
    };
    run().map_err(|error| error.to_string())
}

pub(crate) fn transaction_key(tx: &Transaction, path: &RegistryPath) -> io::Result<RegKey> {
    if !editable_path(path) {
        return Err(io::Error::other(crate::i18n::text(
            "Раздел доступен для просмотра.",
        )));
    }
    path.open()?;
    let (parent, name) = path
        .subkey
        .rsplit_once('\\')
        .ok_or_else(|| io::Error::other(crate::i18n::text("Укажите подраздел.")))?;
    let parent = RegistryPath {
        hive: path.hive,
        subkey: parent.to_owned(),
    }
    .open()?;
    tx.key(&parent, &native_name(&parent)?, name)
}

fn apply(edit: &Edit, undo: bool) -> io::Result<()> {
    let path = RegistryPath::parse(&edit.path)?;
    if edit.version != 1
        || !editor_allows(&path, &edit.before)
        || edit.before.name != edit.after.name
        || edit.before.kind != edit.after.kind
        || edit.before == edit.after
        || edit_text(&edit.before).is_none()
        || edit_text(&edit.after).is_none()
    {
        return Err(io::Error::other(crate::i18n::text(
            "Изменение недопустимо.",
        )));
    }
    let state = State::open().map_err(|error| io::Error::other(error.to_string()))?;
    let _lock = state
        .cleanup_lock()
        .map_err(|error| io::Error::other(error.to_string()))?;
    let tx = Transaction::new()?;
    {
        let key = transaction_key(&tx, &path)?;
        let (expected, output) = if undo {
            (&edit.after, &edit.before)
        } else {
            (&edit.before, &edit.after)
        };
        let current = Value::from_raw(expected.name.clone(), key.get_raw_value(&expected.name)?);
        if current != *expected {
            return Err(io::Error::other(crate::i18n::text(
                "Значение изменилось. Обновите поиск перед редактированием.",
            )));
        }
        if !undo {
            registry_values::save(&directory()?, edit, MAX_BACKUP_BYTES)?;
        }
        // The persistent edit already contains both states needed for undo.
        output.write(&key)?;
    }
    tx.commit()
}

pub fn write(entry: &Entry, input: &str) -> Result<(), String> {
    let run = || -> io::Result<()> {
        let before = entry
            .value
            .clone()
            .ok_or_else(|| io::Error::other(crate::i18n::text("Выберите параметр.")))?;
        let after = encode(&before, input)?;
        apply(
            &Edit {
                version: 1,
                path: entry.path.clone(),
                before,
                after,
            },
            false,
        )
    };
    run().map_err(|error| error.to_string())
}

pub fn undo(backup: &Backup) -> Result<(), String> {
    let run = |path: &Path| -> io::Result<()> {
        platform::checked_directory(&directory()?)?;
        let edit = registry_values::read::<Edit>(path, MAX_BACKUP_BYTES)?;
        apply(&edit, true)
    };
    run(&backup.file).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn critical_and_machine_paths_are_read_only() {
        let can_edit = |p| editable_path(&RegistryPath::parse(p).unwrap());
        assert!(can_edit(r"HKCU\Software\App"));
        assert!(!can_edit(r"HKLM\Software\App"));
        assert!(!can_edit(r"HKCU\Software\App\sErViCeS"));
        assert!(!can_edit(r"HKCU\Software\App\Drivers"));
        assert!(!can_edit(r"HKCU\Software\App\Boot"));
        assert!(!can_edit(r"HKCU\Software\Policies\Security"));
        assert!(!can_edit(
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run"
        ));
    }

    #[test]
    fn shell_launch_points_and_unknown_software_are_read_only() {
        let value = |name: &str| Value {
            name: name.into(),
            kind: 4,
            bytes: 1u32.to_le_bytes().to_vec(),
        };
        let path = |name| RegistryPath::parse(name).unwrap();
        for name in [
            r"HKCU\Software\Microsoft\Command Processor",
            r"HKCU\Software\Microsoft\Windows Script Host\Settings",
            r"HKCU\Software\Classes\example\shell\open\command",
        ] {
            let location = path(name);
            assert!(executes(&location, Some(&value("Example"))));
            assert!(!editable_path(&location));
        }
        assert!(!editor_allows(
            &path(r"HKCU\Software\AnotherApp"),
            &value("Setting")
        ));
        let test = path(r"HKCU\Software\DiskReviewEditorTest");
        assert!(editor_allows(&test, &value("Count")));
        assert!(!editor_allows(&test, &value("AutoRun")));
    }

    #[test]
    fn parsing_preserves_value_type_and_rejects_malformed_input() {
        let dword = |n: u32| Value {
            name: "Count".into(),
            kind: 4,
            bytes: n.to_le_bytes().to_vec(),
        };
        assert_eq!(encode(&dword(2), "123").unwrap(), dword(123));
        assert!(encode(&dword(2), "4294967296").is_err());
        let text = Value {
            name: String::new(),
            kind: 1,
            bytes: vec![65, 0, 0, 0],
        };
        assert_eq!(edit_text(&text).as_deref(), Some("A"));
        assert!(encode(&text, "B\0C").is_err());
        assert_eq!(
            edit_text(&encode(&text, "Я").unwrap()).as_deref(),
            Some("Я")
        );
    }
}
