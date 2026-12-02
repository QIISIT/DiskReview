//! Exact value schemas used by cleanup. Free-form registry editor permissions are independent.
use super::{Transaction, definitely_missing, native_name, open_physical, uninstall::utf16_text};
use crate::registry_cleanup::{Category, Reference, RegistryEntry};
use crate::{platform, registry_values::open_path};
use std::io;
use std::path::{Component, Path, PathBuf, Prefix};
use winreg::{HKCU, HKLM, RegKey};

const CLASSES: &str = r"Software\Classes";
pub(super) const SHARED: &str = r"Software\Microsoft\Windows\CurrentVersion\SharedDLLs";
const MUI: &str = r"Software\Classes\Local Settings\Software\Microsoft\Windows\Shell\MuiCache";
const TYPED: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\TypedPaths";

fn simple_class(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.contains('.')
        && s.split('.').all(|part| {
            !part.is_empty()
                && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                && !part.to_ascii_lowercase().starts_with("run")
                && !matches!(
                    part.to_ascii_lowercase().as_str(),
                    "services" | "drivers" | "boot" | "winlogon" | "policies" | "security"
                )
        })
}
fn guid(s: &str) -> bool {
    let Some(s) = s.strip_prefix('{').and_then(|v| v.strip_suffix('}')) else {
        return false;
    };
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
}
fn extension(s: &str) -> bool {
    s.strip_prefix('.').is_some_and(|x| {
        !x.is_empty() && x.len() <= 16 && x.bytes().all(|b| b.is_ascii_alphanumeric())
    })
}
fn key_path(c: Category, child: &str) -> Option<String> {
    match c {
        Category::TypedPaths if child.is_empty() => Some(TYPED.into()),
        Category::Mui if child.is_empty() => Some(MUI.into()),
        Category::SharedDlls if child.is_empty() => Some(SHARED.into()),
        Category::Associations if extension(child) => Some(format!(r"{CLASSES}\{child}")),
        Category::Associations if simple_class(child) => Some(format!(r"{CLASSES}\{child}\CurVer")),
        Category::Com if guid(child) => Some(format!(r"{CLASSES}\CLSID\{child}\InprocServer32")),
        _ => None,
    }
}
pub(super) fn program_anchor<'a>(roots: &'a [PathBuf], target: &Path) -> Option<&'a Path> {
    let raw = target.to_str()?;
    if raw.len() > 259
        || !platform::valid_path(target)
        || raw.contains('/')
        || !matches!(target.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)))
    {
        return None;
    }
    let root = roots
        .iter()
        .find(|r| platform::contains(r, target) && !crate::scan::same_location(r, target))?;
    for part in target.components().skip(root.components().count()) {
        let Component::Normal(v) = part else {
            return None;
        };
        let v = v.to_str()?;
        if v.trim() != v
            || v.ends_with('.')
            || v.chars()
                .any(|c| c.is_control() || "<>:\"|?*%~".contains(c))
        {
            return None;
        }
    }
    Some(root)
}
fn target(r: &Reference) -> Option<PathBuf> {
    let sz = || (r.kind == 1).then(|| utf16_text(&r.data)).flatten();
    let target = match r.category {
        Category::TypedPaths
            if r.value.strip_prefix("url").is_some_and(|s| {
                !s.is_empty() && s.len() <= 3 && s.bytes().all(|x| x.is_ascii_digit())
            }) =>
        {
            sz()?
        }
        Category::Mui if sz().is_some() => r
            .value
            .strip_suffix(".FriendlyAppName")
            .or_else(|| r.value.strip_suffix(".ApplicationCompany"))?
            .into(),
        Category::SharedDlls if r.kind == 4 && r.data == [0; 4] => r.value.clone(),
        Category::Com | Category::Associations if r.value.is_empty() => sz()?,
        _ => return None,
    };
    let path = PathBuf::from(target);
    let has_ext = |ext| {
        path.extension()
            .is_some_and(|v| v.eq_ignore_ascii_case(ext))
    };
    match r.category {
        Category::Mui if !has_ext("exe") => None,
        Category::Com if !(has_ext("dll") || has_ext("ocx")) => None,
        Category::SharedDlls if !has_ext("dll") => None,
        Category::Associations if !simple_class(path.to_str()?) => None,
        _ => Some(path),
    }
}
fn label(path: &str, value: &str) -> String {
    format!(
        r"HKCU\{path} [{}]",
        if value.is_empty() { "@" } else { value }
    )
}
pub(super) fn valid(entry: &RegistryEntry, roots: &[PathBuf]) -> bool {
    let Some(r) = &entry.reference else {
        return false;
    };
    let Some(key) = key_path(r.category, &r.child) else {
        return false;
    };
    !r.machine
        && r.data.len() <= 8192
        && entry.name == label(&key, &r.value)
        && target(r).as_ref() == Some(&entry.path)
        && (r.category == Category::Associations || program_anchor(roots, &entry.path).is_some())
}
fn stale(entry: &RegistryEntry, roots: &[PathBuf]) -> bool {
    if entry.category() == Category::Associations {
        // HKCR merges the machine and user views. Access errors are inconclusive.
        let Some(progid) = entry.path.to_str() else {
            return false;
        };
        [HKCU, HKLM].iter().all(|root| {
            open_path(root, &format!(r"{CLASSES}\{progid}"))
                .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
        })
    } else {
        program_anchor(roots, &entry.path).is_some_and(|r| definitely_missing(r, &entry.path))
    }
}
fn inspect(
    category: Category,
    child: &str,
    path: &str,
    key: &RegKey,
    roots: &[PathBuf],
    entries: &mut Vec<RegistryEntry>,
    cap: usize,
    stop: &std::sync::atomic::AtomicBool,
) {
    for raw in key
        .enum_values()
        .take_while(|_| !stop.load(std::sync::atomic::Ordering::Relaxed))
        .take(4096)
    {
        if entries.len() >= cap {
            break;
        }
        let Ok((value, raw)) = raw else { continue };
        if raw.bytes.len() > 8192 {
            continue;
        }
        let r = Reference {
            machine: false,
            category,
            child: child.into(),
            value,
            kind: raw.vtype as u32,
            data: raw.bytes.into_owned(),
        };
        let Some(target) = target(&r) else { continue };
        let entry = RegistryEntry {
            name: label(path, &r.value),
            path: target,
            uninstall: None,
            reference: Some(r),
        };
        if valid(&entry, roots) && stale(&entry, roots) {
            entries.push(entry);
        }
    }
}
pub(super) fn scan(
    roots: &[PathBuf],
    entries: &mut Vec<RegistryEntry>,
    stop: &std::sync::atomic::AtomicBool,
) {
    for category in [
        Category::TypedPaths,
        Category::Mui,
        Category::SharedDlls,
        Category::Associations,
        Category::Com,
    ] {
        let cap = entries.len() + 32;
        if let Some(path) = key_path(category, "") {
            if let Ok(key) = open_path(HKCU, &path) {
                inspect(category, "", &path, &key, roots, entries, cap, stop);
            }
            continue;
        }
        let parent = if category == Category::Com {
            r"Software\Classes\CLSID"
        } else {
            CLASSES
        };
        let Ok(root) = open_path(HKCU, parent) else {
            continue;
        };
        for name in root
            .enum_keys()
            .take_while(|_| !stop.load(std::sync::atomic::Ordering::Relaxed))
            .take(8192)
            .flatten()
        {
            if entries.len() >= cap {
                break;
            }
            if let Some(path) = key_path(category, &name)
                && let Ok(key) = open_path(HKCU, &path)
            {
                inspect(category, &name, &path, &key, roots, entries, cap, stop);
            }
        }
    }
}
pub(super) fn checked(
    tx: &Transaction,
    entry: &RegistryEntry,
    roots: &[PathBuf],
    restoring: bool,
) -> io::Result<RegKey> {
    let reject = || {
        io::Error::other(crate::i18n::text(
            "Запись изменилась либо не входит в разрешённую категорию.",
        ))
    };
    let r = entry.reference.as_ref().ok_or_else(reject)?;
    if !valid(entry, roots) {
        return Err(reject());
    }
    let path = key_path(r.category, &r.child).ok_or_else(reject)?;
    let (parent, leaf) = path.rsplit_once('\\').ok_or_else(reject)?;
    let parent = open_path(HKCU, parent)?;
    let physical = open_physical(&parent, leaf)?;
    let key = tx.key(&parent, &native_name(&parent)?, leaf)?;
    if native_name(&physical)? != native_name(&key)? {
        return Err(reject());
    }
    match key.get_raw_value(&r.value) {
        Err(e) if restoring && e.kind() == io::ErrorKind::NotFound => Ok(key),
        Ok(raw)
            if !restoring
                && raw.vtype.clone() as u32 == r.kind
                && raw.bytes.as_ref() == r.data
                && stale(entry, roots) =>
        {
            Ok(key)
        }
        _ => Err(reject()),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn schemas_reject_navigation_and_system_locations() {
        assert!(key_path(Category::Com, "{01234567-89ab-cdef-0123-456789abcdef}").is_some());
        for name in [
            r"Run\foo",
            r"x.y\shell",
            ".exe\\open",
            "RunOnce.foo",
            "Winlogon.a",
            "..",
        ] {
            assert!(key_path(Category::Associations, name).is_none());
            assert!(key_path(Category::Com, name).is_none());
        }
        assert!(
            key_path(Category::Associations, "Vendor.File")
                .unwrap()
                .ends_with(r"\CurVer")
        );
        assert!(key_path(Category::TypedPaths, "Run").is_none());
    }
    #[test]
    fn shared_dll_requires_zero_reference_count_and_dll_path() {
        let mut r = Reference {
            machine: false,
            category: Category::SharedDlls,
            child: String::new(),
            value: r"C:\Apps\a.dll".into(),
            kind: 4,
            data: vec![0; 4],
        };
        assert!(target(&r).is_some());
        r.data[0] = 1;
        assert!(target(&r).is_none());
    }
}
