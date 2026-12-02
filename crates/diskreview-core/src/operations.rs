use crate::platform::{self, Source};
use crate::scan::{self, Candidate};
use crate::state::State;
use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Moved,
    Deleted,
    Skipped,
    Failed,
    Verify,
}

impl Outcome {
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::Moved => "moved",
            Self::Deleted => "deleted",
            Self::Skipped => "skipped",
            Self::Failed => "failed",
            Self::Verify => "verify",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum RemovalMode {
    #[default]
    Trash,
    Permanent,
    PermanentReviewed,
}

impl RemovalMode {
    pub(crate) fn remove(self, file: &Candidate) -> io::Result<()> {
        match self {
            Self::Trash => crate::recycle::put(file),
            Self::Permanent => crate::permanent::remove(file, false),
            Self::PermanentReviewed => crate::permanent::remove(file, true),
        }
    }
    pub(crate) fn is_permanent(self) -> bool {
        matches!(self, Self::Permanent | Self::PermanentReviewed)
    }

    fn success(self) -> Outcome {
        match self {
            Self::Trash => Outcome::Moved,
            Self::Permanent | Self::PermanentReviewed => Outcome::Deleted,
        }
    }
}

pub struct ItemResult {
    pub path: PathBuf,
    pub outcome: Outcome,
    pub message: String,
}

#[derive(Default)]
pub struct Batch {
    pub items: Vec<ItemResult>,
    pub moved_bytes: u64,
    pub stopped: bool,
    pub pause_reason: Option<String>,
}

pub fn clean(
    items: &[Candidate],
    stop: &AtomicBool,
    progress: impl FnMut(usize, usize),
) -> Result<Batch, String> {
    clean_confirmed(items, stop, RemovalMode::Trash, progress)
}

pub fn clean_confirmed(
    items: &[Candidate],
    stop: &AtomicBool,
    mode: RemovalMode,
    progress: impl FnMut(usize, usize),
) -> Result<Batch, String> {
    clean_items(items, stop, mode, progress, false)
}

pub fn clean_scheduled(report: &scan::Report) -> Result<Batch, String> {
    let items: Vec<_> = report
        .rows
        .iter()
        .filter(|r| {
            !r.manual
                && matches!(
                    r.category,
                    scan::Category::Temporary
                        | scan::Category::WebCache
                        | scan::Category::CodeCache
                        | scan::Category::ApplicationCache
                )
        })
        .filter_map(scan::Row::candidate)
        .cloned()
        .collect();
    clean_items(
        &items,
        &AtomicBool::new(false),
        RemovalMode::Trash,
        |_, _| {},
        true,
    )
}
fn clean_items(
    items: &[Candidate],
    stop: &AtomicBool,
    mode: RemovalMode,
    mut progress: impl FnMut(usize, usize),
    scheduled: bool,
) -> Result<Batch, String> {
    let mut state = State::open().map_err(|error| error.to_string())?;
    let _lock = state.cleanup_lock().map_err(|error| error.to_string())?;
    if scheduled
        && !(state.read_schedule().map_err(|e| e.to_string())?.enabled
            && state.auto_safe().map_err(|e| e.to_string())?)
    {
        return Ok(Batch::default());
    }
    state.scheduled_operation = scheduled;
    let apps: BTreeSet<_> = items.iter().filter_map(|item| item.browser).collect();
    let interval = Duration::from_secs(1);
    let mut last_probe = None;
    let mut running = Ok(BTreeSet::new());
    let (mut sources, mut notes) = platform::sources(true);
    let custom = state.custom_rules().map_err(|error| error.to_string())?;
    platform::include_custom(&mut sources, &custom, &mut notes);
    Ok(execute(
        &mut state,
        items,
        &sources,
        mode,
        stop,
        |index, total| {
            progress(index, total);
            let Some(app) = items[index - 1].browser else {
                return Ok(());
            };
            if last_probe.is_none_or(|time: Instant| time.elapsed() >= interval) {
                running = running_cache_apps(&apps);
                last_probe = Some(Instant::now());
            }
            match &running {
                Ok(apps) if apps.contains(app) => Err(localized_format!(
                    "Закройте {app} и повторите перенос.",
                    app = app
                )),
                Ok(_) => Ok(()),
                Err(reason) => Err(reason.clone()),
            }
        },
        |file| mode.remove(file),
    ))
}

pub struct PersonalFile(Candidate, bool);

impl PersonalFile {
    #[cfg(windows)]
    pub(crate) fn stamp(&self) -> scan::FileStamp {
        self.0.stamp()
    }

