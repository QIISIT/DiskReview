use super::{Identity, Source, SourceKind};
use directories::BaseDirs;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Mount {
    device: u64,
    id: u64,
}

pub(super) fn mount_of(path: &Path) -> io::Result<Mount> {
    use std::os::fd::AsRawFd as _;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)?;
    let info = fs::read_to_string(format!("/proc/self/fdinfo/{}", file.as_raw_fd()))?;
    let id = info
        .lines()
        .find_map(|line| line.strip_prefix("mnt_id:"))
        .and_then(|value| value.trim().parse().ok())
        .ok_or_else(|| {
            io::Error::other(crate::i18n::text(
                "Не удалось определить точку монтирования.",
            ))
        })?;
    Ok(Mount {
        device: file.metadata()?.dev(),
        id,
    })
}

impl Mount {
    pub(super) fn require(self, actual: Self) -> io::Result<()> {
        if self == actual {
            return Ok(());
        }
        Err(io::Error::other(crate::i18n::text(
            "Путь находится на другой точке монтирования или томе.",
        )))
    }
}

pub fn cache_paths(base: &BaseDirs) -> (&Path, PathBuf, [&'static str; 3]) {
    (
        base.cache_dir(),
        user_temp(base.home_dir(), base.cache_dir(), &std::env::temp_dir()),
        ["google-chrome", "chromium", "microsoft-edge"],
    )
}

fn user_temp(home: &Path, cache: &Path, configured: &Path) -> PathBuf {
    if configured != home
        && super::valid_path(configured)
        && contains(home, configured)
        && super::checked_directory(configured).is_ok()
        && configured
            .symlink_metadata()
            .is_ok_and(|metadata| owned(configured, &metadata) && metadata.mode() & 0o077 == 0)
    {
        return configured.to_path_buf();
    }
    if cache != home && super::valid_path(cache) && contains(home, cache) {
        cache.join("DiskReview/tmp")
    } else {
        home.join(".cache/DiskReview/tmp")
    }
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
        (base.cache_dir().join("google-chrome-beta"), "Chrome Beta"),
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

pub fn deep_cleanup_sources(base: &BaseDirs) -> [Source; 5] {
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

pub fn local_path(_: &Path) -> bool {
    true
}

pub fn contains(parent: &Path, path: &Path) -> bool {
    path.starts_with(parent)
}

pub fn special(metadata: &Metadata) -> bool {
    metadata.file_type().is_symlink()
}

pub fn owned(_: &Path, metadata: &Metadata) -> bool {
    metadata.uid() == unsafe { libc::geteuid() }
}

pub fn owned_open(_: &File, metadata: &Metadata) -> bool {
    metadata.uid() == unsafe { libc::geteuid() }
}

pub fn directory_identity(path: &Path) -> io::Result<Identity> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir() || special(&meta) {
        return Err(io::Error::other(crate::i18n::text("папка изменилась")));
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
        match fs::read_to_string(path.join("stat")) {
            Ok(stat) if process_is_dead(&stat) => continue,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            _ => {}
        }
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

fn process_is_dead(stat: &str) -> bool {
    // comm is enclosed in parentheses and may itself contain ')'.
    stat.rsplit_once(") ").is_some_and(|(_, fields)| {
        matches!(
            fields.split_ascii_whitespace().next(),
            Some("Z" | "X" | "x")
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn shared_temp_is_rejected_and_private_profile_temp_is_allowed() {
        let profile = tempfile::tempdir().unwrap();
        let cache = profile.path().join(".cache");
        let temp = profile.path().join("tmp");
        fs::create_dir(&temp).unwrap();
        fs::set_permissions(&temp, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(user_temp(profile.path(), &cache, &temp), temp);
        assert_eq!(
            user_temp(profile.path(), &cache, Path::new("/tmp")),
            cache.join("DiskReview/tmp")
        );
        fs::set_permissions(&temp, fs::Permissions::from_mode(0o777)).unwrap();
        assert_eq!(
            user_temp(profile.path(), &cache, &temp),
            cache.join("DiskReview/tmp")
        );
    }

    #[test]
    fn ignores_zombies_and_dead_processes_without_misreading_comm() {
        assert!(process_is_dead("123 (Discord Canary) Z 1 2"));
        assert!(process_is_dead("124 (nested) name) X 1 2"));
        assert!(process_is_dead("125 (cache) x 1 2"));
        assert!(!process_is_dead("126 (looks) Z like a state) S 1 2"));
        assert!(!process_is_dead("127 (firefox) R 1 2"));
        assert!(!process_is_dead("invalid process record"));
    }
}

#[cfg(test)]
mod mount_tests {
    use super::*;

    #[test]
    fn mount_guard_distinguishes_bind_mounts_on_the_same_device() {
        let home = Mount { device: 8, id: 101 };
        assert!(home.require(home).is_ok());
        assert!(home.require(Mount { device: 8, id: 102 }).is_err());
        assert!(home.require(Mount { device: 9, id: 101 }).is_err());
        let fixture = tempfile::tempdir().unwrap();
        let child = fixture.path().join("subfolder");
        fs::create_dir(&child).unwrap();
        assert_eq!(mount_of(fixture.path()).unwrap(), mount_of(&child).unwrap());
    }
}
