//! The elevated child can remove or restore only zero DWORD counters for missing DLLs.
//! Machine sessions live in the machine hive and never take backup paths from the caller.
use super::{
    RegistryCleanup, RegistryEntry, RegistryRestore, Transaction, definitely_missing, known_folder,
    native_name,
    references::{SHARED, program_anchor},
};
use crate::{
    registry_cleanup::{Category, Reference},
    registry_values::open_path,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use std::{
    ffi::OsStr,
    io,
    path::{Path, PathBuf},
};
use windows::Win32::{
    System::Com::CoCreateGuid,
    UI::Shell::{FOLDERID_ProgramFiles, FOLDERID_ProgramFilesX86},
};
use winreg::{HKLM, RegKey, enums::REG_DWORD};

const ARCHIVE: &str = r"Software\DiskReview\RegistryCleanupSessions";
fn roots() -> Vec<PathBuf> {
    [FOLDERID_ProgramFiles, FOLDERID_ProgramFilesX86]
        .iter()
        .filter_map(known_folder)
        .collect()
}
fn valid_dll(s: &str, roots: &[PathBuf], require_missing: bool) -> bool {
    let path = Path::new(s);
    path.extension()
        .is_some_and(|v| v.eq_ignore_ascii_case("dll"))
        && program_anchor(roots, path)
            .is_some_and(|anchor| !require_missing || definitely_missing(anchor, path))
}
pub(super) fn scan(stop: &std::sync::atomic::AtomicBool) -> Vec<RegistryEntry> {
    let Ok(key) = open_path(HKLM, SHARED) else {
        return vec![];
    };
    let roots = roots();
    key.enum_values()
        .take_while(|_| !stop.load(std::sync::atomic::Ordering::Relaxed))
        .take(8192)
        .flatten()
        .filter(|(name, v)| {
            v.vtype == REG_DWORD && v.bytes.as_ref() == [0; 4] && valid_dll(name, &roots, true)
        })
        .take(32)
        .map(|(value, raw)| RegistryEntry {
            name: format!(r"HKLM\{SHARED} [{value}]"),
            path: PathBuf::from(&value),
            uninstall: None,
            reference: Some(Reference {
                category: Category::SharedDlls,
                machine: true,
                child: String::new(),
                value,
                kind: 4,
                data: raw.bytes.into_owned(),
            }),
        })
        .collect()
}
fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())
}
pub(super) fn session_id(path: &Path) -> Option<&str> {
    path.to_str()?
        .strip_prefix("HKLM-session-")
        .filter(|id| valid_id(id))
}
pub(super) fn backups() -> Vec<PathBuf> {
    let Ok(key) = open_path(HKLM, ARCHIVE) else {
        return vec![];
    };
    key.enum_values()
        .flatten()
        .map(|(s, _)| s)
        .filter(|s| valid_id(s))
        .take(100)
        .map(|id| PathBuf::from(format!("HKLM-session-{id}")))
        .collect()
}
fn launch(id: &str, payload: &str) -> Result<(), String> {
    let args = format!("--registry-shared-dlls {id} {payload}");
    if args.len() > 30_000 {
        return Err(crate::i18n::text("Выберите меньше общих DLL за один раз.").into());
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    match crate::maintenance::windows::run_elevated(&exe, OsStr::new(&args))? {
        0 => Ok(()),
        code => Err(localized_format!(
            "Сеанс HKLM не применён (код {code}). Проверьте список повторно.",
            code = code
        )),
    }
}
pub(super) fn clean(entries: &[RegistryEntry]) -> Result<RegistryCleanup, String> {
    let mut names = Vec::new();
    for entry in entries {
        let Some(r) = &entry.reference else {
            return Err(crate::i18n::text("Выберите записи HKLM отдельным действием.").into());
        };
        if !r.machine || r.category != Category::SharedDlls {
            return Err(crate::i18n::text("Выберите записи HKLM отдельным действием.").into());
        }
        names.push(&r.value);
    }
    let id = format!(
        "{:032x}",
        unsafe { CoCreateGuid() }
            .map_err(|e| e.to_string())?
            .to_u128()
    );
    let data = serde_json::to_vec(&names).map_err(|e| e.to_string())?;
    launch(&id, &URL_SAFE_NO_PAD.encode(data))?;
    Ok(RegistryCleanup {
        removed: names.len(),
        skipped: 0,
        backup: PathBuf::from(format!("HKLM-session-{id}")),
        notes: vec![],
    })
}
pub(super) fn restore(id: &str) -> Result<RegistryRestore, String> {
    let data: String = open_path(HKLM, ARCHIVE)
        .and_then(|key| key.get_value(id))
        .map_err(|e| e.to_string())?;
    let names: Vec<String> = serde_json::from_str(&data).map_err(|e| e.to_string())?;
    launch(id, "restore")?;
    Ok(RegistryRestore {
        restored: names.len(),
        skipped: 0,
        notes: vec![],
    })
}
fn elevated() -> bool {
    use windows_sys::Win32::{
        Foundation::CloseHandle,
        Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation},
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };
    unsafe {
        let mut token = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut info = std::mem::zeroed::<TOKEN_ELEVATION>();
        let mut used = 0;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            (&raw mut info).cast(),
            std::mem::size_of_val(&info) as u32,
            &mut used,
        );
        CloseHandle(token);
        ok != 0 && info.TokenIsElevated != 0
    }
}
fn expected_native(key: &RegKey, path: &str) -> io::Result<()> {
    if native_name(key)?.eq_ignore_ascii_case(&format!(r"\REGISTRY\MACHINE\{path}")) {
        Ok(())
    } else {
        Err(io::Error::other(crate::i18n::text(
            "Путь реестра перенаправлен.",
        )))
    }
}
pub fn machine_action(id: &str, payload: &str) -> Result<(), Box<dyn std::error::Error>> {
    if !elevated() || !valid_id(id) || payload.len() > 30_000 {
        return Err(crate::i18n::text("Недопустимый запрос HKLM.").into());
    }
    let restoring = payload == "restore";
    let data: String = if restoring {
        open_path(HKLM, ARCHIVE)?.get_value(id)?
    } else {
        String::from_utf8(URL_SAFE_NO_PAD.decode(payload)?)?
    };
    let names: Vec<String> = serde_json::from_str(&data)?;
    let roots = roots();
    if names.is_empty()
        || names.len() > 32
        || names.iter().any(|n| !valid_dll(n, &roots, !restoring))
    {
        return Err(
            crate::i18n::text("Запись SharedDLLs больше не соответствует проверке.").into(),
        );
    }
    crate::maintenance::windows::before_machine_change()?;
    let (parent, leaf) = SHARED.rsplit_once('\\').unwrap();
    let parent = open_path(HKLM, parent)?;
    let tx = Transaction::new()?;
    let key = tx.key(&parent, &native_name(&parent)?, leaf)?;
    expected_native(&key, SHARED)?;
    // A new archive is a machine-wide administrative object. Check each handle before using it.
    let software = open_path(HKLM, "Software")?;
    expected_native(&software, "Software")?;
    let (app, _) = software.create_subkey("DiskReview")?;
    expected_native(&app, r"Software\DiskReview")?;
    let (archive, _) = app.create_subkey("RegistryCleanupSessions")?;
    expected_native(&archive, ARCHIVE)?;
    let archive = tx.key(&app, &native_name(&app)?, "RegistryCleanupSessions")?;
    if !restoring {
        match archive.get_raw_value(id) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => archive.set_value(id, &data)?,
            _ => return Err(crate::i18n::text("Сессия уже существует.").into()),
        }
    } else if archive.get_value::<String, _>(id)? != data {
        return Err(crate::i18n::text("Копия изменилась.").into());
    }
    for name in &names {
        match key.get_raw_value(name) {
            Err(e) if restoring && e.kind() == io::ErrorKind::NotFound => {
                key.set_value(name, &0u32)?
            }
            Ok(v)
                if !restoring
                    && v.vtype == REG_DWORD
                    && v.bytes.as_ref() == [0; 4]
                    && valid_dll(name, &roots, true) =>
            {
                key.delete_value(name)?
            }
            _ => return Err(crate::i18n::text("Параметр был изменён после проверки.").into()),
        }
    }
    tx.commit()?;
    Ok(())
}
