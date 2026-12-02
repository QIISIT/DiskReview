//! Shared Windows registry value and backup primitives.

use crate::{platform, registry_cleanup::windows::open_physical};
use directories::BaseDirs;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::fs;
use std::io::{self, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use windows_sys::Win32::System::Registry::RegSetValueExW;
use winreg::RegKey;

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub(crate) struct Value {
    pub name: String,
    pub kind: u32,
    pub bytes: Vec<u8>,
}

impl Value {
    pub(crate) fn from_raw(name: String, raw: winreg::RegValue) -> Self {
        Self {
            name,
            kind: raw.vtype as u32,
            bytes: raw.bytes.into_owned(),
        }
    }

    pub(crate) fn write(&self, key: &RegKey) -> io::Result<()> {
        if self.name.contains('\0') {
            return Err(io::Error::other(crate::i18n::text(
                "Недопустимое имя параметра.",
            )));
        }
        let name: Vec<u16> = std::ffi::OsStr::new(&self.name)
            .encode_wide()
            .chain([0])
            .collect();
        let len = u32::try_from(self.bytes.len()).map_err(io::Error::other)?;
        let code = unsafe {
            RegSetValueExW(
                key.raw_handle(),
                name.as_ptr(),
                0,
                self.kind,
                self.bytes.as_ptr(),
                len,
            )
        };
        if code == 0 {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(code as i32))
        }
    }
}

pub(crate) fn open_path(root: &RegKey, path: &str) -> io::Result<RegKey> {
    let mut keys = None;
    for part in path.split('\\') {
        if part.is_empty() || part.contains('\0') {
            return Err(io::Error::other(crate::i18n::text(
                "Недопустимый путь раздела.",
            )));
        }
        keys = Some(open_physical(keys.as_ref().unwrap_or(root), part)?);
    }
    keys.ok_or_else(|| io::Error::other(crate::i18n::text("Укажите раздел реестра.")))
}

pub(crate) fn backup_directory(name: &str) -> io::Result<PathBuf> {
    let base = BaseDirs::new()
        .ok_or_else(|| io::Error::other(crate::i18n::text("Профиль Windows недоступен.")))?;
    let local = base.data_local_dir();
    if local == base.home_dir() || !platform::contains(base.home_dir(), local) {
        return Err(io::Error::other(crate::i18n::text(
            "Локальная папка находится вне профиля.",
        )));
    }
    let path = local.join("DiskReview").join(name);
    Ok(path)
}

pub(crate) fn save(
    directory: &Path,
    value: &impl Serialize,
    max_bytes: u64,
) -> io::Result<PathBuf> {
    let bytes = serde_json::to_vec(value).map_err(io::Error::other)?;
    if bytes.len() as u64 > max_bytes {
        return Err(io::Error::other(crate::i18n::text(
            "Слишком большой объём данных для резервной копии.",
        )));
    }
    let app_dir = directory
        .parent()
        .ok_or_else(|| io::Error::other(crate::i18n::text("Папка копий недоступна.")))?;
    platform::checked_directory(
        app_dir
            .parent()
            .ok_or_else(|| io::Error::other(crate::i18n::text("Профиль недоступен.")))?,
    )?;
    for folder in [app_dir, directory] {
        match fs::create_dir(folder) {
            Ok(()) => (),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
            Err(error) => return Err(error),
        }
        platform::checked_directory(folder)?;
    }
    let mut temp = tempfile::Builder::new()
        .prefix("copy-")
        .suffix(".tmp")
        .tempfile_in(directory)?;
    temp.write_all(&bytes)?;
    temp.as_file().sync_all()?;
    let path = temp.path().with_extension("json");
    temp.persist_noclobber(&path).map_err(io::Error::other)?;
    Ok(path)
}

pub(crate) fn read<T: DeserializeOwned>(path: &Path, max_bytes: u64) -> io::Result<T> {
    let file = platform::open_file(path)?;
    let meta = file.metadata()?;
    if !meta.is_file()
        || platform::special(&meta)
        || meta.len() > max_bytes
        || platform::identity(&file, &meta)?.links != 1
    {
        return Err(io::Error::other(crate::i18n::text(
            "Резервная копия недоступна.",
        )));
    }
    let mut data = Vec::new();
    file.take(max_bytes + 1).read_to_end(&mut data)?;
    if data.len() as u64 > max_bytes {
        return Err(io::Error::other(crate::i18n::text(
            "Резервная копия слишком велика.",
        )));
    }
    serde_json::from_slice(&data).map_err(io::Error::other)
}

pub(crate) fn backups(directory: &Path) -> io::Result<Vec<PathBuf>> {
    match platform::checked_directory(directory) {
        Ok(()) => (),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    }
    let mut list = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let name = entry.file_name();
        if !name.to_str().is_some_and(|name| {
            name.strip_prefix("copy-")
                .and_then(|tail| tail.strip_suffix(".json"))
                .is_some_and(|id| !id.is_empty() && id.bytes().all(|ch| ch.is_ascii_alphanumeric()))
        }) {
            continue;
        }
        let meta = fs::symlink_metadata(entry.path())?;
        if meta.is_file() && !platform::special(&meta) {
            list.push((meta.modified().ok(), entry.path()));
        }
    }
    list.sort_unstable_by(|left, right| right.cmp(left));
    Ok(list.into_iter().take(100).map(|(_, path)| path).collect())
}
