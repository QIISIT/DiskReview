//! Permanent removal is reachable only from a confirmed foreground operation.
use crate::{platform, rules, scan, scan::Candidate};
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

pub(crate) fn remove(candidate: &Candidate) -> io::Result<()> {
    let dirs =
        directories::BaseDirs::new().ok_or_else(|| io::Error::other("Профиль недоступен."))?;
    let path = candidate.path();
    let state = crate::state::State::path().map_err(|e| io::Error::other(e.to_string()))?;
    if !platform::valid_path(path)
        || !platform::contains(dirs.home_dir(), path)
        || dirs.home_dir().parent().is_none()
        || scan::is_excluded(path, &platform::personal_directories())
        || system_location(path)?
        || state
            .parent()
            .is_none_or(|root| platform::contains(root, path))
    {
        return Err(io::Error::other(crate::i18n::text(
            "Расположение защищено от безвозвратного удаления.",
        )));
    }
    let reviewed = scan::checked_for_recycle(candidate)?;
    drop(reviewed);
    remove_verified(candidate)
}

#[cfg(target_os = "linux")]
fn system_location(path: &Path) -> io::Result<bool> {
    Ok([
        "/bin", "/boot", "/dev", "/etc", "/lib", "/lib32", "/lib64", "/opt", "/proc", "/run",
        "/sbin", "/sys", "/usr", "/var",
    ]
    .iter()
    .any(|root| path.starts_with(root)))
}

#[cfg(windows)]
fn system_location(path: &Path) -> io::Result<bool> {
    use windows::Win32::UI::Shell::{
        FOLDERID_ProgramData, FOLDERID_ProgramFiles, FOLDERID_ProgramFilesX86,
    };
    let system = crate::maintenance::system_dir()?;
    if system
        .parent()
        .is_none_or(|dir| platform::contains(dir, path))
    {
        return Ok(true);
    }
    Ok([
        &FOLDERID_ProgramData,
        &FOLDERID_ProgramFiles,
        &FOLDERID_ProgramFilesX86,
    ]
    .into_iter()
    .filter_map(crate::registry_cleanup::windows::known_folder)
    .any(|dir| platform::contains(&dir, path)))
}

fn check_contents(candidate: &Candidate, mut file: &File) -> io::Result<()> {
    scan::validate_opened(candidate, file)?;
    let ext = candidate
        .path()
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let mut header = Vec::new();
    (&mut file)
        .take(rules::SIMPLE_RECORD_LEN)
        .read_to_end(&mut header)?;
    if rules::personal_extension(&ext.to_ascii_lowercase()) || rules::personal_signature(&header) {
        return Err(io::Error::other(crate::i18n::text(
            "Личный формат защищён от безвозвратного удаления.",
        )));
    }
    scan::validate_opened(candidate, file)
}

