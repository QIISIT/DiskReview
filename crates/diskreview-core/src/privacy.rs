//! Explicitly requested cleanup of Windows user activity records.

mod registry;

use crate::{operations, platform, scan, state::State};
use directories::BaseDirs;
use std::collections::BTreeSet;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Category {
    Recent,
    JumpLists,
    Explorer,
    Thumbnails,
    History,
    Cookies,
}

impl Category {
    pub fn label(self) -> &'static str {
        match self {
            Self::Recent => crate::i18n::text("Недавние файлы"),
            Self::JumpLists => crate::i18n::text("Списки переходов"),
            Self::Explorer => crate::i18n::text("История Проводника и «Выполнить»"),
            Self::Thumbnails => crate::i18n::text("Кэш эскизов"),
            Self::History => crate::i18n::text("История браузеров"),
            Self::Cookies => crate::i18n::text("Cookies браузеров"),
        }
    }
}

const MAX_RESULTS: usize = 2_000;
const MAX_DIRECTORY_ENTRIES: usize = 20_000;

#[derive(Default)]
pub struct Plan {
    files: Vec<TraceFile>,
    keys: Vec<registry::Trace>,
    pub notes: Vec<String>,
    pub stopped: bool,
}

impl Plan {
    pub fn paths_requiring_confirmation(&self) -> Vec<PathBuf> {
        self.files
            .iter()
            .filter(|file| file.candidate.needs_path_confirmation())
            .map(|file| file.candidate.path().to_owned())
            .collect()
    }

    pub fn file_totals(&self) -> (usize, u64) {
        (
            self.files.len(),
            self.files
                .iter()
                .fold(0u64, |sum, f| sum.saturating_add(f.candidate.size())),
        )
    }
    pub fn rows(&self) -> impl Iterator<Item = (Category, String)> + '_ {
        self.files
            .iter()
            .map(|item| {
                (
                    item.kind.category(),
                    item.candidate.path().display().to_string(),
                )
            })
            .chain(self.keys.iter().map(|key| (key.category(), key.label())))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FileKind {
    Shortcut,
    AutomaticJump,
    CustomJump,
    Thumbnail,
    History,
    Cookies,
}

impl FileKind {
    fn category(self) -> Category {
        match self {
            Self::Shortcut => Category::Recent,
            Self::AutomaticJump | Self::CustomJump => Category::JumpLists,
            Self::Thumbnail => Category::Thumbnails,
            Self::History => Category::History,
            Self::Cookies => Category::Cookies,
        }
    }

    fn matches(self, name: &str) -> bool {
        let name = name.to_ascii_lowercase();
        let jump = |suffix| {
            name.strip_suffix(suffix).is_some_and(|stem| {
                stem.len() == 16 && stem.bytes().all(|ch| ch.is_ascii_hexdigit())
            })
        };
        match self {
            Self::Shortcut => name.ends_with(".lnk"),
            Self::AutomaticJump => jump(".automaticdestinations-ms"),
            Self::CustomJump => jump(".customdestinations-ms"),
            Self::Thumbnail => name.starts_with("thumbcache_") && name.ends_with(".db"),
            Self::History => name == "history",
            Self::Cookies => matches!(name.as_str(), "cookies" | "cookies.sqlite"),
        }
    }

    fn signature(self, bytes: &[u8]) -> bool {
        match self {
            Self::Shortcut => bytes.starts_with(&[
                0x4c, 0, 0, 0, 1, 0x14, 2, 0, 0, 0, 0, 0, 0xc0, 0, 0, 0, 0, 0, 0, 0x46,
            ]),
            Self::AutomaticJump => {
                bytes.starts_with(&[0xd0, 0xcf, 0x11, 0xe0, 0xa1, 0xb1, 0x1a, 0xe1])
            }
            Self::CustomJump => bytes.starts_with(&[2, 0, 0, 0]),
            Self::Thumbnail => bytes.starts_with(b"CMMM") || bytes.starts_with(b"IMMM"),
            Self::History | Self::Cookies => bytes.starts_with(b"SQLite format 3\0"),
        }
    }
}

struct TraceFile {
    candidate: scan::Candidate,
    kind: FileKind,
    browser: Option<&'static str>,
}

fn snapshot(path: &Path, kind: FileKind) -> io::Result<scan::Candidate> {
    if matches!(kind, FileKind::History | FileKind::Cookies) {
        for suffix in ["-wal", "-shm", "-journal"] {
            let mut sidecar = path.as_os_str().to_owned();
            sidecar.push(suffix);
            match fs::symlink_metadata(sidecar) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                _ => {
                    return Err(io::Error::other(crate::i18n::text(
                        "База данных имеет активный или незавершённый журнал.",
                    )));
                }
            }
        }
    }
    let (candidate, _) = scan::personal_snapshot(path)?;
    let mut file = platform::open_idle_file(path)?;
    let meta = file.metadata()?;
    if platform::identity(&file, &meta)? != candidate.identity
        || !meta.is_file()
        || platform::special(&meta)
    {
        return Err(io::Error::other(crate::i18n::text(
            "Файл изменился во время проверки.",
        )));
    }
    let mut bytes = Vec::with_capacity(20);
    file.by_ref().take(20).read_to_end(&mut bytes)?;
    if !kind.signature(&bytes) {
        return Err(io::Error::other(crate::i18n::text(
            "Формат файла не совпадает с назначением.",
        )));
    }
    drop(file);
    if scan::personal_snapshot(path)?.0 != candidate {
        return Err(io::Error::other(crate::i18n::text(
            "Файл изменился во время проверки.",
        )));
    }
    Ok(candidate)
}

