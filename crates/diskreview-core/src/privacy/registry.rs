use super::{Category, push_note};
use crate::platform;
use crate::registry_cleanup::windows::{Transaction, native_name, open_physical};
use crate::registry_values::{self, Value};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use winreg::{HKCU, RegKey};

const EXPLORER: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer";
const MAX_BACKUP: u64 = 4 * 1024 * 1024;
const MAX_RECENT_TYPES: usize = 512;
const MAX_VALUES: usize = 1024;
const MAX_VALUE_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug, Deserialize, Serialize)]
enum Key {
    Recent(Option<String>),
    Run,
    TypedPaths,
    Search,
}

impl Key {
    fn path(&self) -> io::Result<String> {
        let tail = match self {
            Self::Recent(None) => "RecentDocs".into(),
            Self::Recent(Some(extension)) if extension_ok(extension) => {
                format!("RecentDocs\\{extension}")
            }
            Self::Recent(_) => {
                return Err(io::Error::other(crate::i18n::text(
                    "Недопустимый раздел недавних файлов.",
                )));
            }
            Self::Run => "RunMRU".into(),
            Self::TypedPaths => "TypedPaths".into(),
            Self::Search => "WordWheelQuery".into(),
        };
        Ok(format!(r"{EXPLORER}\{tail}"))
    }

    fn includes(&self, value: &Value) -> bool {
        let name = value.name.to_ascii_lowercase();
        let index = |name: &str| !name.is_empty() && name.bytes().all(|b| b.is_ascii_digit());
        match self {
            Self::Recent(_) | Self::Search => {
                value.kind == 3 && (name == "mrulistex" || index(&name))
            }
            Self::Run => {
                value.kind == 1
                    && (name == "mrulist"
                        || (name.len() == 1 && name.as_bytes()[0].is_ascii_lowercase()))
            }
            Self::TypedPaths => value.kind == 1 && name.strip_prefix("url").is_some_and(index),
        }
    }
}

fn extension_ok(extension: &str) -> bool {
    extension.eq_ignore_ascii_case("Folder")
        || extension.strip_prefix('.').is_some_and(|tail| {
            !tail.is_empty()
                && tail.len() < 32
                && tail
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        })
}

#[derive(Deserialize, Serialize)]
pub(super) struct Trace {
    key: Key,
    values: Vec<Value>,
}

impl Trace {
    pub(super) fn category(&self) -> Category {
        match self.key {
            Key::Recent(_) => Category::Recent,
            _ => Category::Explorer,
        }
    }

    pub(super) fn label(&self) -> String {
        localized_format!(
            r"HKCU\{} · параметров: {}",
            self.key.path().unwrap_or_default(),
            self.values.len()
        )
    }
}

fn values(key: &RegKey, kind: &Key) -> io::Result<Vec<Value>> {
    let mut values = Vec::new();
    let mut bytes = 0usize;
    for (i, item) in key.enum_values().enumerate() {
        if i == MAX_VALUES {
            return Err(io::Error::other(crate::i18n::text(
                "Слишком много параметров в разделе.",
            )));
        }
        let (name, raw) = item?;
        let value = Value::from_raw(name, raw);
        if kind.includes(&value) {
            bytes = bytes.saturating_add(value.bytes.len());
            if value.bytes.len() > MAX_VALUE_BYTES || bytes > MAX_BACKUP as usize / 4 {
                return Err(io::Error::other(crate::i18n::text(
                    "Слишком большой объём параметров в разделе.",
                )));
            }
            values.push(value);
        }
    }
    values.sort_unstable_by(|left, right| left.name.cmp(&right.name));
    Ok(values)
}

pub(super) fn scan(
    selected: &[Category],
    stop: &AtomicBool,
    notes: &mut Vec<String>,
) -> Vec<Trace> {
    let mut keys = Vec::new();
    if selected.contains(&Category::Recent) {
        keys.push(Key::Recent(None));
        if let Ok(root) = registry_values::open_path(HKCU, &format!(r"{EXPLORER}\RecentDocs")) {
            for (index, entry) in root.enum_keys().enumerate() {
                if stop.load(Ordering::Relaxed) || index == MAX_RECENT_TYPES {
                    push_note(
                        notes,
                        crate::i18n::text("Проверка типов недавних документов ограничена.").into(),
                    );
                    break;
                }
                match entry {
                    Ok(name) if extension_ok(&name) => keys.push(Key::Recent(Some(name))),
                    Ok(_) => (),
                    Err(error) => {
                        push_note(notes, error.to_string());
                        break;
                    }
                }
            }
        }
    }
    if selected.contains(&Category::Explorer) {
        keys.extend([Key::Run, Key::TypedPaths, Key::Search]);
    }
    let mut result = Vec::new();
    for key in keys {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let Ok(path) = key.path() else { continue };
        match registry_values::open_path(HKCU, &path).and_then(|handle| values(&handle, &key)) {
            Ok(values) if !values.is_empty() => result.push(Trace { key, values }),
            Ok(_) => (),
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => push_note(notes, format!(r"HKCU\{path}: {error}")),
        }
    }
    result
}

