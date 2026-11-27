use super::Identity;
use directories::BaseDirs;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

pub fn cache_paths(base: &BaseDirs) -> (&Path, PathBuf, [&'static str; 3]) {
    (
        base.cache_dir(),
        PathBuf::from("/tmp"),
        ["google-chrome", "chromium", "microsoft-edge"],
    )
}

pub fn local_path(_: &Path) -> bool {
    true
}

pub fn contains(parent: &Path, path: &Path) -> bool {
    path.starts_with(parent)
}

pub fn special(metadata: &Metadata) -> bool {
    metadata.file_type().is_symlink()
}

pub fn owned(metadata: &Metadata) -> bool {
    metadata.uid() == unsafe { libc::geteuid() }
}

pub fn directory_identity(path: &Path) -> io::Result<Identity> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir() || special(&meta) {
        return Err(io::Error::other("папка изменилась"));
    }
    Ok(Identity {
        volume: meta.dev(),
        entry: meta.ino(),
        links: meta.nlink(),
    })
}

pub fn open_file(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOATIME)
        .open(path)
}

pub fn identity(_: &File, metadata: &Metadata) -> io::Result<Identity> {
    Ok(Identity {
        volume: metadata.dev(),
        entry: metadata.ino(),
        links: metadata.nlink(),
    })
}