pub fn scan(selected: &[Category], stop: &AtomicBool) -> Result<Plan, String> {
    if selected.is_empty() {
        return Ok(Plan::default());
    }
    let base = BaseDirs::new().ok_or(crate::i18n::text("Профиль Windows недоступен."))?;
    let state = State::open().map_err(|error| error.to_string())?;
    let exclusions = state.exclusions().map_err(|error| error.to_string())?;
    let mut plan = Plan::default();
    let mut folder = |path: PathBuf, kind, browser| {
        if !stop.load(Ordering::Relaxed)
            && selected.contains(&FileKind::category(kind))
            && platform::contains(base.home_dir(), &path)
        {
            plan.add_directory(&path, kind, browser, &exclusions, stop);
        }
    };

    let recent = base.config_dir().join("Microsoft/Windows/Recent");
    folder(recent.clone(), FileKind::Shortcut, None);
    folder(
        recent.join("AutomaticDestinations"),
        FileKind::AutomaticJump,
        None,
    );
    folder(
        recent.join("CustomDestinations"),
        FileKind::CustomJump,
        None,
    );
    folder(
        base.data_local_dir().join("Microsoft/Windows/Explorer"),
        FileKind::Thumbnail,
        None,
    );

    if selected.contains(&Category::History) || selected.contains(&Category::Cookies) {
        let (sources, _) = platform::sources(true);
        for source in sources {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            if source.kind != platform::SourceKind::Chromium
                || source.root.file_name().and_then(|name| name.to_str()) != Some("Cache_Data")
            {
                continue;
            }
            if let Some(profile) = source.root.parent().and_then(Path::parent) {
                folder(profile.into(), FileKind::History, Some(source.label));
                folder(profile.into(), FileKind::Cookies, Some(source.label));
                folder(
                    profile.join("Network"),
                    FileKind::Cookies,
                    Some(source.label),
                );
            }
        }
        if selected.contains(&Category::Cookies) {
            let profiles = base.config_dir().join("Mozilla/Firefox/Profiles");
            if let Ok(paths) = platform::profiles(&profiles, |name| !name.starts_with('.')) {
                for path in paths {
                    folder(path, FileKind::Cookies, Some("Firefox"));
                }
            }
        }
    }

    if !stop.load(Ordering::Relaxed) {
        plan.keys = registry::scan(selected, stop, &mut plan.notes);
    }
    plan.stopped = stop.load(Ordering::Relaxed);
    Ok(plan)
}

impl Plan {
    fn add_directory(
        &mut self,
        path: &Path,
        kind: FileKind,
        browser: Option<&'static str>,
        exclusions: &[PathBuf],
        stop: &AtomicBool,
    ) {
        let entries = platform::checked_directory(path).and_then(|()| fs::read_dir(path));
        let entries = match entries {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return,
            Err(error) => {
                push_note(&mut self.notes, format!("{}: {error}", path.display()));
                return;
            }
        };
        for (index, entry) in entries.enumerate() {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            if index == MAX_DIRECTORY_ENTRIES || self.files.len() >= MAX_RESULTS {
                push_note(
                    &mut self.notes,
                    localized_format!("Лимит проверки: {}", path.display()),
                );
                break;
            }
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    push_note(&mut self.notes, format!("{}: {error}", path.display()));
                    continue;
                }
            };
            if !entry
                .file_name()
                .to_str()
                .is_some_and(|name| kind.matches(name))
            {
                continue;
            }
            let path = entry.path();
            if scan::is_excluded(&path, exclusions) {
                continue;
            }
            match snapshot(&path, kind) {
                Ok(candidate) => self.files.push(TraceFile {
                    candidate,
                    kind,
                    browser,
                }),
                Err(error) => push_note(&mut self.notes, format!("{}: {error}", path.display())),
            }
        }
    }
}

