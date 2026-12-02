use super::{Application, Backup, Inventory};
use directories::BaseDirs;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use time::{OffsetDateTime, UtcOffset, format_description::well_known::Rfc3339};

type History = HashMap<String, OffsetDateTime>;

pub fn apps(stop: &AtomicBool, result: &mut Inventory) {
    let Some(base) = BaseDirs::new() else {
        return;
    };
    let data = base.data_dir();
    let mut roots = vec![data.to_owned()];
    roots.extend(std::env::split_paths(
        &std::env::var_os("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into()),
    ));
    roots.extend([
        data.join("flatpak/exports/share"),
        "/var/lib/flatpak/exports/share".into(),
        "/var/lib/snapd/desktop".into(),
    ]);
    let now = OffsetDateTime::now_utc();
    let history = read_history(data, now, &mut result.notes);
    let mut seen = HashSet::new();
    for root in roots.into_iter().filter(|path| path.is_absolute()) {
        for path in children(&root.join("applications"), &mut result.notes) {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            if path
                .extension()
                .is_none_or(|extension| extension != "desktop")
            {
                continue;
            }
            let Some(id) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if !seen.insert(id.to_owned()) {
                continue;
            }
            let Ok(body) = read_limited(&path, 128 * 1024) else {
                continue;
            };
            if let Some((name, locale, exec)) = launcher(&body) {
                let activity = [
                    format!("id:{id}"),
                    format!("name:{}", name.to_lowercase()),
                    format!("name:{}", locale.to_lowercase()),
                    format!("exec:{}", executable(exec)),
                ]
                .iter()
                .filter_map(|key| history.get(key).copied())
                .max();
                result.apps.push(Application {
                    name: locale.into(),
                    detail: if activity.is_some() {
                        crate::i18n::text("Отметка в истории рабочего стола. Может относиться к открытию документа.")
                    } else {
                        crate::i18n::text("Для приложения нет отметки в доступной истории рабочего стола.")
                    }
                    .into(),
                    activity,
                    path: Some(path),
                    msi: None,
                });
            }
        }
    }
}

fn launcher(body: &str) -> Option<(&str, &str, &str)> {
    let mut entry = false;
    let mut fields = HashMap::new();
    for line in body.lines().map(str::trim) {
        if line.starts_with('[') {
            if entry {
                break;
            }
            entry = line == "[Desktop Entry]";
        } else if entry
            && !line.starts_with('#')
            && let Some((key, value)) = line.split_once('=')
        {
            fields.insert(key.trim(), value.trim());
        }
    }
    let field = |k| fields.get(k).copied().unwrap_or_default();
    let name = field("Name");
    if name.is_empty()
        || field("Type") != "Application"
        || field("Hidden").eq_ignore_ascii_case("true")
        || field("NoDisplay").eq_ignore_ascii_case("true")
    {
        return None;
    }
    let localized = field("Name[ru]");
    Some((
        name,
        if localized.is_empty() {
            name
        } else {
            localized
        },
        field("Exec"),
    ))
}

fn executable(command: &str) -> &str {
    let command = command.trim();
    let first = if let Some(quoted) = command.strip_prefix('"') {
        quoted.split_once('"').map(|(arg, _)| arg)
    } else {
        command.split_whitespace().next()
    };
    let name = first
        .and_then(|arg| Path::new(arg).file_name())
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    if matches!(
        name,
        "env" | "flatpak" | "snap" | "bash" | "sh" | "python" | "python3" | "wine"
    ) {
        ""
    } else {
        name
    }
}

fn read_history(data: &Path, now: OffsetDateTime, notes: &mut Vec<String>) -> History {
    let mut result = History::new();
    for name in ["recent-applications.xbel", "recently-used.xbel"] {
        let body = match read_limited(&data.join(name), 8 * 1024 * 1024) {
            Ok(body) => body,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => {
                notes.push(localized_format!(
                    "Не удалось прочитать {name}. {error}",
                    name = name,
                    error = error
                ));
                continue;
            }
        };
        let Ok(doc) = roxmltree::Document::parse(&body) else {
            notes.push(localized_format!(
                "Формат {name} не распознан.",
                name = name
            ));
            continue;
        };
        let mut record = |prefix: &str, value: &str, date: Option<&str>| {
            if value.is_empty() {
                return;
            }
            if let Some(date) = date
                .and_then(|value| OffsetDateTime::parse(value, &Rfc3339).ok())
                .map(|date| date.to_offset(UtcOffset::UTC))
                .filter(|date| *date <= now)
            {
                result
                    .entry(format!("{prefix}:{value}"))
                    .and_modify(|previous| *previous = (*previous).max(date))
                    .or_insert(date);
            }
        };
        if name == "recent-applications.xbel" {
            for node in doc
                .descendants()
                .filter(|node| node.has_tag_name("bookmark"))
            {
                let app = node
                    .attribute("href")
                    .and_then(|href| href.rsplit('/').next())
                    .unwrap_or_default();
                record("id", app, node.attribute("visited"));
            }
        } else {
            for node in doc
                .descendants()
                .filter(|node| node.tag_name().name() == "application")
            {
                record(
                    "name",
                    &node.attribute("name").unwrap_or_default().to_lowercase(),
                    node.attribute("modified"),
                );
                record(
                    "exec",
                    executable(
                        node.attribute("exec")
                            .unwrap_or_default()
                            .trim_matches('\''),
                    ),
                    node.attribute("modified"),
                );
            }
        }
    }
    result
}

pub fn backups(stop: &AtomicBool, result: &mut Inventory) {
    let mut roots = vec![
        (PathBuf::from("/.snapshots"), "Snapper"),
        (PathBuf::from("/timeshift/snapshots"), "Timeshift"),
        (PathBuf::from("/timeshift-btrfs/snapshots"), "Timeshift"),
        (
            PathBuf::from("/run/timeshift/backup/timeshift/snapshots"),
            "Timeshift",
        ),
        (
            PathBuf::from("/run/timeshift/backup/timeshift-btrfs/snapshots"),
            "Timeshift",
        ),
    ];
    if let Some(base) = BaseDirs::new() {
        roots.push((base.home_dir().join(".snapshots"), "Snapper"));
        if let Some(user) = base.home_dir().file_name() {
            let mut mounts = children(&Path::new("/media").join(user), &mut result.notes);
            mounts.extend(children(
                &Path::new("/run/media").join(user),
                &mut result.notes,
            ));
            mounts.extend(children(Path::new("/mnt"), &mut result.notes));
            for mount in mounts {
                roots.extend(
                    ["timeshift", "timeshift-btrfs"]
                        .map(|name| (mount.join(name).join("snapshots"), "Timeshift")),
                );
            }
        }
    }
    for process in children(Path::new("/run/timeshift"), &mut result.notes) {
        if process
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.bytes().all(|b| b.is_ascii_digit()))
        {
            roots.extend(["timeshift", "timeshift-btrfs"].map(|name| {
                (
                    process.join("backup").join(name).join("snapshots"),
                    "Timeshift",
                )
            }));
        }
    }
    let mut seen = HashSet::new();
    for (root, kind) in roots {
        for path in children(&root, &mut result.notes) {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if !snapshot_name(name, kind) {
                continue;
            }
            if let Ok(meta) = fs::symlink_metadata(&path)
                && meta.is_dir()
            {
                use std::os::unix::fs::MetadataExt;
                if seen.insert((meta.dev(), meta.ino())) {
                    result.backups.push(Backup {
                        name: name.into(),
                        kind,
                        path: Some(path),
                        detail: localized_format!(
                            "Управление снимком доступно в {kind}. Объём освобождения не рассчитан."
                        , kind = kind),
                    });
                }
            }
        }
    }
}

