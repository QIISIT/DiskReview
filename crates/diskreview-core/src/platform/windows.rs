use super::Identity;
use directories::BaseDirs;
use std::fs::{File, Metadata, OpenOptions};
use std::io;
use std::mem::MaybeUninit;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Component, Path, PathBuf, Prefix};
use windows_sys::Win32::Globalization::{CSTR_EQUAL, CompareStringOrdinal};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_READ_ATTRIBUTES, GetFileInformationByHandle,
};

pub fn cache_paths(base: &BaseDirs) -> (&Path, PathBuf, [&'static str; 3]) {
    (
        base.data_local_dir(),
        base.data_local_dir().join("Temp"),
        [
            "Google/Chrome/User Data",
            "Chromium/User Data",
            "Microsoft/Edge/User Data",
        ],
    )
}

pub fn extra_chromium(base: &BaseDirs) -> Vec<(PathBuf, &'static str)> {
    vec![
        (
            base.data_local_dir()
                .join("BraveSoftware/Brave-Browser/User Data"),
            "Brave",
        ),
        (base.data_local_dir().join("Vivaldi/User Data"), "Vivaldi"),
    ]
}

pub fn firefox_locations(base: &BaseDirs, _: bool) -> Vec<PathBuf> {
    vec![base.data_local_dir().join("Mozilla/Firefox/Profiles")]
}

pub fn local_path(path: &Path) -> bool {
    matches!(path.components().next(), Some(Component::Prefix(prefix))
        if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
}

pub fn contains(parent: &Path, path: &Path) -> bool {
    let mut parts = path.components();
    parent.components().all(|expected| {
        let Some(actual) = parts.next() else {
            return false;
        };
        if let (Component::Prefix(expected), Component::Prefix(actual)) = (expected, actual) {
            return match (expected.kind(), actual.kind()) {
                (
                    Prefix::Disk(a) | Prefix::VerbatimDisk(a),
                    Prefix::Disk(b) | Prefix::VerbatimDisk(b),
                ) => a.eq_ignore_ascii_case(&b),
                _ => false,
            };
        }
        if expected == Component::RootDir && actual == Component::RootDir {
            return true;
        }
        let actual: Vec<_> = actual.as_os_str().encode_wide().collect();
        let expected: Vec<_> = expected.as_os_str().encode_wide().collect();
        unsafe {
            CompareStringOrdinal(
                actual.as_ptr(),
                actual.len() as i32,
                expected.as_ptr(),
                expected.len() as i32,
                1,
            ) == CSTR_EQUAL
        }
    })
}

pub fn special(metadata: &Metadata) -> bool {
    // Reparse point, offline file, recall on open, recall on data access.
    metadata.file_type().is_symlink()
        || metadata.file_attributes() & (0x400 | 0x1000 | 0x40000 | 0x400000) != 0
}

pub fn owned(_: &Metadata) -> bool {
    true
}

pub fn directory_identity(path: &Path) -> io::Result<Identity> {
    let file = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_dir() || special(&meta) {
        return Err(io::Error::other("папка изменилась"));
    }
    identity(&file, &meta)
}

pub fn open_file(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

pub fn identity(file: &File, _: &Metadata) -> io::Result<Identity> {
    let mut info = MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let info = unsafe { info.assume_init() };
    Ok(Identity {
        volume: u64::from(info.dwVolumeSerialNumber),
        entry: (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
        links: u64::from(info.nNumberOfLinks),
    })
}
