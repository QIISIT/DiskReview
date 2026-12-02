//! Bounded, read-only Windows registry snapshots and readable comparisons.

use crate::{
    platform,
    registry_cleanup::windows::open_physical,
    registry_values::{self, Value},
};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::fmt::Write as _;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{SystemTime, UNIX_EPOCH};
use time::OffsetDateTime;
use windows_sys::Win32::Globalization::{
    CSTR_EQUAL, CSTR_GREATER_THAN, CSTR_LESS_THAN, CompareStringOrdinal,
};
use winreg::{HKCC, HKCR, HKCU, HKLM, HKU, RegKey};

const MAX_ROOTS: usize = 16;
const MAX_KEYS: usize = 4_096;
const MAX_VALUES: usize = 16_384;
const MAX_RAW_BYTES: usize = 3 * 1024 * 1024;
const MAX_SNAPSHOT: u64 = 20 * 1024 * 1024;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RegistryPath {
    pub(crate) hive: &'static str,
    pub(crate) subkey: String,
}

impl RegistryPath {
    pub(crate) fn parse(input: &str) -> io::Result<Self> {
        let (hive, subkey) = input
            .trim_start()
            .split_once('\\')
            .ok_or_else(invalid_path)?;
        let hive = match hive.to_ascii_uppercase().as_str() {
            "HKCU" | "HKEY_CURRENT_USER" => "HKCU",
            "HKLM" | "HKEY_LOCAL_MACHINE" => "HKLM",
            "HKU" | "HKEY_USERS" => "HKU",
            "HKCR" | "HKEY_CLASSES_ROOT" => "HKCR",
            "HKCC" | "HKEY_CURRENT_CONFIG" => "HKCC",
            _ => return Err(invalid_path()),
        };
        if subkey
            .split('\\')
            .any(|part| part.is_empty() || part.encode_utf16().count() > 255)
            || subkey.encode_utf16().count() > 1024
            || subkey.chars().any(char::is_control)
        {
            return Err(invalid_path());
        }
        Ok(Self {
            hive,
            subkey: subkey.to_owned(),
        })
    }

    pub(crate) fn label(&self) -> String {
        format!("{}\\{}", self.hive, self.subkey)
    }

    pub(crate) fn open(&self) -> io::Result<RegKey> {
        let hive = match self.hive {
            "HKCU" => HKCU,
            "HKLM" => HKLM,
            "HKU" => HKU,
            "HKCR" => HKCR,
            "HKCC" => HKCC,
            _ => return Err(invalid_path()),
        };
        registry_values::open_path(hive, &self.subkey)
    }
}

fn invalid_path() -> io::Error {
    io::Error::other(r"Укажите раздел реестра в полном виде, например HKCU\Software\DiskReview.")
}