pub struct Cleanup {
    pub moved: usize,
    pub registry_values: usize,
    pub skipped: usize,
    pub notes: Vec<String>,
}

pub fn clean(
    plan: Plan,
    stop: &AtomicBool,
    mode: operations::RemovalMode,
) -> Result<Cleanup, String> {
    let mut state = State::open().map_err(|error| error.to_string())?;
    let _lock = state.cleanup_lock().map_err(|error| error.to_string())?;
    let mut result = Cleanup {
        moved: 0,
        registry_values: 0,
        skipped: 0,
        notes: Vec::new(),
    };
    if plan.stopped {
        return Err(crate::i18n::text("Запустите проверку заново после остановки.").into());
    }
    for item in plan.files {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let candidate = &item.candidate;
        let outcome = operations::process(
            &mut state,
            candidate,
            mode,
            |mut exclusions| {
                exclusions.extend(platform::personal_directories());
                if scan::is_excluded(candidate.path(), &exclusions) {
                    return Err(io::Error::other(crate::i18n::text(
                        "Путь защищён исключением.",
                    )));
                }
                if let Some(app) = item.browser {
                    operations::ensure_cache_apps_closed(&BTreeSet::from([app]))
                        .map_err(io::Error::other)?;
                }
                if snapshot(candidate.path(), item.kind)? != *candidate {
                    return Err(io::Error::other(crate::i18n::text(
                        "Файл изменился после проверки.",
                    )));
                }
                Ok(())
            },
            &mut |file| mode.remove(file),
        );
        if matches!(
            outcome.outcome,
            operations::Outcome::Moved | operations::Outcome::Deleted
        ) {
            result.moved += 1;
        } else {
            result.skipped += 1;
            push_note(
                &mut result.notes,
                format!("{}: {}", candidate.path().display(), outcome.message),
            );
        }
    }
    if !stop.load(Ordering::Relaxed) && !plan.keys.is_empty() {
        match registry::remove(&plan.keys) {
            Ok(count) => result.registry_values = count,
            Err(error) => {
                result.skipped += plan.keys.len();
                push_note(
                    &mut result.notes,
                    localized_format!("Реестр: {error}", error = error),
                );
            }
        }
    }
    if stop.load(Ordering::Relaxed) {
        push_note(
            &mut result.notes,
            crate::i18n::text("Очистка остановлена.").into(),
        );
    }
    Ok(result)
}

pub fn backups() -> Result<Vec<PathBuf>, String> {
    registry::directory()
        .and_then(|directory| crate::registry_values::backups(&directory))
        .map_err(|error| error.to_string())
}

pub fn restore(path: &Path) -> Result<usize, String> {
    let state = State::open().map_err(|error| error.to_string())?;
    let _lock = state.cleanup_lock().map_err(|error| error.to_string())?;
    registry::restore(path).map_err(|error| error.to_string())
}

fn push_note(notes: &mut Vec<String>, note: String) {
    if notes.len() < 25 {
        notes.push(note);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_known_filenames_are_eligible() {
        assert!(FileKind::AutomaticJump.matches("123456789abcdef0.automaticDestinations-ms"));
        assert!(!FileKind::AutomaticJump.matches("test.automaticDestinations-ms"));
        assert!(!FileKind::Thumbnail.matches("iconcache_32.db"));
        assert!(!FileKind::History.matches("places.sqlite"));
        assert!(!FileKind::Cookies.matches("Cookies-wal"));
        assert!(!FileKind::Cookies.signature(b"unrelated user data"));
    }

    #[test]
    fn sqlite_sidecars_and_replaced_files_fail_recheck() {
        let temp = crate::platform::test_tempdir();
        let path = temp.path().join("Cookies");
        fs::write(&path, b"SQLite format 3\0\x01").unwrap();
        let before = snapshot(&path, FileKind::Cookies).unwrap();
        fs::write(temp.path().join("Cookies-wal"), b"").unwrap();
        assert!(snapshot(&path, FileKind::Cookies).is_err());
        fs::remove_file(temp.path().join("Cookies-wal")).unwrap();
        fs::write(&path, b"SQLite format 3\0changed").unwrap();
        assert_ne!(snapshot(&path, FileKind::Cookies).unwrap(), before);
    }

    #[test]
    fn empty_opt_in_never_opens_sources() {
        assert_eq!(
            scan(&[], &AtomicBool::new(false)).unwrap().rows().count(),
            0
        );
    }
}
