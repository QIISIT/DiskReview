use super::{Identity, Source, SourceKind};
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

pub fn extra_chromium(base: &BaseDirs) -> Vec<(PathBuf, &'static str)> {
    vec![
        (
            base.cache_dir().join("BraveSoftware/Brave-Browser"),
            "Brave",
        ),
        (base.cache_dir().join("vivaldi"), "Vivaldi"),
        (
            base.home_dir()
                .join(".var/app/org.chromium.Chromium/cache/chromium"),
            "Chromium",
        ),
    ]
}

pub fn firefox_locations(base: &BaseDirs, deep: bool) -> Vec<PathBuf> {
    let mut roots = vec![base.cache_dir().join("mozilla/firefox")];
    if deep {
        roots.extend([
            base.home_dir()
                .join(".var/app/org.mozilla.firefox/cache/mozilla/firefox"),
            base.home_dir()
                .join("snap/firefox/common/.cache/mozilla/firefox"),
        ]);
    }
    roots
}

pub fn deep_cleanup_sources(base: &BaseDirs) -> [Source; 2] {
    [
        Source {
            root: base.config_dir().join("discord/Cache/Cache_Data"),
            label: "Discord",
            kind: SourceKind::ChromiumApp,
        },
        Source {
            root: base.config_dir().join("discordcanary/Cache/Cache_Data"),
            label: "Discord Canary",
            kind: SourceKind::ChromiumApp,
        },
    ]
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

pub fn process_names() -> io::Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in fs::read_dir("/proc")?.flatten() {
        if !entry
            .file_name()
            .as_encoded_bytes()
            .iter()
            .all(u8::is_ascii_digit)
        {
            continue;
        }
        let path = entry.path();
        if let Ok(name) = fs::read_to_string(path.join("comm")) {
            names.push(name.trim().to_owned());
        }
        if let Ok(executable) = fs::read_link(path.join("exe"))
            && let Some(name) = executable.file_name().and_then(|name| name.to_str())
        {
            names.push(name.strip_suffix(" (deleted)").unwrap_or(name).to_owned());
        }
    }
    Ok(names)
}