    pub fn size(&self) -> u64 {
        self.0.size()
    }

    pub fn path(&self) -> &Path {
        self.0.path()
    }

    pub fn is_personal(&self) -> bool {
        self.1
    }
}

/// Capture the identity of the single file before asking for confirmation.
pub fn prepare_personal_file(path: &Path) -> io::Result<PersonalFile> {
    let (candidate, personal) = scan::personal_snapshot(path)?;
    Ok(PersonalFile(candidate, personal))
}

pub fn remove_personal_file(
    file: &PersonalFile,
    stop: &AtomicBool,
    mode: RemovalMode,
) -> Result<Batch, String> {
    let mut state = State::open().map_err(|error| error.to_string())?;
    let _lock = state.cleanup_lock().map_err(|error| error.to_string())?;
    if stop.load(Ordering::Relaxed) {
        return Ok(Batch {
            stopped: true,
            ..Batch::default()
        });
    }
    let candidate = &file.0;
    let (sources, _) = platform::sources(true);
    let apps = sources
        .iter()
        .filter_map(|source| {
            (source.kind.requires_closed_app() && platform::contains(&source.root, &candidate.path))
                .then_some(source.label)
        })
        .collect();
    ensure_cache_apps_closed(&apps)?;
    let item = process(
        &mut state,
        candidate,
        mode,
        |exclusions| recheck_personal(file, &exclusions),
        &mut |file| mode.remove(file),
    );
    let moved_bytes = if item.outcome == mode.success() {
        candidate.size()
    } else {
        0
    };
    Ok(Batch {
        items: vec![item],
        moved_bytes,
        stopped: false,
        pause_reason: None,
    })
}

fn recheck_personal(file: &PersonalFile, exclusions: &[PathBuf]) -> io::Result<()> {
    let candidate = &file.0;
    if scan::is_excluded(candidate.path(), exclusions) {
        return Err(io::Error::other(crate::i18n::text(
            "Путь защищён пользовательским исключением.",
        )));
    }
    let (current, personal) = scan::personal_snapshot(candidate.path())?;
    if current != *candidate || personal != file.1 {
        return Err(io::Error::other(crate::i18n::text(
            "Файл изменился после подтверждения.",
        )));
    }
    Ok(())
}

pub(crate) fn ensure_cache_apps_closed(apps: &BTreeSet<&str>) -> Result<(), String> {
    let running = running_cache_apps(apps)?;
    if running.is_empty() {
        return Ok(());
    }
    Err(localized_format!(
        "Закройте следующие приложения и повторите перенос. {}",
        running.into_iter().collect::<Vec<_>>().join(", ")
    ))
}

fn running_cache_apps<'a>(apps: &BTreeSet<&'a str>) -> Result<BTreeSet<&'a str>, String> {
    if apps.is_empty() {
        return Ok(BTreeSet::new());
    }
    let processes = platform::process_names().map_err(|error| {
        localized_format!(
            "Не удалось проверить, закрыты ли приложения. {error}",
            error = error
        )
    })?;
    Ok(apps
        .iter()
        .copied()
        .filter(|app| processes.iter().any(|name| is_cache_app_process(app, name)))
        .collect())
}

fn is_cache_app_process(app: &str, name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    let name = name.strip_suffix(".exe").unwrap_or(&name);
    match app {
        "Firefox" => matches!(name, "firefox" | "firefox-esr" | "firefox-bin"),
        "Chrome" => matches!(name, "chrome" | "google-chrome" | "google-chrome-stable"),
        "Chrome Beta" => matches!(name, "chrome" | "google-chrome-beta"),
        "Chromium" => matches!(name, "chrome" | "chromium" | "chromium-browser"),
        "Edge" => matches!(name, "msedge" | "microsoft-edge" | "microsoft-edge-stable"),
        "Brave" => matches!(name, "brave" | "brave-browser" | "brave-browser-stable"),
        "Vivaldi" => matches!(name, "vivaldi" | "vivaldi-bin" | "vivaldi-stable"),
        "Discord" => name == "discord",
        "Slack" => name == "slack",
        "Visual Studio Code" => matches!(name, "code" | "code-oss"),
        "Visual Studio Code Insiders" => matches!(name, "code - insiders" | "code-insiders"),
        "Discord Canary" => matches!(name, "discordcanary" | "discord-canary"),
        _ => false,
    }
}

