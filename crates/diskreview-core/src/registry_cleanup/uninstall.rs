use super::super::{RegistryEntry, UninstallRegistration, UninstallValue};
use super::{allowed_root, definitely_missing};
use crate::platform;
use std::borrow::Cow;
use std::path::{Path, PathBuf};
use winreg::{RegKey, RegValue, enums::*};

pub(super) const REGISTRY_PATH: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall";
const KNOWN_VALUES: &[&str] = &[
    "DisplayName",
    "DisplayVersion",
    "Publisher",
    "DisplayIcon",
    "InstallDate",
    "InstallLocation",
    "InstallSource",
    "UninstallString",
    "QuietUninstallString",
    "EstimatedSize",
    "NoModify",
    "NoRepair",
    "URLInfoAbout",
    "URLUpdateInfo",
    "HelpLink",
];

pub(super) fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 160
        && !name.starts_with('{')
        && name.trim() == name
        && !name.ends_with('.')
        && !name
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '\\' | '/' | ':' | '*'))
}

pub(super) fn stale_entry(key: &RegKey, name: &str, roots: &[PathBuf]) -> Option<RegistryEntry> {
    if !valid_name(name) {
        return None;
    }
    let info = key.query_info().ok()?;
    if info.sub_keys != 0 || info.values as usize > KNOWN_VALUES.len() || info.max_value_len > 4096
    {
        return None;
    }
    let mut values = key
        .enum_values()
        .map(|value| {
            let (name, raw) = value.ok()?;
            let code = match raw.vtype {
                REG_SZ => 1,
                REG_EXPAND_SZ => 2,
                REG_DWORD => 4,
                _ => return None,
            };
            Some(UninstallValue {
                name,
                code,
                bytes: raw.bytes.into_owned(),
            })
        })
        .collect::<Option<Vec<_>>>()?;
    values.sort_by(|a, b| a.name.cmp(&b.name));
    let (title, install, exe) = evidence(&values, roots)?;
    let anchor = allowed_root(roots, exe.file_name()?.to_str()?, &exe)?;
    if !definitely_missing(anchor, &install) || !definitely_missing(anchor, &exe) {
        return None;
    }
    Some(RegistryEntry {
        name: name.into(),
        path: exe,
        reference: None,
        uninstall: Some(UninstallRegistration { title, values }),
    })
}

pub(super) fn valid_backup(entry: &RegistryEntry, roots: &[PathBuf]) -> bool {
    let Some(registration) = &entry.uninstall else {
        return false;
    };
    valid_name(&entry.name)
        && evidence(&registration.values, roots)
            .is_some_and(|(title, _, exe)| title == registration.title && exe == entry.path)
}

pub(super) fn raw(value: &UninstallValue) -> Option<RegValue<'_>> {
    let kind = match value.code {
        1 | 2 if utf16_text(&value.bytes).is_some() => {
            if value.code == 1 {
                REG_SZ
            } else {
                REG_EXPAND_SZ
            }
        }
        4 if value.bytes.len() == 4 => REG_DWORD,
        _ => return None,
    };
    Some(RegValue {
        vtype: kind,
        bytes: Cow::Borrowed(&value.bytes),
    })
}

fn evidence(values: &[UninstallValue], roots: &[PathBuf]) -> Option<(String, PathBuf, PathBuf)> {
    if values.is_empty() || values.len() > KNOWN_VALUES.len() {
        return None;
    }
    let mut names = std::collections::HashSet::new();
    for value in values {
        if !KNOWN_VALUES
            .iter()
            .any(|name| value.name.eq_ignore_ascii_case(name))
            || !names.insert(value.name.to_ascii_lowercase())
            || value.bytes.len() > 4096
            || raw(value).is_none()
        {
            return None;
        }
    }
    let text = |name: &str| {
        let v = values
            .iter()
            .find(|value| value.name.eq_ignore_ascii_case(name))?;
        (v.code == 1).then(|| utf16_text(&v.bytes)).flatten()
    };
    let title = text("DisplayName")?;
    if title.trim().is_empty() || title.contains('\0') || title.len() > 160 {
        return None;
    }
    let install = PathBuf::from(text("InstallLocation")?);
    let exe = executable(&text("UninstallString")?)?;
    let root = allowed_root(roots, exe.file_name()?.to_str()?, &exe)?;
    if !platform::contains(&install, &exe)
        || !platform::contains(root, &install)
        || crate::scan::same_location(root, &install)
        || !platform::valid_path(&install)
        || crate::scan::same_location(&install, &exe)
    {
        return None;
    }
    Some((title, install, exe))
}

fn executable(command: &str) -> Option<PathBuf> {
    if let Some(quoted) = command.strip_prefix('"') {
        let (exe, args) = quoted.split_once('"')?;
        if !args.is_empty() && !args.starts_with(char::is_whitespace) {
            return None;
        }
        Some(PathBuf::from(exe))
    } else {
        let exe = command.split_whitespace().next()?;
        // An unquoted path with spaces is ambiguous. The first token must be an executable.
        Path::new(exe)
            .extension()?
            .to_str()?
            .eq_ignore_ascii_case("exe")
            .then(|| PathBuf::from(exe))
    }
}

pub(super) fn utf16_text(bytes: &[u8]) -> Option<String> {
    if !bytes.len().is_multiple_of(2) {
        return None;
    }
    let mut text: Vec<_> = bytes
        .chunks_exact(2)
        .map(|unit| u16::from_le_bytes([unit[0], unit[1]]))
        .collect();
    if text.pop()? != 0 || text.contains(&0) {
        return None;
    }
    String::from_utf16(&text).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_ambiguous_unquoted_uninstallers() {
        assert!(executable(r"C:\Program Files\Demo\uninstall.exe /s").is_none());
        assert!(executable(r#""C:\Program Files\Demo\uninstall.exe" /s"#).is_some());
        assert!(executable(r#""C:\Demo\uninstall.exe"/s"#).is_none());
    }
}