#[derive(Deserialize, Serialize)]
struct Backup<T> {
    version: u32,
    traces: T,
}

pub(super) fn directory() -> io::Result<PathBuf> {
    registry_values::backup_directory("privacy-backups")
}

fn transacted(tx: &Transaction, kind: &Key) -> io::Result<RegKey> {
    let path = kind.path()?;
    let (parent, name) = path
        .rsplit_once('\\')
        .ok_or_else(|| io::Error::other(crate::i18n::text("Путь недоступен.")))?;
    let parent = registry_values::open_path(HKCU, parent)?;
    open_physical(&parent, name)?;
    tx.key(&parent, &native_name(&parent)?, name)
}

pub(super) fn remove(traces: &[Trace]) -> io::Result<usize> {
    let tx = Transaction::new()?;
    let mut count = 0;
    let mut handles = Vec::new();
    for trace in traces {
        let key = transacted(&tx, &trace.key)?;
        if values(&key, &trace.key)? != trace.values {
            return Err(io::Error::other(crate::i18n::text(
                "История изменилась. Проверьте её снова.",
            )));
        }
        handles.push(key);
    }
    registry_values::save(&directory()?, &Backup { version: 1, traces }, MAX_BACKUP)?;
    for (trace, key) in traces.iter().zip(handles) {
        for value in &trace.values {
            key.delete_value(&value.name)?;
            count += 1;
        }
    }
    tx.commit()?;
    Ok(count)
}

pub(super) fn restore(path: &Path) -> io::Result<usize> {
    let directory = directory()?;
    if !registry_values::backups(&directory)?
        .iter()
        .any(|backup| platform::contains(backup, path) && platform::contains(path, backup))
    {
        return Err(io::Error::other(crate::i18n::text(
            "Выберите копию из списка DiskReview.",
        )));
    }
    let Backup { version, traces } = registry_values::read::<Backup<Vec<Trace>>>(path, MAX_BACKUP)?;
    if version != 1 || traces.is_empty() || traces.len() > MAX_RECENT_TYPES + 4 {
        return Err(io::Error::other(crate::i18n::text(
            "Нераспознанная резервная копия.",
        )));
    }
    let tx = Transaction::new()?;
    let mut branches = BTreeSet::new();
    let mut count = 0;
    for trace in traces {
        if !branches.insert(trace.key.path()?.to_ascii_lowercase())
            || trace.values.is_empty()
            || trace.values.len() > MAX_VALUES
        {
            return Err(io::Error::other(crate::i18n::text(
                "Копия содержит недопустимый раздел.",
            )));
        }
        let key = transacted(&tx, &trace.key)?;
        if !values(&key, &trace.key)?.is_empty() {
            return Err(io::Error::other(crate::i18n::text(
                "Появилась новая история. Восстановление остановлено.",
            )));
        }
        let mut names = BTreeSet::new();
        for value in trace.values {
            if !trace.key.includes(&value)
                || value.bytes.len() > MAX_VALUE_BYTES
                || !names.insert(value.name.to_ascii_lowercase())
            {
                return Err(io::Error::other(crate::i18n::text(
                    "Копия содержит недопустимый параметр.",
                )));
            }
            match key.get_raw_value(&value.name) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                _ => {
                    return Err(io::Error::other(crate::i18n::text(
                        "Параметр уже существует или недоступен.",
                    )));
                }
            }
            value.write(&key)?;
            count += 1;
        }
    }
    tx.commit()?;
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_named_mru_slots_and_safe_recent_types_are_allowed() {
        let value = |name: &str, kind| Value {
            name: name.into(),
            kind,
            bytes: vec![],
        };
        assert!(Key::Run.includes(&value("a", 1)));
        assert!(!Key::Run.includes(&value("a", 3)));
        assert!(!Key::Run.includes(&value("Other", 1)));
        assert!(Key::TypedPaths.includes(&value("url12", 1)));
        assert!(Key::Search.includes(&value("MRUListEx", 3)));
        assert!(Key::Recent(Some(".abc".into())).path().is_ok());
        assert!(Key::Recent(Some(".abc\\Other".into())).path().is_err());
    }
}