pub fn open_trash() -> io::Result<()> {
    crate::recycle::open()
}

fn execute(
    state: &mut State,
    items: &[Candidate],
    sources: &[Source],
    mode: RemovalMode,
    stop: &AtomicBool,
    mut progress: impl FnMut(usize, usize) -> Result<(), String>,
    mut move_to_trash: impl FnMut(&Candidate) -> io::Result<()>,
) -> Batch {
    let mut batch = Batch::default();
    let mut deferred = BTreeSet::new();
    for (index, candidate) in items.iter().enumerate() {
        if stop.load(Ordering::Relaxed) {
            batch.stopped = true;
            break;
        }
        if let Err(reason) = progress(index + 1, items.len()) {
            deferred.insert(reason);
            continue;
        }
        let item = process(
            state,
            candidate,
            mode,
            |mut exclusions| {
                exclusions.extend(platform::personal_directories());
                scan::recheck(candidate, sources, &exclusions)
            },
            &mut move_to_trash,
        );
        if item.outcome == mode.success() {
            batch.moved_bytes = batch.moved_bytes.saturating_add(candidate.size);
        }
        batch.items.push(item);
    }
    if !deferred.is_empty() {
        batch.pause_reason = Some(deferred.into_iter().collect::<Vec<_>>().join(" "));
    }
    batch
}

pub(crate) fn process(
    state: &mut State,
    candidate: &Candidate,
    mode: RemovalMode,
    recheck: impl FnOnce(Vec<PathBuf>) -> io::Result<()>,
    move_to_trash: &mut impl FnMut(&Candidate) -> io::Result<()>,
) -> ItemResult {
    let result = |outcome, message| ItemResult {
        path: candidate.path.clone(),
        outcome,
        message,
    };
    let (id, exclusions) = match state.cleanup_intent(candidate, mode) {
        Ok(value) => value,
        Err(error) => return result(Outcome::Skipped, error.to_string()),
    };
    let (outcome, message) = match recheck(exclusions) {
        Err(error) => (Outcome::Skipped, error.to_string()),
        Ok(()) => {
            let moved = move_to_trash(candidate);
            match (moved, fs::symlink_metadata(&candidate.path)) {
                (Ok(()), Err(error))
                    if error.kind() == io::ErrorKind::NotFound && scan::same_parent(candidate) =>
                {
                    match mode {
                        RemovalMode::Trash => {
                            (Outcome::Moved, "Передано системной корзине.".into())
                        }
                        RemovalMode::Permanent | RemovalMode::PermanentReviewed => (
                            Outcome::Deleted,
                            crate::i18n::text("Удалено безвозвратно.").into(),
                        ),
                    }
                }
                (Err(error), _)
                    if error
                        .get_ref()
                        .is_some_and(|inner| inner.is::<crate::recycle::Unverified>()) =>
                {
                    (Outcome::Verify, error.to_string())
                }
                (Err(error), Ok(meta)) if same_entry(candidate, &meta) => {
                    (Outcome::Failed, format!("Файл остался на месте. {error}"))
                }
                (Err(error), Ok(meta)) if same_entry(candidate, &meta) => (
                    Outcome::Failed,
                    localized_format!("Файл остался на месте. {error}", error = error),
                ),
                (Err(_), Err(path_error))
                    if mode == RemovalMode::Trash
                        && path_error.kind() == io::ErrorKind::NotFound =>
                {
                    (
                        Outcome::Verify,
                        crate::recycle::Unverified::Missing.to_string(),
                    )
                }
                (result, _) => (
                    Outcome::Verify,
                    localized_format!(
                        "Проверьте исходный путь и корзину. {}",
                        result.err().map(|e| e.to_string()).unwrap_or_default()
                    ),
                ),
            }
        }
    };
    if let Err(error) = state.cleanup_finish(id, outcome, &message) {
        return result(
            Outcome::Verify,
            localized_format!("Не удалось записать итог: {error}", error = error),
        );
    }
    result(outcome, message)
}

