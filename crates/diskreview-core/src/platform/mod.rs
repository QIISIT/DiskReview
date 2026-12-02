use directories::{BaseDirs, UserDirs};
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "windows")]
mod windows;

#[cfg(target_os = "linux")]
use linux as os;
#[cfg(target_os = "windows")]
use windows as os;

#[cfg(target_os = "windows")]
pub use os::open_idle_file;
#[cfg(windows)]
pub(crate) use os::token_info;
pub use os::{
    contains, directory_identity, identity, open_file, owned, owned_open, process_names, special,
};

#[cfg(test)]
pub(crate) fn test_tempdir() -> tempfile::TempDir {
    #[cfg(windows)]
    windows::set_fixture_owner();
    tempfile::tempdir().unwrap()
}

#[cfg(test)]
pub(crate) fn test_tempdir_in(path: &Path) -> tempfile::TempDir {
    #[cfg(windows)]
    windows::set_fixture_owner();
    tempfile::tempdir_in(path).unwrap()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    Chromium,
    ChromiumApp,
    Firefox,
    Temp,
    #[cfg(target_os = "windows")]
    NvidiaShader,
    #[cfg(target_os = "windows")]
    CrashReport,
    Custom,
    Review,
}

impl SourceKind {
    pub(crate) fn requires_closed_app(self) -> bool {
        matches!(self, Self::Chromium | Self::ChromiumApp | Self::Firefox)
    }
}

pub struct Source {
    pub root: PathBuf,
    pub mask: Option<String>,
    pub label: &'static str,
    pub kind: SourceKind,
}

pub fn sources(deep: bool) -> (Vec<Source>, Vec<String>) {
    let Some(base) = BaseDirs::new() else {
        return (
            Vec::new(),
            vec![crate::i18n::text("Папка профиля пользователя недоступна.").into()],
        );
    };
    let (cache, temp, browsers) = os::cache_paths(&base);
    let mut notes = Vec::new();
    let mut sources = Vec::new();
    if contains(base.home_dir(), cache) && cache != base.home_dir() {
        let mut chromium = browsers
            .into_iter()
            .zip(["Chrome", "Chromium", "Edge"])
            .map(|(dir, label)| (cache.join(dir), label))
            .collect::<Vec<_>>();
        if deep {
            chromium.extend(os::extra_chromium(&base));
        }
        for (root, label) in chromium {
            let mut profiles = match profiles(&root, |name| {
                name == "Default"
                    || name
                        .strip_prefix("Profile ")
                        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            }) {
                Ok(profiles) => profiles,
                Err(error) => {
                    push_source_error(&mut notes, &root, error);
                    continue;
                }
            };
            if !deep {
                profiles.truncate(1);
            }
            for profile in profiles {
                for subdir in ["Cache/Cache_Data", "Code Cache/js", "Code Cache/wasm"] {
                    sources.push(Source {
                        mask: None,
                        root: profile.join(subdir),
                        label,
                        kind: SourceKind::Chromium,
                    });
                }
            }
        }
        for root in os::firefox_locations(&base, deep) {
            let mut profiles = match profiles(&root, |name| !name.starts_with('.')) {
                Ok(profiles) => profiles,
                Err(error) => {
                    push_source_error(&mut notes, &root, error);
                    continue;
                }
            };
            if !deep {
                profiles.retain(|path| path.join("cache2/entries").is_dir());
                profiles.truncate(1);
            }
            sources.extend(profiles.into_iter().map(|path| Source {
                mask: None,
                root: path.join("cache2/entries"),
                label: "Firefox",
                kind: SourceKind::Firefox,
            }));
        }
    } else {
        notes.push(
            crate::i18n::text(
                "Каталог кэша находится вне домашнего профиля. Кэши браузеров пропущены.",
            )
            .into(),
        );
    }
    if contains(base.home_dir(), &temp) && (cfg!(target_os = "windows") || deep) {
        sources.push(Source {
            mask: None,
            root: temp,
            label: crate::i18n::text("Временные файлы"),
            kind: SourceKind::Temp,
        });
    }
    if deep {
        // These are dedicated app caches and diagnostic directories, never profile roots.
        sources.extend(
            os::deep_cleanup_sources(&base)
                .into_iter()
                .filter(|source| {
                    contains(base.home_dir(), &source.root) && source.root != base.home_dir()
                }),
        );
    }
    (sources, notes)
}

pub fn include_custom(
    sources: &mut Vec<Source>,
    rules: &[crate::custom_rules::CustomRule],
    notes: &mut Vec<String>,
) {
    for rule in rules {
        let folder = rule.folder();
        let result = crate::custom_rules::CustomRule::new(folder.to_owned(), rule.masks());
        if result.is_err()
            || sources
                .iter()
                .any(|source| crate::custom_rules::overlap(&source.root, folder))
        {
            notes.push(localized_format!("Пользовательское правило пропущено: {}. Проверьте, доступна ли папка и не пересекается ли она с системным источником.", folder.display()));
            continue;
        }
        sources.push(Source {
            root: folder.to_owned(),
            mask: Some(rule.masks().to_owned()),
            label: crate::i18n::text("Свои правила"),
            kind: SourceKind::Custom,
        });
    }
}

