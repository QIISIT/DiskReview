use super::{Identity, Source, SourceKind};
use directories::BaseDirs;
use std::fs::{File, Metadata, OpenOptions};
use std::io;
use std::mem::MaybeUninit;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Component, Path, PathBuf, Prefix};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_NO_MORE_FILES, HANDLE, INVALID_HANDLE_VALUE, LocalFree,
};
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
        (
            base.data_local_dir().join("Google/Chrome Beta/User Data"),
            "Chrome Beta",
        ),
    ]
}

pub fn firefox_locations(base: &BaseDirs, _: bool) -> Vec<PathBuf> {
    vec![base.data_local_dir().join("Mozilla/Firefox/Profiles")]
}

pub fn deep_cleanup_sources(base: &BaseDirs) -> [Source; 7] {
    [
        Source {
            mask: None,
            root: base.config_dir().join("discord/Cache/Cache_Data"),
            label: "Discord",
            kind: SourceKind::ChromiumApp,
        },
        Source {
            mask: None,
            root: base.config_dir().join("discordcanary/Cache/Cache_Data"),
            label: "Discord Canary",
            kind: SourceKind::ChromiumApp,
        },
        Source {
            mask: None,
            root: base.data_local_dir().join("NVIDIA/DXCache"),
            label: crate::i18n::text("Кэш шейдеров NVIDIA"),
            kind: SourceKind::NvidiaShader,
        },
        Source {
            mask: None,
            root: base.data_local_dir().join("CrashDumps"),
            label: crate::i18n::text("Дампы сбоев приложений"),
            kind: SourceKind::CrashReport,
        },
        Source {
            root: base.config_dir().join("Slack/Cache/Cache_Data"),
            mask: None,
            label: "Slack",
            kind: SourceKind::ChromiumApp,
        },
        Source {
            root: base.config_dir().join("Code/Cache/Cache_Data"),
            mask: None,
            label: "Visual Studio Code",
            kind: SourceKind::ChromiumApp,
        },
        Source {
            root: base.config_dir().join("Code - Insiders/Cache/Cache_Data"),
            mask: None,
            label: "Visual Studio Code Insiders",
            kind: SourceKind::ChromiumApp,
        },
    ]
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

pub fn owned(path: &Path, metadata: &Metadata) -> bool {
    if special(metadata) {
        return false;
    }
    const READ_CONTROL: u32 = 0x0002_0000;
    OpenOptions::new()
        .access_mode(READ_CONTROL)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .is_ok_and(|file| {
            file.metadata()
                .is_ok_and(|opened| owned_open(&file, &opened))
        })
}

pub fn owned_open(file: &File, metadata: &Metadata) -> bool {
    use std::ptr;
    use std::sync::OnceLock;
    use windows_sys::Win32::Security::Authorization::{GetSecurityInfo, SE_FILE_OBJECT};
    use windows_sys::Win32::Security::{EqualSid, OWNER_SECURITY_INFORMATION, TOKEN_USER};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    static TOKEN: OnceLock<Option<Vec<usize>>> = OnceLock::new();
    if special(metadata) {
        return false;
    }
    let Some(token) = TOKEN
        .get_or_init(|| token_info(unsafe { GetCurrentProcess() }))
        .as_ref()
    else {
        return false;
    };
    let mut sid = ptr::null_mut();
    let mut descriptor = ptr::null_mut();
    let status = unsafe {
        GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut sid,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut descriptor,
        )
    };
    let matches = status == 0
        && !sid.is_null()
        && unsafe {
            let current = &*token.as_ptr().cast::<TOKEN_USER>();
            EqualSid(sid, current.User.Sid) != 0
        };
    if !descriptor.is_null() {
        unsafe { LocalFree(descriptor.cast()) };
    }
    matches
}

pub(crate) fn token_info(process: HANDLE) -> Option<Vec<usize>> {
    use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TokenUser};
    use windows_sys::Win32::System::Threading::OpenProcessToken;
    let mut token = std::ptr::null_mut();
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 {
        return None;
    }
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    let mut size = 0;
    unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            std::ptr::null_mut(),
            0,
            &mut size,
        );
    }
    if size == 0 || size > 65536 {
        return None;
    }
    let mut data = vec![0usize; (size as usize).div_ceil(std::mem::size_of::<usize>())];
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            data.as_mut_ptr().cast(),
            size,
            &mut size,
        )
    } == 0
    {
        return None;
    }
    Some(data)
}

#[cfg(test)]
pub(super) fn set_fixture_owner() {
    use std::sync::Once;
    use windows_sys::Win32::Security::{
        SetTokenInformation, TOKEN_ADJUST_DEFAULT, TOKEN_OWNER, TOKEN_USER, TokenOwner,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    static OWNER: Once = Once::new();
    OWNER.call_once(|| {
        // Elevated test runners can default to the Administrators group as
        // owner. Make new fixtures represent files created by a regular user.
        let process = unsafe { GetCurrentProcess() };
        let user = token_info(process).expect("read test process SID");
        let current = unsafe { &*user.as_ptr().cast::<TOKEN_USER>() };
        let owner = TOKEN_OWNER {
            Owner: current.User.Sid,
        };
        let mut token = std::ptr::null_mut();
        let opened = unsafe { OpenProcessToken(process, TOKEN_ADJUST_DEFAULT, &mut token) };
        assert_ne!(
            opened,
            0,
            "adjust test token: {}",
            io::Error::last_os_error()
        );
        let token = unsafe { OwnedHandle::from_raw_handle(token) };
        let changed = unsafe {
            SetTokenInformation(
                token.as_raw_handle(),
                TokenOwner,
                (&owner as *const TOKEN_OWNER).cast(),
                std::mem::size_of::<TOKEN_OWNER>() as u32,
            )
        };
        assert_ne!(
            changed,
            0,
            "set fixture owner: {}",
            io::Error::last_os_error()
        );
    });
}

pub fn directory_identity(path: &Path) -> io::Result<Identity> {
    let file = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_dir() || special(&meta) {
        return Err(io::Error::other(crate::i18n::text("папка изменилась")));
    }
    identity(&file, &meta)
}

pub fn open_file(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

pub fn open_idle_file(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .share_mode(0)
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

pub fn process_names() -> io::Result<Vec<String>> {
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };

    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut names = Vec::new();
    let mut present = unsafe { Process32FirstW(snapshot, &mut entry) };
    while present != 0 {
        let end = entry
            .szExeFile
            .iter()
            .position(|&ch| ch == 0)
            .unwrap_or(entry.szExeFile.len());
        names.push(String::from_utf16_lossy(&entry.szExeFile[..end]));
        present = unsafe { Process32NextW(snapshot, &mut entry) };
    }
    let result = io::Error::last_os_error();
    unsafe { CloseHandle(snapshot) };
    if result.raw_os_error() != Some(ERROR_NO_MORE_FILES as i32) {
        return Err(result);
    }
    Ok(names)
}
