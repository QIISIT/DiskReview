//! Scoped before/after observation for a user-supervised Windows installation.

use crate::{
    operations, platform,
    registry_cleanup::windows::Transaction,
    registry_editor,
    registry_snapshot::{self, RegistryPath, Snapshot, compare_names, describe, value_name},
    registry_values::{self, Value},
    scan::{self, FileStamp},
    state::State,
};
use directories::BaseDirs;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

const MAX_ENTRIES: usize = 8_000;
const MAX_DEPTH: usize = 40;
const MAX_REPORT: u64 = 32 * 1024 * 1024;

pub struct Watch {
    folder: Option<PathBuf>,
    registry: Option<String>,
    files: Files,
    keys: Option<Snapshot>,
    dedicated: bool,
}

#[derive(Default)]
struct Files {
    entries: BTreeMap<PathBuf, FileStamp>,
    directories: BTreeSet<PathBuf>,
    anchor: Option<platform::Identity>,
    root: Option<platform::Identity>,
    skipped: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
enum Kind {
    Added,
    Changed,
    Removed,
}

impl Kind {
    fn label(self) -> &'static str {
        match self {
            Self::Added => crate::i18n::text("Добавлено"),
            Self::Changed => crate::i18n::text("Изменено"),
            Self::Removed => crate::i18n::text("Удалено"),
        }
    }
}

#[derive(Deserialize, Serialize)]
enum Target {
    File(PathBuf, Option<FileStamp>),
    Folder(PathBuf),
    Key(String),
    Value {
        path: String,
        before: Option<Value>,
        after: Option<Value>,
    },
}

#[derive(Deserialize, Serialize)]
pub struct Change {
    kind: Kind,
    target: Target,
    cleanup: bool,
}

impl Change {
    pub fn label(&self) -> String {
        let target = match &self.target {
            Target::File(path, _) | Target::Folder(path) => path.display().to_string(),
            Target::Key(path) => path.clone(),
            Target::Value {
                path,
                before,
                after,
            } => {
                let Some(value) = after.as_ref().or(before.as_ref()) else {
                    return path.clone();
                };
                let data = match (before, after) {
                    (Some(before), Some(after)) => {
                        format!("{} → {}", describe(before), describe(after))
                    }
                    _ => describe(value),
                };
                format!("{path} · {} · {data}", value_name(&value.name))
            }
        };
        format!("{} · {target}", self.kind.label())
    }

    pub fn can_clean(&self) -> bool {
        self.kind == Kind::Added && self.cleanup
    }
}

#[derive(Deserialize, Serialize)]
pub struct Report {
    version: u32,
    folder: Option<PathBuf>,
    registry: Option<String>,
    skipped: usize,
    pub changes: Vec<Change>,
}

impl Report {
    pub fn status(&self) -> String {
        localized_format!(
            "Изменений: {}. Пропущено специальных записей: {}.",
            self.changes.len(),
            self.skipped
        )
    }
}

pub fn start(
    folder: &str,
    registry: &str,
    dedicated: bool,
    stop: &AtomicBool,
) -> Result<Watch, String> {
    let run = || -> io::Result<Watch> {
        let folder = (!folder.trim().is_empty()).then(|| PathBuf::from(folder.trim()));
        let registry = (!registry.trim().is_empty())
            .then(|| RegistryPath::parse(registry))
            .transpose()?
            .map(|path| path.label());
        if folder.is_none() && registry.is_none() {
            return Err(io::Error::other(crate::i18n::text(
                "Укажите папку, ветку реестра или оба пути.",
            )));
        }
        let files = read_files(folder.as_deref(), stop)?;
        let keys = read_registry(registry.as_deref(), stop)?;
        Ok(Watch {
            folder,
            registry,
            files,
            keys,
            dedicated,
        })
    };
    run().map_err(|error| error.to_string())
}