fn snapshot_name(name: &str, kind: &str) -> bool {
    if kind == "Snapper" {
        return !name.is_empty() && name.bytes().all(|b| b.is_ascii_digit());
    }
    name.len() == 19
        && name
            .bytes()
            .zip(b"0000-00-00_00-00-00")
            .all(|(b, &template)| {
                if template == b'0' {
                    b.is_ascii_digit()
                } else {
                    b == template
                }
            })
}

fn read_limited(path: &Path, limit: usize) -> io::Result<String> {
    let mut data = String::new();
    File::open(path)?
        .take(limit as u64 + 1)
        .read_to_string(&mut data)?;
    if data.len() > limit {
        return Err(io::Error::other(crate::i18n::text("слишком большой файл")));
    }
    Ok(data)
}

fn children(dir: &Path, notes: &mut Vec<String>) -> Vec<PathBuf> {
    if !dir.is_absolute() {
        return Vec::new();
    }
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => {
            if notes.len() < 60 {
                notes.push(format!("{} · {e}", dir.display()));
            }
            return Vec::new();
        }
    };
    entries
        .take(4096)
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launcher_localization_is_scoped_to_primary_entry() {
        assert_eq!(
            launcher(
                "[Desktop Entry]\nType=Application\nName=Editor\nName[ru]=Редактор\nExec=edit %f\n[Desktop Action X]\nName=Different"
            ),
            Some(("Editor", "Редактор", "edit %f"))
        );
        assert!(launcher("[Desktop Entry]\nType=Application\nHidden=true\nName=X").is_none());
        assert_eq!(executable("\"/opt/My Editor/bin/edit\" %f"), "edit");
        assert_eq!(executable("sh -c arbitrary"), "");
    }

    #[test]
    fn snapshot_names_distinguish_supported_layouts() {
        assert!(snapshot_name("2026-11-28_15-03-19", "Timeshift"));
        assert!(!snapshot_name("2026-11-28T15-03-19", "Timeshift"));
        assert!(snapshot_name("12", "Snapper"));
        assert!(!snapshot_name("config", "Snapper"));
    }
}
