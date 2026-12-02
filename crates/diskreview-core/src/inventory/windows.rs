use super::{Application, Backup, Inventory, MsiProduct, date_text};
use crate::maintenance::windows;
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use time::{Date, OffsetDateTime};
use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};
use winreg::{RegKey, enums::*};

const BASE: &str = r"Software\Microsoft\Windows\CurrentVersion";

fn compact_date(raw: &str) -> Option<Date> {
    if raw.len() != 8 || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let year = raw[..4].parse().ok()?;
    let month = raw[4..6].parse::<u8>().ok()?.try_into().ok()?;
    let day = raw[6..].parse().ok()?;
    Date::from_calendar_date(year, month, day).ok()
}

pub fn apps(stop: &AtomicBool, result: &mut Inventory) {
    let now = OffsetDateTime::now_utc();
    let history = history(now, &mut result.notes);
    let mut seen = HashSet::new();
    for hive in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        let hive = RegKey::predef(hive);
        for view in [KEY_WOW64_64KEY, KEY_WOW64_32KEY] {
            let key =
                match hive.open_subkey_with_flags(format!(r"{BASE}\Uninstall"), KEY_READ | view) {
                    Ok(key) => key,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(error) => {
                        result.notes.push(localized_format!(
                            "Часть списка установленных приложений недоступна. {error}",
                            error = error
                        ));
                        continue;
                    }
                };
            for subkey in key.enum_keys().take(8192).flatten() {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                let Ok(entry) = key.open_subkey_with_flags(&subkey, KEY_READ | view) else {
                    continue;
                };
                let Ok(name) = entry.get_value::<String, _>("DisplayName") else {
                    continue;
                };
                if name.trim().is_empty()
                    || entry.get_value::<u32, _>("SystemComponent").unwrap_or(0) != 0
                    || entry
                        .get_value::<String, _>("ParentKeyName")
                        .is_ok_and(|value| !value.is_empty())
                {
                    continue;
                }
                let icon = entry
                    .get_value::<String, _>("DisplayIcon")
                    .unwrap_or_default();
                let image = PathBuf::from(windows::expand(&strip_icon_index(&icon)));
                let version = entry
                    .get_value::<String, _>("DisplayVersion")
                    .unwrap_or_default();
                let code = (entry.get_value::<u32, _>("WindowsInstaller").unwrap_or(0) == 1
                    && windows::valid_product(&subkey, &name))
                .then_some(subkey);
                if !seen.insert((name.clone(), version.clone(), image.clone(), code.clone())) {
                    continue;
                }
                let activity = history
                    .get(&image.to_string_lossy().to_lowercase())
                    .copied();
                let location = PathBuf::from(windows::expand(
                    &entry
                        .get_value::<String, _>("InstallLocation")
                        .unwrap_or_default(),
                ));
                let path = [location, image.clone()]
                    .into_iter()
                    .find(|p| p.is_absolute());
                let detail = if activity.is_some() {
                    crate::i18n::text(
                        "Последняя отметка запуска по UserAssist текущего пользователя.",
                    )
                } else {
                    crate::i18n::text("Подтверждённая отметка запуска в UserAssist отсутствует.")
                };
                result.apps.push(Application {
                    name: name.clone(),
                    detail: if version.is_empty() {
                        detail.into()
                    } else {
                        localized_format!(
                            "Версия {version}. {detail}",
                            version = version,
                            detail = detail
                        )
                    },
                    activity,
                    path,
                    msi: code.map(|code| MsiProduct { code, name, image }),
                });
            }
        }
    }
}

fn strip_icon_index(value: &str) -> String {
    let path = value
        .rsplit_once(',')
        .filter(|(_, index)| index.trim().parse::<i32>().is_ok())
        .map_or(value, |(path, _)| path);
    path.trim().trim_matches('"').into()
}