fn same_entry(candidate: &Candidate, meta: &fs::Metadata) -> bool {
    if !meta.is_file() || platform::special(meta) {
        return false;
    }
    platform::open_file(&candidate.path)
        .and_then(|file| platform::identity(&file, &file.metadata()?))
        .is_ok_and(|identity| identity == candidate.identity)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::SourceKind;
    use std::fs::{File, FileTimes};
    use std::time::{Duration, SystemTime};

    #[test]
    fn personal_confirmation_applies_to_one_unchanged_file_outside_exclusions() {
        let dir = crate::platform::test_tempdir();
        let path = dir.path().join("Личный файл.txt");
        fs::write(&path, b"original").unwrap();
        let file = prepare_personal_file(&path).unwrap();
        assert!(file.is_personal());
        let mut state = State::open_at(&dir.path().join("state/review.sqlite3")).unwrap();

        state.add_exclusion(&path).unwrap();
        let removed = process(
            &mut state,
            &file.0,
            RemovalMode::Trash,
            |exclusions| recheck_personal(&file, &exclusions),
            &mut |_| panic!("excluded file cannot reach the trash"),
        );
        assert_eq!(removed.outcome, Outcome::Skipped);
        state.remove_exclusion(path.to_str().unwrap()).unwrap();

        fs::write(&path, b"modified after confirmation").unwrap();
        let removed = process(
            &mut state,
            &file.0,
            RemovalMode::Trash,
            |exclusions| recheck_personal(&file, &exclusions),
            &mut |_| panic!("changed file cannot reach the trash"),
        );
        assert_eq!(removed.outcome, Outcome::Skipped);
        let updated = prepare_personal_file(&path).unwrap();
        let removed = process(
            &mut state,
            &updated.0,
            RemovalMode::Trash,
            |exclusions| recheck_personal(&updated, &exclusions),
            &mut |file| fs::remove_file(file.path()),
        );
        assert_eq!(removed.outcome, Outcome::Moved);
        assert!(!path.exists());
    }

    #[test]
    fn distinguishes_an_ordinary_file_from_a_photo_without_an_extension() {
        let dir = crate::platform::test_tempdir();
        let path = dir.path().join("unnamed");
        fs::write(&path, b"ordinary cache entry").unwrap();
        assert!(!prepare_personal_file(&path).unwrap().is_personal());
        fs::write(&path, b"\xff\xd8\xff\xe0personal photo").unwrap();
        assert!(prepare_personal_file(&path).unwrap().is_personal());
    }

    #[test]
    fn checks_only_processes_for_the_selected_app() {
        assert!(is_cache_app_process("Firefox", "FireFox.EXE"));
        assert!(is_cache_app_process("Firefox", "firefox-esr"));
        assert!(!is_cache_app_process("Firefox", "chromium"));
        assert!(!is_cache_app_process("Edge", "msedgewebview2.exe"));
        assert!(is_cache_app_process("Discord", "Discord.EXE"));
        assert!(is_cache_app_process("Discord Canary", "DiscordCanary.exe"));
        assert!(is_cache_app_process("Discord Canary", "discord-canary"));
        assert!(!is_cache_app_process("Discord", "DiscordCanary.exe"));
        assert!(platform::process_names().is_ok_and(|names| !names.is_empty()));
    }

    fn fixture() -> (tempfile::TempDir, State, Source, Candidate) {
        fixture_in(crate::platform::test_tempdir(), "cache")
    }

    fn fixture_in(
        dir: tempfile::TempDir,
        relative: &str,
    ) -> (tempfile::TempDir, State, Source, Candidate) {
        let source = Source {
            mask: None,
            root: dir.path().join(relative),
            label: "Chromium",
            kind: SourceKind::Chromium,
        };
        fs::create_dir_all(&source.root).unwrap();
        let path = source.root.join("0000000000000001_0");
        let mut data = Vec::new();
        data.extend(0xfcfb6d1ba7725c30u64.to_le_bytes());
        data.extend(5u32.to_le_bytes());
        data.extend(1u32.to_le_bytes());
        data.extend([0u8; 8]);
        data.extend(b"Kcache payload");
        data.extend(0xf4fa6f45970d41d8u64.to_le_bytes());
        data.extend([0u8; 16]);
        fs::write(&path, data).unwrap();
        let now = SystemTime::now();
        let old = now - Duration::from_secs(40 * 86400);
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(FileTimes::new().set_accessed(old).set_modified(old))
            .unwrap();
        let directories = scan::directory_chain(&source.root, &source.root).unwrap();
        let row = scan::inspect(
            &path,
            &source,
            &directories,
            &[],
            crate::rules::current()
                .iter()
                .find(|rule| rule.applies(SourceKind::Chromium)),
            now,
        )
        .unwrap()
        .unwrap();
        let candidate = row.candidate().unwrap().clone();
        let state = State::open_at(&dir.path().join("state.sqlite3")).unwrap();
        (dir, state, source, candidate)
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn mixed_windows_cache_path_reaches_the_real_recycle_bin() {
        let _lock = crate::recycle::windows_test_lock();
        let base = directories::BaseDirs::new().unwrap();
        let dir = crate::platform::test_tempdir_in(base.data_local_dir());
        let (dir, mut state, source, candidate) =
            fixture_in(dir, r"Microsoft/Edge/User Data\Default\Code Cache/js");
        let volume = dir.path().ancestors().last().unwrap();
        let (items_before, bytes_before) = crate::recycle::bin_counts(volume).unwrap();
        let batch = execute(
            &mut state,
            std::slice::from_ref(&candidate),
            &[source],
            RemovalMode::Trash,
            &AtomicBool::new(false),
            |_, _| Ok(()),
            crate::recycle::put,
        );
        assert_eq!(
            batch.items[0].outcome,
            Outcome::Moved,
            "{}",
            batch.items[0].message
        );
        assert_eq!(batch.moved_bytes, candidate.size());
        assert!(!candidate.path().exists());
        let (items_after, bytes_after) = crate::recycle::bin_counts(volume).unwrap();
        assert!(
            items_after > items_before && bytes_after - bytes_before >= candidate.size() as i64
        );
        assert_eq!(state.journal().unwrap()[0].status, "moved");
    }

    #[test]
    fn journal_commit_precedes_trash_and_survives_reopen() {
        let (dir, mut state, source, candidate) = fixture();
        let db = dir.path().join("state.sqlite3");
        let dest = dir.path().join("trash");
        let batch = execute(
            &mut state,
            std::slice::from_ref(&candidate),
            &[source],
            RemovalMode::Trash,
            &AtomicBool::new(false),
            |_, _| Ok(()),
            |file| {
                let competing = State::open_at(&db).unwrap();
                assert_eq!(competing.journal().unwrap()[0].status, "pending");
                fs::rename(file.path(), &dest)
            },
        );
        assert_eq!(batch.items[0].outcome, Outcome::Moved);
        assert_eq!(batch.moved_bytes, candidate.size());
        let after = State::open_at(&db).unwrap().journal().unwrap();
        assert_eq!(after[0].status, "moved");
        assert!(dest.exists());
    }

    #[test]
    fn missing_original_without_trash_proof_requires_verification() {
        let (_dir, mut state, source, candidate) = fixture();
        let batch = execute(
            &mut state,
            std::slice::from_ref(&candidate),
            &[source],
            RemovalMode::Trash,
            &AtomicBool::new(false),
            |_, _| Ok(()),
            |file| {
                fs::remove_file(file.path())?;
                Err(io::Error::other("Запись корзины не подтверждена"))
            },
        );
        assert_eq!(batch.items[0].outcome, Outcome::Verify);
        assert_eq!(batch.moved_bytes, 0);
        let journal = state.journal().unwrap();
        assert_eq!(journal[0].status, "verify");
        assert_eq!(
            journal[0].message,
            crate::recycle::Unverified::Missing.to_string()
        );
    }

    #[test]
    fn skips_changed_file_and_new_exclusion() {
        for exclude in [false, true] {
            let (_dir, mut state, source, candidate) = fixture();
            if exclude {
                state.add_exclusion(&candidate.path).unwrap();
            } else {
                fs::write(&candidate.path, b"replacement").unwrap();
            }
            let batch = execute(
                &mut state,
                std::slice::from_ref(&candidate),
                &[source],
                RemovalMode::Trash,
                &AtomicBool::new(false),
                |_, _| Ok(()),
                |_| panic!("must stay in place"),
            );
            assert_eq!(batch.items[0].outcome, Outcome::Skipped);
            assert!(candidate.path.exists());
        }
    }

    #[test]
    fn reports_trash_refusal_and_rejects_pending_retry() {
        let (dir, mut state, source, candidate) = fixture();
        let source = [source];
        let batch = execute(
            &mut state,
            std::slice::from_ref(&candidate),
            &source,
            RemovalMode::Trash,
            &AtomicBool::new(false),
            |_, _| Ok(()),
            |_| Err(io::Error::other("корзина недоступна")),
        );
        assert_eq!(batch.items[0].outcome, Outcome::Failed);
        assert!(candidate.path.exists());
        state
            .cleanup_intent(&candidate, RemovalMode::Trash)
            .unwrap();
        drop(state);
        let mut state = State::open_at(&dir.path().join("state.sqlite3")).unwrap();
        assert_eq!(state.journal().unwrap()[0].status, "pending");
        let batch = execute(
            &mut state,
            &[candidate],
            &source,
            RemovalMode::Trash,
            &AtomicBool::new(false),
            |_, _| Ok(()),
            |_| panic!("must not repeat an unknown result"),
        );
        assert_eq!(batch.items[0].outcome, Outcome::Skipped);
    }

    #[test]
    fn cancel_leaves_unstarted_files_intact() {
        let (_dir, mut state, source, candidate) = fixture();
        let batch = execute(
            &mut state,
            std::slice::from_ref(&candidate),
            &[source],
            RemovalMode::Trash,
            &AtomicBool::new(true),
            |_, _| Ok(()),
            |_| panic!("cancelled batch"),
        );
        assert!(batch.stopped);
        assert!(batch.items.is_empty());
        assert!(state.journal().unwrap().is_empty());
        assert!(candidate.path.exists());
    }

    #[test]
    fn running_app_defers_its_file_and_continues_the_rest_of_the_plan() {
        let (_first_dir, mut state, first_source, first) = fixture();
        let (_second_dir, _second_state, second_source, second) = fixture();
        let items = [first, second];
        let sources = [first_source, second_source];
        let batch = execute(
            &mut state,
            &items,
            &sources,
            RemovalMode::Trash,
            &AtomicBool::new(false),
            |index, _| {
                if index == 1 {
                    Err("Приложение снова запущено.".into())
                } else {
                    Ok(())
                }
            },
            |file| fs::remove_file(file.path()),
        );
        assert!(!batch.stopped);
        assert_eq!(
            batch.pause_reason.as_deref(),
            Some("Приложение снова запущено.")
        );
        assert_eq!(batch.items.len(), 1);
        assert_eq!(batch.items[0].outcome, Outcome::Moved);
        assert_eq!(batch.items[0].path, items[1].path());
        assert_eq!(state.journal().unwrap().len(), 1);
        assert!(items[0].path().exists());
    }

    #[test]
    fn skips_replaced_directory_even_if_the_file_matches() {
        let (dir, mut state, source, candidate) = fixture();
        let old = dir.path().join("previous");
        fs::rename(&source.root, &old).unwrap();
        fs::create_dir(&source.root).unwrap();
        fs::rename(
            old.join(candidate.path.file_name().unwrap()),
            &candidate.path,
        )
        .unwrap();
        let batch = execute(
            &mut state,
            std::slice::from_ref(&candidate),
            &[source],
            RemovalMode::Trash,
            &AtomicBool::new(false),
            |_, _| Ok(()),
            |_| panic!("root was replaced"),
        );
        assert_eq!(batch.items[0].outcome, Outcome::Skipped);
        assert!(candidate.path.exists());
    }
}