pub(crate) fn compare_names(left: &str, right: &str) -> Ordering {
    let left_utf16: Vec<_> = left.encode_utf16().collect();
    let right_utf16: Vec<_> = right.encode_utf16().collect();
    match unsafe {
        CompareStringOrdinal(
            left_utf16.as_ptr(),
            left_utf16.len() as i32,
            right_utf16.as_ptr(),
            right_utf16.len() as i32,
            1,
        )
    } {
        CSTR_LESS_THAN => Ordering::Less,
        CSTR_EQUAL => Ordering::Equal,
        CSTR_GREATER_THAN => Ordering::Greater,
        _ => left.cmp(right),
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Key {
    pub(crate) path: String,
    pub(crate) values: Vec<Value>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Snapshot {
    version: u32,
    roots: Vec<String>,
    pub(crate) keys: Vec<Key>,
}

#[derive(Clone, Debug)]
pub struct SavedSnapshot {
    path: PathBuf,
    pub label: String,
}

pub fn capture(branches: &str, stop: &AtomicBool) -> Result<SavedSnapshot, String> {
    let capture = scan_live(branches, stop).map_err(|error| error.to_string())?;
    if stop.load(Relaxed) {
        return Err(crate::i18n::text("Чтение реестра остановлено.").into());
    }
    let directory = directory().map_err(|error| error.to_string())?;
    let path = registry_values::save(&directory, &capture, MAX_SNAPSHOT)
        .map_err(|error| error.to_string())?;
    Ok(description(path, &capture))
}

fn directory() -> io::Result<PathBuf> {
    registry_values::backup_directory("registry-snapshots")
}

fn description(path: PathBuf, snapshot: &Snapshot) -> SavedSnapshot {
    let time = path
        .metadata()
        .and_then(|meta| meta.modified())
        .unwrap_or(UNIX_EPOCH);
    let date = OffsetDateTime::from(time);
    let name = path.file_stem().unwrap_or_default().to_string_lossy();
    let roots = snapshot.roots.first().map_or("", String::as_str);
    let label = localized_format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02} UTC · {roots} · {} разд. · {name}",
        date.year(),
        u8::from(date.month()),
        date.day(),
        date.hour(),
        date.minute(),
        date.second(),
        snapshot.keys.len(),
        roots = roots,
        name = name
    );
    SavedSnapshot { path, label }
}

pub fn list() -> Result<Vec<SavedSnapshot>, String> {
    let directory = directory().map_err(|error| error.to_string())?;
    let paths = registry_values::backups(&directory).map_err(|error| error.to_string())?;
    paths
        .into_iter()
        .map(|path| {
            let snapshot = load(&path).map_err(|error| format!("{}: {error}", path.display()))?;
            Ok(description(path, &snapshot))
        })
        .collect()
}

fn load(path: &Path) -> io::Result<Snapshot> {
    let mut snapshot: Snapshot = registry_values::read(path, MAX_SNAPSHOT)?;
    if snapshot.version != 1
        || snapshot.roots.is_empty()
        || snapshot.roots.len() > MAX_ROOTS
        || snapshot.keys.is_empty()
        || snapshot.keys.len() > MAX_KEYS
    {
        return Err(io::Error::other(crate::i18n::text(
            "Нераспознанный снимок реестра.",
        )));
    }
    snapshot.sort();
    Ok(snapshot)
}

impl Snapshot {
    fn sort(&mut self) {
        self.keys.sort_by(|a, b| compare_names(&a.path, &b.path));
        for key in &mut self.keys {
            key.values.sort_by(|a, b| compare_names(&a.name, &b.name));
        }
    }
}

fn contains_path(parent: &str, child: &str) -> bool {
    let mut child = child.split('\\');
    parent.split('\\').all(|part| {
        child
            .next()
            .is_some_and(|next| compare_names(part, next).is_eq())
    })
}

pub(crate) fn scan_live(branches: &str, stop: &AtomicBool) -> io::Result<Snapshot> {
    let mut roots: Vec<String> = branches
        .lines()
        .filter(|line| !line.trim().is_empty())
        .take(MAX_ROOTS + 1)
        .map(|line| RegistryPath::parse(line).map(|path| path.label()))
        .collect::<io::Result<_>>()?;
    if roots.is_empty() || roots.len() > MAX_ROOTS {
        return Err(io::Error::other(localized_format!(
            "Укажите от 1 до {MAX_ROOTS} разделов.",
            MAX_ROOTS = MAX_ROOTS
        )));
    }
    roots.sort_by_key(|path| path.len());
    let mut unique = Vec::<String>::new();
    for root in roots {
        if !unique.iter().any(|item| contains_path(item, &root)) {
            unique.push(root);
        }
    }

    let mut snapshot = Snapshot {
        version: 1,
        roots: unique,
        keys: Vec::new(),
    };
    let mut total_values = 0;
    let mut total_bytes = 0;
    for root in &snapshot.roots {
        let mut pending = vec![(root.clone(), RegistryPath::parse(root)?.open()?)];
        while let Some((path, key)) = pending.pop() {
            if stop.load(Relaxed) {
                return Err(io::Error::other(crate::i18n::text(
                    "Чтение реестра остановлено.",
                )));
            }
            let info = key.query_info()?;
            let expected_values = info.values as usize;
            if snapshot.keys.len() >= MAX_KEYS || total_values + expected_values > MAX_VALUES {
                return Err(limit());
            }
            if info.max_value_len as usize > MAX_RAW_BYTES {
                return Err(limit());
            }
            let mut values = Vec::new();
            for value in key.enum_values() {
                let (name, value) = value?;
                total_bytes += name.len() + value.bytes.len();
                total_values += 1;
                if total_bytes > MAX_RAW_BYTES || total_values > MAX_VALUES {
                    return Err(limit());
                }
                values.push(Value::from_raw(name, value));
            }
            let mut children = 0;
            for child in key.enum_keys() {
                let child = child?;
                children += 1;
                if snapshot.keys.len() + pending.len() + 1 >= MAX_KEYS {
                    return Err(limit());
                }
                let child_path = format!("{path}\\{child}");
                total_bytes += child_path.len();
                if total_bytes > MAX_RAW_BYTES {
                    return Err(limit());
                }
                pending.push((child_path, open_physical(&key, &child)?));
            }
            let after = key.query_info()?;
            if expected_values != values.len()
                || info.sub_keys as usize != children
                || info.last_write_time.dwLowDateTime != after.last_write_time.dwLowDateTime
                || info.last_write_time.dwHighDateTime != after.last_write_time.dwHighDateTime
                || info.values != after.values
                || info.sub_keys != after.sub_keys
            {
                return Err(io::Error::other(localized_format!(
                    "Раздел изменился во время чтения: {path}",
                    path = path
                )));
            }
            snapshot.keys.push(Key { path, values });
        }
    }
    snapshot.sort();
    Ok(snapshot)
}

fn limit() -> io::Error {
    io::Error::other(crate::i18n::text(
        "Раздел слишком велик для полного снимка. Выберите меньшие разделы.",
    ))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Change {
    Added,
    Removed,
    Changed,
}

pub struct Difference {
    older: String,
    newer: String,
    lines: Vec<String>,
}

impl Difference {
    pub fn lines(&self) -> &[String] {
        &self.lines
    }
}

pub fn compare(older: &SavedSnapshot, newer: &SavedSnapshot) -> Result<Difference, String> {
    let read = |saved: &SavedSnapshot| load(&saved.path).map_err(|error| error.to_string());
    let from = read(older)?;
    let to = read(newer)?;
    Ok(Difference {
        older: older.label.clone(),
        newer: newer.label.clone(),
        lines: diff(&from, &to),
    })
}

fn diff(from: &Snapshot, to: &Snapshot) -> Vec<String> {
    let mut lines = Vec::new();
    merge(
        &from.keys,
        &to.keys,
        |key| &key.path,
        |change, old, new| {
            let (key, symbol) = match (change, old, new) {
                (Change::Removed, Some(key), _) => (key, "−"),
                (Change::Added, _, Some(key)) => (key, "+"),
                (Change::Changed, Some(old), Some(new)) => {
                    let mut values = Vec::new();
                    merge(
                        &old.values,
                        &new.values,
                        |value| &value.name,
                        |kind, old, new| match (kind, old, new) {
                            (Change::Removed, Some(old), _) => values.push(format!(
                                "    − {} = {}",
                                value_name(&old.name),
                                describe(old)
                            )),
                            (Change::Added, _, Some(new)) => values.push(format!(
                                "    + {} = {}",
                                value_name(&new.name),
                                describe(new)
                            )),
                            (Change::Changed, Some(old), Some(new))
                                if old.kind != new.kind || old.bytes != new.bytes =>
                            {
                                values.push(format!(
                                    "    ~ {}: {} → {}",
                                    value_name(&new.name),
                                    describe(old),
                                    describe(new)
                                ));
                            }
                            _ => (),
                        },
                    );
                    if !values.is_empty() {
                        lines.push(format!("~ {}", new.path));
                        lines.extend(values);
                    }
                    return;
                }
                _ => return,
            };
            lines.push(format!("{symbol} {}", key.path));
            lines.extend(key.values.iter().map(|value| {
                format!(
                    "    {symbol} {} = {}",
                    value_name(&value.name),
                    describe(value)
                )
            }));
        },
    );
    lines
}

fn merge<T>(
    from: &[T],
    to: &[T],
    name: impl Fn(&T) -> &str,
    mut emit: impl FnMut(Change, Option<&T>, Option<&T>),
) {
    let mut old = from.iter().peekable();
    let mut new = to.iter().peekable();
    loop {
        match (old.peek(), new.peek()) {
            (Some(a), Some(b)) => match compare_names(name(a), name(b)) {
                Ordering::Less => emit(Change::Removed, old.next(), None),
                Ordering::Greater => emit(Change::Added, None, new.next()),
                Ordering::Equal => emit(Change::Changed, old.next(), new.next()),
            },
            (Some(_), None) => emit(Change::Removed, old.next(), None),
            (None, Some(_)) => emit(Change::Added, None, new.next()),
            (None, None) => break,
        }
    }
}

pub(crate) fn value_name(name: &str) -> String {
    if name.is_empty() {
        crate::i18n::text("(По умолчанию)").into()
    } else {
        format!("{name:?}")
    }
}

pub(crate) fn describe(value: &Value) -> String {
    let (kind, data) = match value.kind {
        1 | 2 | 7 => {
            let utf16: Vec<_> = value
                .bytes
                .chunks_exact(2)
                .take(256)
                .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                .collect();
            let text = String::from_utf16_lossy(&utf16);
            let kind = match value.kind {
                1 => "REG_SZ",
                2 => "REG_EXPAND_SZ",
                _ => "REG_MULTI_SZ",
            };
            let suffix = if value.bytes.len() > 512 { "…" } else { "" };
            (
                kind.to_owned(),
                format!("{:?}{suffix}", text.trim_end_matches('\0')),
            )
        }
        4 if value.bytes.len() == 4 => (
            "REG_DWORD".into(),
            u32::from_le_bytes(value.bytes[..].try_into().unwrap()).to_string(),
        ),
        11 if value.bytes.len() == 8 => (
            "REG_QWORD".into(),
            u64::from_le_bytes(value.bytes[..].try_into().unwrap()).to_string(),
        ),
        other => {
            let kind = if other == 3 {
                "REG_BINARY".into()
            } else {
                localized_format!("Тип {other}", other = other)
            };
            let mut bytes = String::new();
            for byte in value.bytes.iter().take(64) {
                let _ = write!(bytes, "{byte:02x} ");
            }
            if value.bytes.len() > 64 {
                bytes.push_str("… ");
            }
            (
                kind,
                localized_format!("{}({} Б)", bytes, value.bytes.len()),
            )
        }
    };
    format!("{kind} {data}")
}

fn export(
    path: &Path,
    write: impl FnOnce(&mut std::fs::File) -> io::Result<()>,
) -> Result<(), String> {
    let run = || -> io::Result<()> {
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::other(crate::i18n::text("Укажите путь к новому файлу.")))?;
        if path
            .file_name()
            .and_then(|name| name.to_str())
            .is_none_or(|name| name.contains(':'))
        {
            return Err(io::Error::other(crate::i18n::text(
                "Недопустимое имя файла.",
            )));
        }
        platform::checked_directory(parent)?;
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        write(file.as_file_mut())?;
        file.as_file().sync_all()?;
        file.persist_noclobber(path).map_err(io::Error::other)?;
        Ok(())
    };
    run().map_err(|error| error.to_string())
}

pub fn export_snapshot(saved: &SavedSnapshot, path: &Path) -> Result<(), String> {
    let snapshot = load(&saved.path).map_err(|error| error.to_string())?;
    export(path, |file| {
        serde_json::to_writer_pretty(file, &snapshot).map_err(io::Error::other)
    })
}

pub fn export_difference(difference: &Difference, path: &Path) -> Result<(), String> {
    export(path, |file| {
        let mut writer = io::BufWriter::new(file);
        writeln!(
            writer,
            "{}",
            localized_format!("Было: {}\nСтало: {}\n", difference.older, difference.newer)
        )?;
        if difference.lines.is_empty() {
            writeln!(writer, "{}", crate::i18n::text("Изменений нет."))?;
        }
        for line in difference.lines() {
            writeln!(writer, "{line}")?;
        }
        writer.flush()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roots_only_cover_their_own_branch() {
        assert!(contains_path(r"HKCU\SOFTWARE", r"hkcu\Software\DiskReview"));
        assert!(!contains_path(r"HKCU\Soft", r"HKCU\Software"));
        assert!(RegistryPath::parse("HKEY_CURRENT_USER\\Software").is_ok());
        assert!(RegistryPath::parse("HKLM\\").is_err());
        assert!(RegistryPath::parse("HKCU\\A\\\\B").is_err());
    }

    #[test]
    fn comparison_reports_added_removed_and_changed_records() {
        let value = |name: &str, data: u32| Value {
            name: name.into(),
            kind: 4,
            bytes: data.to_le_bytes().to_vec(),
        };
        let key = |name: &str, values| Key {
            path: format!("HKCU\\Software\\{name}"),
            values,
        };
        let snapshot = |keys| Snapshot {
            version: 1,
            roots: vec![r"HKCU\Software".into()],
            keys,
        };
        let mut a = snapshot(vec![
            key("Earlier", vec![]),
            key("Both", vec![value("Value", 1)]),
        ]);
        let mut b = snapshot(vec![
            key("Later", vec![]),
            key("both", vec![value("value", 2)]),
        ]);
        a.sort();
        b.sort();
        let actual = diff(&a, &b);
        assert_eq!(actual.len(), 4);
        assert!(
            actual
                .iter()
                .any(|line| line.starts_with("− ") && line.contains("Earlier"))
        );
        assert!(
            actual
                .iter()
                .any(|line| line.starts_with("+ ") && line.contains("Later"))
        );
        assert!(
            actual
                .iter()
                .any(|line| line.contains("REG_DWORD 1 → REG_DWORD 2"))
        );
    }

    #[test]
    fn export_preserves_existing_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("existing.txt");
        std::fs::write(&path, "existing").unwrap();
        assert!(export(&path, |file| file.write_all(b"replacement")).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"existing");
    }
}