pub fn finish(watch: &Watch, stop: &AtomicBool) -> Result<Report, String> {
    let run = || -> io::Result<Report> {
        let after_files = read_files(watch.folder.as_deref(), stop)?;
        let after_keys = read_registry(watch.registry.as_deref(), stop)?;
        let mut changes = Vec::new();
        let isolated_files = watch.dedicated
            && watch.files.entries.is_empty()
            && watch.files.directories.len() <= 1
            && watch.files.anchor == after_files.anchor
            && watch
                .files
                .root
                .as_ref()
                .is_none_or(|root| after_files.root.as_ref() == Some(root))
            && watch.files.skipped == 0
            && after_files.skipped == 0;
        for (path, before) in &watch.files.entries {
            match after_files.entries.get(path) {
                None => changes.push(Change {
                    kind: Kind::Removed,
                    target: Target::File(path.clone(), None),
                    cleanup: false,
                }),
                Some(after) if after != before => changes.push(Change {
                    kind: Kind::Changed,
                    target: Target::File(path.clone(), None),
                    cleanup: false,
                }),
                _ => (),
            }
        }
        for (path, after) in &after_files.entries {
            if !watch.files.entries.contains_key(path) {
                changes.push(Change {
                    kind: Kind::Added,
                    target: Target::File(path.clone(), Some(after.clone())),
                    cleanup: isolated_files,
                });
            }
        }

        for (difference, kind) in [
            (
                watch.files.directories.difference(&after_files.directories),
                Kind::Removed,
            ),
            (
                after_files.directories.difference(&watch.files.directories),
                Kind::Added,
            ),
        ] {
            changes.extend(difference.map(|path| Change {
                kind,
                target: Target::Folder(path.clone()),
                cleanup: false,
            }));
        }
        let old_keys = watch
            .keys
            .as_ref()
            .map_or(&[][..], |snapshot| snapshot.keys.as_slice());
        let new_keys = after_keys
            .as_ref()
            .map_or(&[][..], |snapshot| snapshot.keys.as_slice());
        let isolated_registry = watch.dedicated
            && old_keys.len() <= 1
            && old_keys.iter().all(|key| key.values.is_empty());
        for old in old_keys {
            match new_keys.binary_search_by(|new| compare_names(&new.path, &old.path)) {
                Ok(index) => compare_values(
                    &new_keys[index].path,
                    &old.values,
                    &new_keys[index].values,
                    isolated_registry,
                    &mut changes,
                ),
                Err(_) => {
                    changes.push(Change {
                        kind: Kind::Removed,
                        target: Target::Key(old.path.clone()),
                        cleanup: false,
                    });
                    compare_values(&old.path, &old.values, &[], false, &mut changes);
                }
            }
        }
        for new in new_keys {
            if old_keys
                .binary_search_by(|old| compare_names(&old.path, &new.path))
                .is_err()
            {
                changes.push(Change {
                    kind: Kind::Added,
                    target: Target::Key(new.path.clone()),
                    cleanup: false,
                });
                compare_values(&new.path, &[], &new.values, isolated_registry, &mut changes);
            }
        }
        if stop.load(Relaxed) {
            return Err(io::Error::other(crate::i18n::text(
                "Сравнение установки остановлено.",
            )));
        }
        let report = Report {
            version: 1,
            folder: watch.folder.clone(),
            registry: watch.registry.clone(),
            skipped: watch.files.skipped + after_files.skipped,
            changes,
        };
        registry_values::save(&report_directory()?, &report, MAX_REPORT)?;
        Ok(report)
    };
    run().map_err(|error| error.to_string())
}