fn history(now: OffsetDateTime, notes: &mut Vec<String>) -> HashMap<String, OffsetDateTime> {
    let key = RegKey::predef(HKEY_CURRENT_USER).open_subkey(format!(
        r"{BASE}\Explorer\UserAssist\{{CEBFF5CD-ACE2-4F4F-9178-9926F41749EA}}\Count"
    ));
    let key = match key {
        Ok(key) => key,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return HashMap::new(),
        Err(e) => {
            notes.push(localized_format!("История запусков недоступна. {e}", e = e));
            return HashMap::new();
        }
    };
    let mut history = HashMap::<_, OffsetDateTime>::new();
    for (name, value) in key.enum_values().take(16384).flatten() {
        if value.bytes.len() != 72 {
            continue;
        }
        let ticks = u64::from_le_bytes(value.bytes[60..68].try_into().unwrap());
        let Some(seconds) = (ticks / 10_000_000).checked_sub(11_644_473_600) else {
            continue;
        };
        let Some(date) = OffsetDateTime::from_unix_timestamp(seconds as i64)
            .ok()
            .filter(|date| *date <= now)
        else {
            continue;
        };
        let decoded = rot13(&name);
        let mut image = decoded.clone();
        if let Some((key, tail)) = decoded.split_once('\\') {
            let var = match key.to_ascii_lowercase().as_str() {
                "{905e63b6-c1bf-494e-b29c-65b732d3d21a}" => Some("ProgramW6432"),
                "{7c5a40ef-a0fb-4bfc-874a-c0f2e0b9fa8e}" => Some("ProgramFiles(x86)"),
                "{f1b32785-6fba-4fcf-9d55-7b8e7f157091}" => Some("LOCALAPPDATA"),
                _ => None,
            };
            if let Some(base) = var.and_then(std::env::var_os) {
                image = PathBuf::from(base)
                    .join(tail)
                    .to_string_lossy()
                    .into_owned();
            }
        }
        let image = windows::expand(&image).to_lowercase();
        if Path::new(&image).is_absolute() && image.ends_with(".exe") {
            history
                .entry(image)
                .and_modify(|previous| *previous = (*previous).max(date))
                .or_insert(date);
        }
    }
    history
}

fn rot13(name: &str) -> String {
    name.chars()
        .map(|c| match c {
            'a'..='z' => (b'a' + ((c as u8 - b'a' + 13) % 26)) as char,
            'A'..='Z' => (b'A' + ((c as u8 - b'A' + 13) % 26)) as char,
            _ => c,
        })
        .collect()
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RestorePoint {
    description: Option<String>,
    creation_time: Option<String>,
    sequence_number: Option<u64>,
}

pub fn backups(stop: &AtomicBool, result: &mut Inventory) {
    let drives = unsafe { GetLogicalDrives() };
    for drive in 0..26 {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        if drives & (1 << drive) == 0 {
            continue;
        }
        let root = format!("{}:\\", (b'A' + drive) as char);
        if unsafe { GetDriveTypeW(windows::wide(root.as_ref()).as_ptr()) } != 3 {
            continue;
        }
        for (name, kind) in [
            ("WindowsImageBackup", crate::i18n::text("Образ системы")),
            ("FileHistory", crate::i18n::text("История файлов")),
            ("Windows.old", crate::i18n::text("Предыдущая установка")),
        ] {
            let path = Path::new(&root).join(name);
            match fs::symlink_metadata(&path) {
                Ok(metadata) if metadata.is_dir() && !crate::platform::special(&metadata) => result.backups.push(
                    Backup { name: name.into(), kind, path: Some(path),
                        detail: crate::i18n::text("Может потребоваться для восстановления. Управляется средствами Windows.").into() }),
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => result.notes.push(format!("{} · {error}", path.display())),
                _ => {}
            }
        }
    }
    let script = r#"
        $ErrorActionPreference='Stop'
        $points=@(Get-ComputerRestorePoint | Select-Object Description,CreationTime,SequenceNumber)
        ConvertTo-Json -InputObject $points -Compress
    "#;
    match windows::powershell(script, Some(std::time::Duration::from_secs(12)), Some(stop))
        .and_then(|s| serde_json::from_str::<Vec<RestorePoint>>(&s).map_err(std::io::Error::other))
    {
        Ok(points) => {
            for point in points {
                let date = point
                    .creation_time
                    .as_deref()
                    .and_then(|d| d.get(..8))
                    .unwrap_or_default();
                let date = compact_date(date).map(date_text).unwrap_or_default();
                result.backups.push(Backup {
                    name: point
                        .description
                        .unwrap_or_else(|| crate::i18n::text("Точка восстановления").into()),
                    kind: crate::i18n::text("Защита системы"),
                    detail: localized_format!(
                        "Запись № {} · {date}. Просмотр в защите системы Windows.",
                        point.sequence_number.unwrap_or_default(),
                        date = date
                    ),
                    path: None,
                });
            }
        }
        Err(error) if !stop.load(Ordering::Relaxed) => result.notes.push(localized_format!(
            "Список точек восстановления недоступен. {error}",
            error = error
        )),
        Err(_) => {}
    }
}