#[cfg(windows)]
fn remove_verified(candidate: &Candidate) -> io::Result<()> {
    use std::fs::OpenOptions;
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_DISPOSITION_INFO, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
        FileDispositionInfo, SetFileInformationByHandle,
    };
    let _parents = crate::recycle::pin_parents(candidate.path())?;
    if !scan::same_parent(candidate) {
        return Err(io::Error::other(crate::i18n::text(
            "Расположение изменилось.",
        )));
    }
    let file = OpenOptions::new()
        .access_mode(0x80000000 | DELETE)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(candidate.path())?;
    check_contents(candidate, &file)?;
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
    // The exclusive write/delete sharing and the pinned directory handles stay live
    // until the original reviewed handle is marked for deletion.
    if unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            (&raw const disposition).cast(),
            size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn remove_verified(candidate: &Candidate) -> io::Result<()> {
    use std::ffi::CString;
    use std::fs::{self, DirBuilder, OpenOptions};
    use std::os::fd::{AsRawFd, RawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
    use std::path::{Component, PathBuf};

    fn fd_path(file: &File) -> PathBuf {
        PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
    }
    fn directory(path: &Path) -> io::Result<File> {
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(path)
    }
    fn rename(from: RawFd, name: &CString, to: RawFd, dest: &CString) -> io::Result<()> {
        // RENAME_NOREPLACE also prevents a recovery attempt overwriting a replacement.
        let result = unsafe {
            libc::syscall(
                libc::SYS_renameat2,
                from,
                name.as_ptr(),
                to,
                dest.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        };
        if result == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
    let parent = candidate
        .path()
        .parent()
        .ok_or_else(|| io::Error::other(crate::i18n::text("Нет папки файла.")))?;
    let mut pinned = directory(Path::new("/"))?;
    for part in parent.components() {
        if let Component::Normal(name) = part {
            pinned = directory(&fd_path(&pinned).join(name))?;
        }
    }
    let meta = pinned.metadata()?;
    if !candidate.matches_parent(meta.dev(), meta.ino()) || !scan::same_parent(candidate) {
        return Err(io::Error::other(crate::i18n::text(
            "Расположение изменилось.",
        )));
    }
    let name = candidate
        .path()
        .file_name()
        .ok_or_else(|| io::Error::other(crate::i18n::text("Нет имени файла.")))?;
    let original = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(fd_path(&pinned).join(name))?;
    check_contents(candidate, &original)?;
    let stage_name = format!(
        ".diskreview-pending-{:x}-{:x}",
        candidate.identity.volume, candidate.identity.entry
    );
    let stage_path = fd_path(&pinned).join(&stage_name);
    DirBuilder::new().mode(0o700).create(&stage_path)?;
    let stage = directory(&stage_path)?;
    let staged = fd_path(&stage).join("item");
    let source_name = CString::new(name.as_bytes())?;
    let item = CString::new("item").unwrap();
    if let Err(err) = rename(pinned.as_raw_fd(), &source_name, stage.as_raw_fd(), &item) {
        let _ = fs::remove_dir(&stage_path);
        return Err(err);
    }
    // POSIX unlink accepts a name, not a handle. Isolate the entry, then verify the
    // original inode again. On interruption the named staging folder preserves it.
    let finish = || {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&staged)?;
        check_contents(candidate, &file)?;
        if !scan::same_parent(candidate) {
            return Err(io::Error::other(crate::i18n::text(
                "Расположение изменилось.",
            )));
        }
        fs::remove_file(&staged)
    };
    if let Err(err) = finish() {
        if let Err(restore) = rename(stage.as_raw_fd(), &item, pinned.as_raw_fd(), &source_name) {
            return Err(io::Error::other(format!(
                "{}: {err}. {}: {restore}",
                parent.join(stage_name).join("item").display(),
                candidate.path().display()
            )));
        }
        let _ = fs::remove_dir(stage_path);
        return Err(err);
    }
    let _ = fs::remove_dir(stage_path);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        operations::{Outcome, RemovalMode, process},
        state::State,
    };
    use std::fs;

    #[cfg(target_os = "linux")]
    #[test]
    fn system_roots_are_protected_independently_of_home() {
        assert!(system_location(Path::new("/var/lib/example")).unwrap());
        assert!(!system_location(Path::new("/home/user/var/cache")).unwrap());
    }

    #[test]
    fn permanent_confirmation_journals_bytes_and_rejects_changed_or_protected_files() {
        let dirs = directories::BaseDirs::new().unwrap();
        let tmp = crate::platform::test_tempdir_in(dirs.home_dir());
        let mut state = State::open_at(&tmp.path().join("history.sqlite3")).unwrap();
        assert!(!state.permanent_deletion().unwrap());
        state.set_permanent_deletion(true).unwrap();
        assert!(state.permanent_deletion().unwrap());
        let path = tmp.path().join("ordinary.cache");
        fs::write(&path, b"sample").unwrap();
        let candidate = scan::personal_snapshot(&path).unwrap().0;
        fs::write(&path, b"different data").unwrap();
        assert!(remove(&candidate).is_err());
        let candidate = scan::personal_snapshot(&path).unwrap().0;
        let item = process(
            &mut state,
            &candidate,
            RemovalMode::Permanent,
            |_| Ok(()),
            &mut remove,
        );
        assert_eq!(item.outcome, Outcome::Deleted, "{}", item.message);
        let entry = state.journal().unwrap().remove(0);
        assert_eq!(entry.permanent_bytes, Some(14));
        assert_eq!(entry.status, "deleted");
        assert!(!path.exists());
        fs::write(&path, b"next file").unwrap();
        let candidate = scan::personal_snapshot(&path).unwrap().0;
        let link = tmp.path().join("link.cache");
        fs::hard_link(&path, &link).unwrap();
        assert!(remove(&candidate).is_err());
        assert_eq!(fs::read(&link).unwrap(), b"next file");
        fs::remove_file(link).unwrap();
        fs::write(&path, b"\xff\xd8\xff\xe0photo").unwrap();
        let candidate = scan::personal_snapshot(&path).unwrap().0;
        assert!(remove(&candidate).is_err());
        assert!(path.exists());
    }
}