fn compare_values(
    path: &str,
    old: &[Value],
    new: &[Value],
    isolated: bool,
    changes: &mut Vec<Change>,
) {
    for before in old {
        let current = new
            .binary_search_by(|value| compare_names(&value.name, &before.name))
            .ok()
            .map(|i| &new[i]);
        let kind = match current {
            Some(after) if after.kind == before.kind && after.bytes == before.bytes => continue,
            Some(_) => Kind::Changed,
            None => Kind::Removed,
        };
        changes.push(Change {
            kind,
            target: Target::Value {
                path: path.into(),
                before: Some(before.clone()),
                after: current.cloned(),
            },
            cleanup: false,
        });
    }
    let editable =
        RegistryPath::parse(path).is_ok_and(|path| registry_editor::editable_path(&path));
    for after in new {
        if old
            .binary_search_by(|before| compare_names(&before.name, &after.name))
            .is_err()
        {
            changes.push(Change {
                kind: Kind::Added,
                target: Target::Value {
                    path: path.into(),
                    before: None,
                    after: Some(after.clone()),
                },
                cleanup: isolated && editable,
            });
        }
    }
}

fn validate_folder(root: &Path) -> io::Result<()> {
    let base = BaseDirs::new()
        .ok_or_else(|| io::Error::other(crate::i18n::text("Профиль Windows недоступен.")))?;
    let home = base.home_dir();
    let profile_app = base.data_local_dir().join("DiskReview");
    if !platform::valid_path(root)
        || scan::same_location(root, home)
        || !platform::contains(home, root)
        || platform::contains(&profile_app, root)
        || platform::contains(root, &profile_app)
    {
        return Err(io::Error::other(crate::i18n::text(
            "Укажите отдельную папку внутри профиля Windows.",
        )));
    }
    let parent = root
        .parent()
        .ok_or_else(|| io::Error::other(crate::i18n::text("Нет родительской папки.")))?;
    platform::checked_directory(parent)
}

fn read_files(root: Option<&Path>, stop: &AtomicBool) -> io::Result<Files> {
    let Some(root) = root else {
        return Ok(Files::default());
    };
    validate_folder(root)?;
    let mut result = Files {
        anchor: root
            .parent()
            .map(platform::directory_identity)
            .transpose()?,
        ..Files::default()
    };
    match platform::checked_directory(root) {
        Ok(()) => (),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(result),
        Err(error) => return Err(error),
    }
    let mut pending = vec![(root.to_path_buf(), 0)];
    let mut seen = 0;
    let root_id = platform::directory_identity(root)?;
    let volume = root_id.volume;
    result.root = Some(root_id);
    while let Some((directory, depth)) = pending.pop() {
        if stop.load(Relaxed) {
            return Err(io::Error::other(crate::i18n::text(
                "Чтение папки остановлено.",
            )));
        }
        if depth > MAX_DEPTH {
            return Err(too_large());
        }
        platform::checked_directory(&directory)?;
        if platform::directory_identity(&directory)?.volume != volume {
            result.skipped += 1;
            continue;
        }
        result.directories.insert(directory.clone());
        for entry in fs::read_dir(&directory)? {
            if stop.load(Relaxed) {
                return Err(io::Error::other(crate::i18n::text(
                    "Чтение папки остановлено.",
                )));
            }
            seen += 1;
            if seen > MAX_ENTRIES {
                return Err(too_large());
            }
            let path = entry?.path();
            let metadata = fs::symlink_metadata(&path)?;
            if platform::special(&metadata) {
                result.skipped += 1;
            } else if metadata.is_dir() {
                pending.push((path, depth + 1));
            } else if metadata.is_file() {
                let stamp = scan::personal_snapshot(&path)?.0.stamp();
                result.entries.insert(path, stamp);
            } else {
                result.skipped += 1;
            }
        }
    }
    Ok(result)
}

