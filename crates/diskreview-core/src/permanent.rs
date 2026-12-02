//! Permanent removal is reachable only from a confirmed foreground operation.
use crate::{platform, rules, scan, scan::Candidate};
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

pub(crate) fn remove(candidate: &Candidate, confirmed_path: bool) -> io::Result<()> {
    let dirs =
        directories::BaseDirs::new().ok_or_else(|| io::Error::other("Профиль недоступен."))?;
    let path = candidate.path();
    let unrecognized = candidate.needs_path_confirmation();
    if platform::sensitive_path(path, !unrecognized) {
        return Err(io::Error::other(crate::i18n::text(
            "Путь может содержать конфиденциальные данные. Безвозвратное удаление запрещено.",
        )));
    }
    if unrecognized && !confirmed_path {
        return Err(io::Error::other(crate::i18n::text(
            "Для файла без распознанного правила подтвердите полный путь отдельно.",
        )));
    }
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
mod linux_paths {
    use std::ffi::CString;
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::os::fd::{AsRawFd, RawFd};
    use std::os::unix::fs::OpenOptionsExt;
    use std::path::{Component, Path, PathBuf};

    pub(super) fn fd_path(file: &File) -> PathBuf {
        PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
    }

    pub(super) fn directory(path: &Path) -> io::Result<File> {
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(path)
    }

    pub(super) fn pin_parent(parent: &Path) -> io::Result<File> {
        let mut pinned = directory(Path::new("/"))?;
        for part in parent.components() {
            if let Component::Normal(name) = part {
                pinned = directory(&fd_path(&pinned).join(name))?;
            }
        }
        Ok(pinned)
    }

    pub(super) fn rename(from: RawFd, name: &CString, to: RawFd, dest: &CString) -> io::Result<()> {
        // Refuse to overwrite an entry at the destination, including during recovery.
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
}

#[cfg(target_os = "linux")]
fn remove_verified(candidate: &Candidate) -> io::Result<()> {
    use linux_paths::{directory, fd_path, pin_parent, rename};
    use std::ffi::CString;
    use std::fs::{self, DirBuilder, OpenOptions};
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};

    let parent = candidate
        .path()
        .parent()
        .ok_or_else(|| io::Error::other(crate::i18n::text("Нет папки файла.")))?;
    let pinned = pin_parent(parent)?;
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

#[cfg(target_os = "linux")]
#[derive(serde::Deserialize, serde::Serialize)]
pub(crate) struct RecoveryIdentity {
    pub device: u64,
    pub inode: u64,
    pub parent_device: u64,
    pub parent_inode: u64,
    pub bytes: u64,
}

#[cfg(target_os = "linux")]
pub(crate) fn recover(
    path: &Path,
    expected: &RecoveryIdentity,
    home: &Path,
    journal_id: i64,
) -> io::Result<Option<std::path::PathBuf>> {
    use linux_paths::{directory, fd_path, pin_parent, rename};
    use std::ffi::CString;
    use std::fs::{self, DirBuilder};
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};

    if !platform::valid_path(path) || !platform::contains(home, path) || home.parent().is_none() {
        return Ok(None);
    }
    let (Some(parent), Some(original_name)) = (path.parent(), path.file_name()) else {
        return Ok(None);
    };
    let pinned = pin_parent(parent)?;
    let parent_meta = pinned.metadata()?;
    if (parent_meta.dev(), parent_meta.ino()) != (expected.parent_device, expected.parent_inode) {
        return Ok(None);
    }
    let stage_path = fd_path(&pinned).join(format!(
        ".diskreview-pending-{:x}-{:x}",
        expected.device, expected.inode
    ));
    let stage = match directory(&stage_path) {
        Ok(dir) => dir,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let private = stage.metadata()?;
    if private.uid() != unsafe { libc::geteuid() }
        || private.mode() & 0o077 != 0
        || private.dev() != expected.device
    {
        return Ok(None);
    }
    let item_path = fd_path(&stage).join("item");
    let file = platform::open_file(&item_path)?;
    let meta = file.metadata()?;
    if !meta.is_file()
        || !platform::owned_open(&file, &meta)
        || meta.nlink() != 1
        || (meta.dev(), meta.ino(), meta.len()) != (expected.device, expected.inode, expected.bytes)
    {
        return Ok(None);
    }

    let item = CString::new("item").unwrap();
    let original = CString::new(original_name.as_bytes())?;
    let restored = match rename(stage.as_raw_fd(), &item, pinned.as_raw_fd(), &original) {
        Ok(()) => path.to_owned(),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            let recovery_name = "DiskReview recovered";
            let recovery = fd_path(&pinned).join(recovery_name);
            match DirBuilder::new().mode(0o700).create(&recovery) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
            let destination = directory(&recovery)?;
            let directory_meta = destination.metadata()?;
            if directory_meta.uid() != meta.uid()
                || directory_meta.mode() & 0o077 != 0
                || directory_meta.dev() != expected.device
            {
                return Ok(None);
            }
            let readable = original_name.to_string_lossy();
            let name = if readable.len() < 220 {
                format!("{journal_id}-{readable}")
            } else {
                format!("file-{journal_id}")
            };
            rename(
                stage.as_raw_fd(),
                &item,
                destination.as_raw_fd(),
                &CString::new(name.as_str())?,
            )?;
            parent.join(recovery_name).join(name)
        }
        Err(error) => return Err(error),
    };
    let _ = fs::remove_dir(stage_path);
    Ok(Some(restored))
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
    fn private_paths_require_protection_even_after_path_confirmation() {
        let home = directories::BaseDirs::new().unwrap();
        let temp = crate::platform::test_tempdir_in(home.home_dir());
        for name in [
            ".ssh/config",
            ".gnupg/example",
            ".aws/credentials",
            ".kube/config",
            ".azure/token",
            ".docker/config.json",
            ".config/tool/settings.json",
            "Bitwarden/vault",
            "Google/Chrome/User Data/Default/Preferences",
            "private.pem.tmp",
            "private.key",
            "private.p12",
            "private.pfx",
            "private.crt",
            "private.cer",
            "private.asc",
            "private.gpg",
            "private.kdbx",
            ".env",
            "private.ovpn",
            "id_rsa",
            "id_ed25519",
            "Login Data",
        ] {
            let path = temp.path().join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, b"fixture").unwrap();
            let (candidate, warning) = scan::personal_snapshot(&path).unwrap();
            assert!(warning, "{name}");
            assert!(remove(&candidate, true).is_err(), "{name}");
            assert!(path.exists(), "{name}");
        }
        let cache = temp.path().join(".config/Code/Cache/Cache_Data/0123_0");
        assert!(!platform::sensitive_path(&cache, true));
        assert!(platform::sensitive_path(&cache, false));
        assert!(platform::sensitive_path(
            &cache.with_file_name("key.pem"),
            true
        ));

        let outside_rules = temp.path().join("loose.temporary");
        fs::write(&outside_rules, b"fixture").unwrap();
        let candidate = scan::personal_snapshot(&outside_rules).unwrap().0;
        assert!(remove(&candidate, false).is_err());
        assert!(outside_rules.exists());
        assert!(remove(&candidate, true).is_ok());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn startup_recovers_verified_staged_files_without_overwriting_or_recovering_deleted_entries() {
        use std::os::unix::fs::DirBuilderExt;
        let home = directories::BaseDirs::new().unwrap();
        let temp = crate::platform::test_tempdir_in(home.home_dir());
        let db = temp.path().join("review.sqlite3");
        let mut state = State::open_at(&db).unwrap();
        for name in ["free", "occupied", "deleted", "wrong"] {
            let path = temp.path().join(name);
            fs::write(&path, b"original").unwrap();
            let (candidate, _) = scan::personal_snapshot(&path).unwrap();
            let (id, _) = state
                .cleanup_intent(&candidate, RemovalMode::PermanentReviewed)
                .unwrap();
            let proof = candidate.recovery_identity().unwrap();
            let stage = temp.path().join(format!(
                ".diskreview-pending-{:x}-{:x}",
                proof.device, proof.inode
            ));
            fs::DirBuilder::new().mode(0o700).create(&stage).unwrap();
            fs::rename(&path, stage.join("item")).unwrap();
            if name == "occupied" {
                fs::write(&path, b"new user file").unwrap();
            }
            if name == "wrong" {
                fs::rename(stage.join("item"), temp.path().join("relocated")).unwrap();
                fs::write(stage.join("item"), b"wrong ID").unwrap();
            }
            if name == "deleted" {
                state
                    .cleanup_finish(id, Outcome::Deleted, "fixture")
                    .unwrap();
            }
            assert!(stage.is_dir());
        }
        drop(state);
        let mut reopened = State::open_at(&db).unwrap();
        let report = reopened.reconcile_unresolved().unwrap();
        assert_eq!((report.closed, report.still_open), (2, 1));
        assert_eq!(fs::read(temp.path().join("free")).unwrap(), b"original");
        assert_eq!(
            fs::read(temp.path().join("occupied")).unwrap(),
            b"new user file"
        );
        assert!(!temp.path().join("deleted").exists());
        let recovered: Vec<_> = fs::read_dir(temp.path().join("DiskReview recovered"))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(recovered.len(), 1);
        assert_eq!(fs::read(recovered[0].path()).unwrap(), b"original");
        let journal = reopened.journal().unwrap();
        assert_eq!(
            journal
                .iter()
                .filter(|row| row.status == "restored")
                .count(),
            2
        );
        assert!(journal.iter().any(|row| row.status == "deleted"));
        assert!(
            journal
                .iter()
                .any(|row| row.status == "verify" && row.path.ends_with("wrong"))
        );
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
        assert!(remove(&candidate, true).is_err());
        let candidate = scan::personal_snapshot(&path).unwrap().0;
        let item = process(
            &mut state,
            &candidate,
            RemovalMode::PermanentReviewed,
            |_| Ok(()),
            &mut |file| remove(file, true),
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
        assert!(remove(&candidate, true).is_err());
        assert_eq!(fs::read(&link).unwrap(), b"next file");
        fs::remove_file(link).unwrap();
        fs::write(&path, b"\xff\xd8\xff\xe0photo").unwrap();
        let candidate = scan::personal_snapshot(&path).unwrap().0;
        assert!(remove(&candidate, true).is_err());
        assert!(path.exists());
    }
}