pub(crate) fn profiles(
    root: &Path,
    matches_name: impl Fn(&str) -> bool,
) -> io::Result<Vec<PathBuf>> {
    checked_directory(root)?;
    let mut paths = Vec::new();
    for (index, entry) in fs::read_dir(root)?.enumerate() {
        if index == 256 {
            return Err(io::Error::other(crate::i18n::text(
                "найдено слишком много записей профиля браузера",
            )));
        }
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        if entry.file_name().to_str().is_some_and(&matches_name) {
            paths.push(entry.path());
        }
    }
    paths.sort();
    Ok(paths)
}

fn push_source_error(notes: &mut Vec<String>, path: &Path, error: io::Error) {
    if error.kind() != io::ErrorKind::NotFound {
        notes.push(localized_format!(
            "Источник {} пропущен: {error}",
            path.display(),
            error = error
        ));
    }
}

pub fn personal_directories() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(user) = UserDirs::new() {
        paths.extend(
            [
                user.audio_dir(),
                user.desktop_dir(),
                user.document_dir(),
                user.download_dir(),
                user.picture_dir(),
                user.public_dir(),
                user.template_dir(),
                user.video_dir(),
            ]
            .into_iter()
            .flatten()
            .filter(|path| *path != user.home_dir())
            .map(Path::to_path_buf),
        );
    }
    if let Some(base) = BaseDirs::new() {
        for name in [
            "Desktop",
            "Documents",
            "Downloads",
            "Music",
            "Pictures",
            "Videos",
            "OneDrive",
        ] {
            paths.push(base.home_dir().join(name));
        }
    }
    for key in ["OneDrive", "OneDriveConsumer", "OneDriveCommercial"] {
        if let Some(path) = std::env::var_os(key)
            .map(PathBuf::from)
            .filter(|path| valid_path(path))
        {
            paths.push(path);
        }
    }
    paths
}

pub fn valid_path(path: &Path) -> bool {
    path.is_absolute()
        && os::local_path(path)
        && !path.components().any(|part| part == Component::ParentDir)
}

pub(crate) fn sensitive_path(path: &Path, verified_cache: bool) -> bool {
    let parts: Vec<_> = path
        .components()
        .filter_map(|part| part.as_os_str().to_str().map(str::to_ascii_lowercase))
        .collect();
    let Some((name, folders)) = parts.split_last() else {
        return false;
    };
    if crate::rules::credential_name(name)
        || [
            "cookies",
            "cookies-journal",
            "cookies.sqlite",
            "logins.json",
            "login data",
            "login data for account",
            "key4.db",
            "web data",
            "local state",
        ]
        .contains(&name.as_str())
        || folders.iter().any(|part| {
            matches!(
                part.as_str(),
                ".ssh"
                    | ".gnupg"
                    | ".aws"
                    | ".kube"
                    | ".azure"
                    | ".docker"
                    | "1password"
                    | "bitwarden"
                    | "keepass"
                    | "keepassxc"
                    | "lastpass"
                    | "enpass"
                    | "proton pass"
                    | "protonpass"
                    | "password safe"
            )
        })
    {
        return true;
    }
    !verified_cache
        && folders.iter().any(|part| {
            matches!(
                part.as_str(),
                ".config"
                    | ".mozilla"
                    | "user data"
                    | "firefox"
                    | "chromium"
                    | "google-chrome"
                    | "google-chrome-beta"
                    | "brave-browser"
                    | "microsoft-edge"
                    | "vivaldi"
                    | "opera"
                    | "opera stable"
                    | "thunderbird"
            )
        })
}

#[cfg(target_os = "linux")]
fn home_mount(path: &Path) -> io::Result<Option<(PathBuf, os::Mount)>> {
    let Some(base) = BaseDirs::new() else {
        return Ok(None);
    };
    let home = base.home_dir();
    if path.starts_with(home) {
        Ok(Some((home.to_owned(), os::mount_of(home)?)))
    } else {
        Ok(None)
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn check_home_mount(path: &Path) -> io::Result<()> {
    if let Some((_, expected)) = home_mount(path)? {
        expected.require(os::mount_of(path)?)?;
    }
    Ok(())
}

pub fn checked_directory(path: &Path) -> io::Result<()> {
    if !valid_path(path) {
        return Err(io::Error::other(crate::i18n::text(
            "укажите абсолютный путь без переходов к родителю",
        )));
    }
    #[cfg(target_os = "linux")]
    let home = home_mount(path)?;
    let ancestors: Vec<_> = path.ancestors().collect();
    for part in ancestors.into_iter().rev() {
        // A Windows drive prefix (C:) alone is not a directory path.
        if !part.has_root() {
            continue;
        }
        #[cfg(target_os = "linux")]
        if let Some((home, expected)) = &home
            && part.starts_with(home)
        {
            expected.require(os::mount_of(part)?)?;
        }
        let metadata = fs::symlink_metadata(part)?;
        if !metadata.is_dir() || special(&metadata) {
            return Err(io::Error::other(crate::i18n::text(
                "путь содержит ссылку, точку перенаправления или специальную запись",
            )));
        }
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    pub volume: u64,
    pub entry: u64,
    pub links: u64,
}