fn read_registry(branch: Option<&str>, stop: &AtomicBool) -> io::Result<Option<Snapshot>> {
    let Some(branch) = branch else {
        return Ok(None);
    };
    let path = RegistryPath::parse(branch)?;
    match path.open() {
        Ok(_) => registry_snapshot::scan_live(branch, stop).map(Some),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let (parent, _) = path.subkey.rsplit_once('\\').ok_or(error)?;
            RegistryPath {
                hive: path.hive,
                subkey: parent.into(),
            }
            .open()?;
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

fn too_large() -> io::Error {
    io::Error::other(crate::i18n::text(
        "Папка слишком велика для полного наблюдения. Выберите меньшую папку.",
    ))
}

fn report_directory() -> io::Result<PathBuf> {
    registry_values::backup_directory("install-reports")
}

pub fn latest() -> Result<Option<Report>, String> {
    let run = || -> io::Result<Option<Report>> {
        let files = registry_values::backups(&report_directory()?)?;
        let Some(path) = files.first() else {
            return Ok(None);
        };
        let report: Report = registry_values::read(path, MAX_REPORT)?;
        if report.version != 1 {
            return Err(io::Error::other(crate::i18n::text(
                "Нераспознанный отчёт установки.",
            )));
        }
        Ok(Some(report))
    };
    run().map_err(|error| error.to_string())
}

pub struct Review {
    folder: Option<PathBuf>,
    registry: Option<String>,
    change: Change,
}

pub fn prepare(report: &Report, index: usize) -> Option<Review> {
    let change = report.changes.get(index)?;
    if !change.can_clean() {
        return None;
    }
    let target = match &change.target {
        Target::File(path, Some(stamp)) => Target::File(path.clone(), Some(stamp.clone())),
        Target::Value {
            path,
            before: None,
            after: Some(value),
        } => Target::Value {
            path: path.clone(),
            before: None,
            after: Some(value.clone()),
        },
        _ => return None,
    };
    Some(Review {
        folder: report.folder.clone(),
        registry: report.registry.clone(),
        change: Change {
            kind: change.kind,
            target,
            cleanup: true,
        },
    })
}

impl Review {
    pub fn paths_requiring_confirmation(&self) -> Vec<PathBuf> {
        match &self.change.target {
            Target::File(path, Some(_)) => vec![path.clone()],
            _ => Vec::new(),
        }
    }

    pub fn file_totals(&self) -> (usize, u64) {
        match &self.change.target {
            Target::File(_, Some(stamp)) => (1, stamp.size),
            _ => (0, 0),
        }
    }
}

pub fn clean(
    review: Review,
    stop: &AtomicBool,
    mode: operations::RemovalMode,
) -> Result<String, String> {
    if stop.load(Relaxed) {
        return Err(crate::i18n::text("Операция остановлена.").into());
    }
    match review.change.target {
        Target::File(path, Some(expected)) => {
            let folder = review
                .folder
                .ok_or(crate::i18n::text("Папка наблюдения недоступна."))?;
            validate_folder(&folder).map_err(|error| error.to_string())?;
            if !platform::contains(&folder, &path) || scan::same_location(&folder, &path) {
                return Err(crate::i18n::text("Файл вне папки наблюдения.").into());
            }
            let file =
                operations::prepare_personal_file(&path).map_err(|error| error.to_string())?;
            if file.stamp() != expected {
                return Err(crate::i18n::text("Файл изменился со времени наблюдения.").into());
            }
            let batch = operations::remove_personal_file(&file, stop, mode)?;
            let item = batch.items.first().ok_or("Перенос остановлен.")?;
            if !matches!(
                item.outcome,
                operations::Outcome::Moved | operations::Outcome::Deleted
            ) {
                return Err(item.message.clone());
            }
            Ok(item.message.clone())
        }
        Target::Value {
            path,
            before: None,
            after: Some(value),
        } => {
            let scope = review
                .registry
                .ok_or(crate::i18n::text("Ветка наблюдения недоступна."))?;
            if !registry_contains(&scope, &path) {
                return Err(crate::i18n::text("Значение вне ветки наблюдения.").into());
            }
            remove_value(&path, &value).map_err(|error| error.to_string())?;
            Ok(
                crate::i18n::text(
                    "Значение сохранено в копии и удалено. Копию можно восстановить.",
                )
                .into(),
            )
        }
        _ => Err(crate::i18n::text("Этот объект доступен для просмотра.").into()),
    }
}

fn registry_contains(parent: &str, child: &str) -> bool {
    let mut child = child.split('\\');
    parent.split('\\').all(|part| {
        child
            .next()
            .is_some_and(|next| compare_names(part, next) == Ordering::Equal)
    })
}

#[derive(Deserialize, Serialize)]
struct Backup {
    path: String,
    value: Value,
}

fn backup_directory() -> io::Result<PathBuf> {
    registry_values::backup_directory("install-registry-backups")
}

fn remove_value(path: &str, expected: &Value) -> io::Result<()> {
    let state = State::open().map_err(|error| io::Error::other(error.to_string()))?;
    let _lock = state
        .cleanup_lock()
        .map_err(|error| io::Error::other(error.to_string()))?;
    let parsed = RegistryPath::parse(path)?;
    let tx = Transaction::new()?;
    {
        let key = registry_editor::transaction_key(&tx, &parsed)?;
        let current = Value::from_raw(expected.name.clone(), key.get_raw_value(&expected.name)?);
        if current != *expected {
            return Err(io::Error::other(crate::i18n::text(
                "Параметр изменился со времени наблюдения.",
            )));
        }
        registry_values::save(
            &backup_directory()?,
            &Backup {
                path: path.into(),
                value: current,
            },
            MAX_REPORT,
        )?;
        key.delete_value(&expected.name)?;
    }
    tx.commit()
}

pub fn backups() -> Result<Vec<PathBuf>, String> {
    backup_directory()
        .and_then(|dir| registry_values::backups(&dir))
        .map_err(|error| error.to_string())
}

pub fn restore(backup: &Path) -> Result<String, String> {
    let run = || -> io::Result<()> {
        let state = State::open().map_err(|error| io::Error::other(error.to_string()))?;
        let _lock = state
            .cleanup_lock()
            .map_err(|error| io::Error::other(error.to_string()))?;
        let dir = backup_directory()?;
        if !registry_values::backups(&dir)?
            .iter()
            .any(|file| scan::same_location(file, backup))
        {
            return Err(io::Error::other(crate::i18n::text(
                "Выберите копию из списка.",
            )));
        }
        let backup: Backup = registry_values::read(backup, MAX_REPORT)?;
        let path = RegistryPath::parse(&backup.path)?;
        let tx = Transaction::new()?;
        {
            let key = registry_editor::transaction_key(&tx, &path)?;
            match key.get_raw_value(&backup.value.name) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                Ok(_) => {
                    return Err(io::Error::other(crate::i18n::text(
                        "Параметр уже существует.",
                    )));
                }
                Err(error) => return Err(error),
            }
            backup.value.write(&key)?;
        }
        tx.commit()
    };
    run()
        .map(|()| crate::i18n::text("Параметр реестра восстановлен.").into())
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_created_values_in_dedicated_editable_scope_can_be_cleaned() {
        let value = |name: &str, n| Value {
            name: name.into(),
            kind: 3,
            bytes: vec![n],
        };
        let old = [value("Changed", 1), value("Removed", 1)];
        let new = [value("added", 1), value("changed", 2)];
        let mut changes = Vec::new();
        compare_values(r"HKCU\Software\Test", &old, &new, true, &mut changes);
        assert_eq!(changes.len(), 3);
        assert_eq!(changes.iter().filter(|item| item.can_clean()).count(), 1);
        changes.clear();
        compare_values(r"HKCU\Software\Policies", &old, &new, true, &mut changes);
        assert!(changes.iter().all(|item| !item.can_clean()));
    }

    #[test]
    fn registry_scope_requires_a_component_boundary() {
        assert!(registry_contains(
            r"HKCU\Software\App",
            r"hkcu\software\app\Settings"
        ));
        assert!(!registry_contains(
            r"HKCU\Software\App",
            r"HKCU\Software\App2"
        ));
    }
}
