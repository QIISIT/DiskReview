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

pub use os::{contains, directory_identity, identity, open_file, owned, special};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    Chromium,
    Temp,
    Review,
}

pub struct Source {
    pub root: PathBuf,
    pub label: &'static str,
    pub kind: SourceKind,
}

pub fn sources() -> (Vec<Source>, Vec<String>) {
    let Some(base) = BaseDirs::new() else {
        return (
            Vec::new(),
            vec!["Папка профиля пользователя недоступна.".into()],
        );
    };
    let (cache, temp, browsers) = os::cache_paths(&base);

    let mut notes = Vec::new();
    let mut sources = Vec::new();
    if contains(base.home_dir(), cache) && cache != base.home_dir() {
        for (browser, label) in browsers.into_iter().zip(["Chrome", "Chromium", "Edge"]) {
            let root = cache.join(browser);
            match browser_profiles(&root) {
                Ok(profiles) => sources.extend(profiles.into_iter().map(|path| Source {
                    root: path.join("Cache").join("Cache_Data"),
                    label,
                    kind: SourceKind::Chromium,
                })),
                Err(e) => push_source_error(&mut notes, &root, e),
            }
        }
    } else {
        notes
            .push("Каталог кэша находится вне домашнего профиля. Кэши браузеров пропущены.".into());
    }
    if cfg!(target_os = "linux") || contains(base.home_dir(), &temp) {
        sources.push(Source {
            root: temp,
            label: "Временные файлы",
            kind: SourceKind::Temp,
        });
    }
    (sources, notes)
}

fn browser_profiles(root: &Path) -> io::Result<Vec<PathBuf>> {
    checked_directory(root)?;
    let mut paths = Vec::new();
    for (index, entry) in fs::read_dir(root)?.enumerate() {
        if index == 256 {
            return Err(io::Error::other(
                "найдено слишком много записей профиля браузера",
            ));
        }
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if name == "Default"
            || name.strip_prefix("Profile ").is_some_and(|number| {
                !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
            })
        {
            paths.push(entry.path());
        }
    }
    paths.sort();
    Ok(paths)
}

fn push_source_error(notes: &mut Vec<String>, path: &Path, error: io::Error) {
    if error.kind() != io::ErrorKind::NotFound {
        notes.push(format!("Источник {} пропущен: {error}", path.display()));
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

pub fn checked_directory(path: &Path) -> io::Result<()> {
    if !valid_path(path) {
        return Err(io::Error::other(
            "укажите абсолютный путь без переходов к родителю",
        ));
    }
    let ancestors: Vec<_> = path.ancestors().collect();
    for part in ancestors.into_iter().rev() {
        // A Windows drive prefix (C:) alone is not a directory path.
        if !part.has_root() {
            continue;
        }
        let metadata = fs::symlink_metadata(part)?;
        if !metadata.is_dir() || special(&metadata) {
            return Err(io::Error::other(
                "путь содержит ссылку, точку перенаправления или специальную запись",
            ));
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
