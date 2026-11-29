use crate::platform::{self, Identity, Source, SourceKind};
use crate::rules::{self, Rule, SIMPLE_RECORD_LEN};
use serde::Serialize;
use std::ffi::OsStr;
use std::fs::{self, Metadata};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

const MAX_ENTRIES_PER_SOURCE: usize = 20_000;
const MAX_ROWS: usize = 10_000;
const MAX_ERRORS: usize = 30;
const DAY: u64 = 86_400;
const TEMP_AGE_DAYS: u64 = 30;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Cache,
    Protected,
    Skipped,
    Moved,
    Verify,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Self::Cache => "Кэш распознан",
            Self::Protected => "Защищён",
            Self::Skipped => "Пропущен",
            Self::Moved => "В корзине",
            Self::Verify => "Проверить",
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Row {
    #[serde(serialize_with = "serialize_path")]
    pub path: PathBuf,
    pub source: &'static str,
    #[serde(skip)]
    pub category: Category,
    pub size: u64,
    pub status: Status,
    pub reason: String,
    pub rule: Option<String>,
    #[serde(skip)]
    candidate: Option<Candidate>,
    #[serde(skip)]
    pub manual: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Category {
    WebCache,
    CodeCache,
    Temporary,
    Other,
}

impl Row {
    pub fn update_after_cleanup(&mut self, status: Status, reason: String) {
        self.status = status;
        self.reason = reason;
        self.candidate = None;
    }

    pub fn candidate(&self) -> Option<&Candidate> {
        self.candidate.as_ref()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub(crate) path: PathBuf,
    pub(crate) root: PathBuf,
    pub(crate) identity: Identity,
    parent: Identity,
    pub(crate) size: u64,
    modified: SystemTime,
    pub(crate) rule: String,
    pub(crate) browser: Option<&'static str>,
}

impl Candidate {
    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn volume(&self) -> u64 {
        self.identity.volume
    }
    pub fn size(&self) -> u64 {
        self.size
    }
}

#[derive(Default, Debug, Serialize)]
pub struct Report {
    pub rows: Vec<Row>,
    pub notes: Vec<String>,
    pub scanned_entries: usize,
    pub sources_scanned: usize,
    pub skipped_entries: usize,
    pub stopped: bool,
    pub limited: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Depth {
    Quick,
    Deep,
}

pub fn run(
    folder: Option<PathBuf>,
    exclusions: &[PathBuf],
    stop: &AtomicBool,
    progress: impl FnMut(&str, usize),
) -> Report {
    scan(folder, Depth::Deep, exclusions, stop, progress)
}

pub fn cleanup_scan(
    depth: Depth,
    exclusions: &[PathBuf],
    stop: &AtomicBool,
    progress: impl FnMut(&str, usize),
) -> Report {
    scan(None, depth, exclusions, stop, progress)
}

fn scan(
    folder: Option<PathBuf>,
    depth: Depth,
    exclusions: &[PathBuf],
    stop: &AtomicBool,
    mut progress: impl FnMut(&str, usize),
) -> Report {
    let (sources, notes) = match folder {
        Some(root) => (
            vec![Source {
                root,
                kind: SourceKind::Review,
                label: "Обзор папки",
            }],
            Vec::new(),
        ),
        None => platform::sources(depth == Depth::Deep),
    };
    let mut protected = platform::personal_directories();
    protected.extend(exclusions.iter().cloned());
    let rules = rules::current();
    let mut report = Report {
        notes,
        ..Report::default()
    };
    if rules.is_empty() {
        report
            .notes
            .push("Каталог правил не распознан. Распознавание кэша отключено.".into());
    }
    let now = SystemTime::now();
    for source in sources {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        if report.rows.len() >= MAX_ROWS {
            report.limited = true;
            report
                .notes
                .push("Достигнут общий предел результатов проверки.".into());
            break;
        }
        progress(source.label, report.scanned_entries);
        scan_source(
            &source,
            &protected,
            rules.iter().find(|rule| rule.applies(source.kind)),
            stop,
            now,
            &mut report,
            &mut progress,
        );
    }
    report.stopped = stop.load(Ordering::Relaxed);
    report
}

fn scan_source(
    source: &Source,
    protected: &[PathBuf],
    rule: Option<&Rule>,
    stop: &AtomicBool,
    now: SystemTime,
    report: &mut Report,
    progress: &mut impl FnMut(&str, usize),
) {
    if source.kind != SourceKind::Review && is_excluded(&source.root, protected) {
        report.notes.push(format!(
            "Защищённая папка пропущена: {}",
            source.root.display()
        ));
        return;
    }
    let files = (|| {
        platform::checked_directory(&source.root)?;
        let parent = platform::directory_identity(&source.root)?;
        Ok::<_, io::Error>((fs::read_dir(&source.root)?, parent))
    })();
    let (files, parent) = match files {
        Ok(result) => result,
        Err(e) if e.kind() == io::ErrorKind::NotFound && source.kind != SourceKind::Review => {
            return;
        }
        Err(e) => {
            record_error(report, &source.root, e);
            return;
        }
    };
    report.sources_scanned += 1;
    for (index, entry) in files.enumerate() {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        if index >= MAX_ENTRIES_PER_SOURCE || report.rows.len() >= MAX_ROWS {
            report.limited = true;
            report.notes.push(format!(
                "Лимит обхода достигнут в {}.",
                source.root.display()
            ));
            return;
        }
        report.scanned_entries += 1;
        if report.scanned_entries.is_multiple_of(256) {
            progress(source.label, report.scanned_entries);
        }
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                record_error(report, &source.root, e);
                continue;
            }
        };
        let path = entry.path();
        let result = inspect(&path, source, &parent, protected, rule, now);
        match result {
            Ok(Some(row)) => report.rows.push(row),
            Ok(None) => {}
            Err(e) => record_error(report, &path, e),
        }
    }
}

fn record_error(report: &mut Report, path: &Path, error: io::Error) {
    if report.skipped_entries < MAX_ERRORS {
        report.notes.push(format!("{}: {error}", path.display()));
    }
    report.skipped_entries += 1;
}

pub(crate) fn inspect(
    path: &Path,
    source: &Source,
    parent: &Identity,
    protected: &[PathBuf],
    rule: Option<&Rule>,
    now: SystemTime,
) -> io::Result<Option<Row>> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.is_dir() && !platform::special(&metadata) {
        return Ok(None);
    }
    let ext = path
        .extension()
        .and_then(OsStr::to_str)
        .unwrap_or_default()
        .to_ascii_lowercase();
    if source.kind == SourceKind::Temp
        && (!matches!(ext.as_str(), "tmp" | "temp") || !old_enough(&metadata, now, TEMP_AGE_DAYS))
    {
        return Ok(None);
    }
    let category = match source.kind {
        SourceKind::Chromium
            if source.root.parent().and_then(Path::file_name) == Some(OsStr::new("Code Cache")) =>
        {
            Category::CodeCache
        }
        SourceKind::Chromium | SourceKind::Firefox => Category::WebCache,
        SourceKind::Temp => Category::Temporary,
        SourceKind::Review => Category::Other,
    };
    let row = |status, reason: &str, rule| Row {
        path: path.into(),
        source: source.label,
        category,
        size: metadata.len(),
        status,
        reason: reason.into(),
        rule,
        candidate: None,
        manual: false,
    };
    if is_excluded(path, protected) {
        return Ok(Some(row(
            Status::Protected,
            "Путь входит в список защищённых расположений.",
            None,
        )));
    }
    if platform::special(&metadata) || !metadata.is_file() {
        return Ok(Some(row(
            Status::Skipped,
            "Ссылка, облачная заглушка или специальная запись.",
            None,
        )));
    }
    if !platform::owned(&metadata) {
        return Ok(None);
    }
    if rules::personal_extension(&ext) {
        return Ok(Some(row(
            Status::Protected,
            "Расширение соответствует личным данным.",
            None,
        )));
    }

    let mut file = platform::open_file(path)?;
    let opened = file.metadata()?;
    let identity = platform::identity(&file, &opened)?;
    if !opened.is_file()
        || platform::special(&opened)
        || !platform::owned(&opened)
        || identity.volume != parent.volume
        || identity.links != 1
    {
        return Ok(Some(row(
            Status::Skipped,
            "Другой том, несколько жёстких ссылок или специальная запись.",
            None,
        )));
    }
    if metadata.len() != opened.len() || metadata.modified()? != opened.modified()? {
        return Ok(Some(row(
            Status::Skipped,
            "Файл изменился при чтении.",
            None,
        )));
    }
    #[cfg(target_os = "linux")]
    if platform::identity(&file, &metadata)? != identity {
        return Ok(Some(row(
            Status::Skipped,
            "Запись заменена при чтении.",
            None,
        )));
    }

    let mut header = [0; SIMPLE_RECORD_LEN as usize];
    let mut header_len = 0;
    while header_len < header.len() {
        let count = file.read(&mut header[header_len..])?;
        if count == 0 {
            break;
        }
        header_len += count;
    }
    // Firefox cache2 begins with the response body. Validate its tail and key
    // before treating a media signature at the start as a standalone file.
    let valid_cache = match rule {
        Some(rule) => rule.matches(path, &mut file, &header[..header_len], opened.len())?,
        None => false,
    };
    let mut decision = if let Some(rule) = rule.filter(|_| valid_cache) {
        row(
            Status::Cache,
            &rule.reason,
            Some(format!("{}@{}", rule.id, rule.version)),
        )
    } else if rules::personal_signature(&header[..header_len]) {
        row(
            Status::Protected,
            "Заголовок соответствует личным данным.",
            None,
        )
    } else {
        row(
            Status::Skipped,
            "Поддерживаемый технический формат не подтверждён.",
            None,
        )
    };
    let after = file.metadata()?;
    if after.len() != opened.len()
        || after.modified()? != opened.modified()?
        || platform::identity(&file, &after)? != identity
    {
        return Ok(Some(row(
            Status::Skipped,
            "Файл изменился при чтении.",
            None,
        )));
    }
    if path.to_str().is_some() {
        if let Some(rule) = &decision.rule {
            decision.candidate = Some(Candidate {
                path: path.to_owned(),
                root: source.root.clone(),
                identity,
                parent: parent.clone(),
                size: after.len(),
                modified: after.modified()?,
                rule: rule.clone(),
                browser: Some(source.label),
            });
        } else {
            decision.manual = true;
        }
    }
    Ok(Some(decision))
}

pub(crate) fn personal_snapshot(path: &Path) -> io::Result<(Candidate, bool)> {
    if !platform::valid_path(path) || path.to_str().is_none() {
        return Err(io::Error::other("Путь к файлу недоступен."));
    }
    let root = path
        .parent()
        .ok_or_else(|| io::Error::other("Папка файла недоступна."))?;
    platform::checked_directory(root)?;
    let parent = platform::directory_identity(root)?;
    let meta = fs::symlink_metadata(path)?;
    let valid =
        |meta: &Metadata| meta.is_file() && !platform::special(meta) && platform::owned(meta);
    if !valid(&meta) {
        return Err(io::Error::other("Для этого типа файла корзина недоступна."));
    }
    let mut file = platform::open_file(path)?;
    let opened = file.metadata()?;
    let identity = platform::identity(&file, &opened)?;
    if !valid(&opened)
        || identity.volume != parent.volume
        || identity.links != 1
        || meta.len() != opened.len()
        || meta.modified()? != opened.modified()?
    {
        return Err(io::Error::other(
            "Файл изменился или корзина для него недоступна.",
        ));
    }
    #[cfg(target_os = "linux")]
    if platform::identity(&file, &meta)? != identity {
        return Err(io::Error::other("Файл был заменён."));
    }
    let extension = path.extension().and_then(OsStr::to_str).unwrap_or_default();
    let mut header = Vec::with_capacity(SIMPLE_RECORD_LEN as usize);
    (&mut file)
        .take(SIMPLE_RECORD_LEN)
        .read_to_end(&mut header)?;
    let personal = rules::personal_extension(&extension.to_ascii_lowercase())
        || rules::personal_signature(&header)
        || is_excluded(path, &platform::personal_directories());
    let after = file.metadata()?;
    if after.len() != opened.len() || after.modified()? != opened.modified()? {
        return Err(io::Error::other("Файл изменился при чтении."));
    }
    Ok((
        Candidate {
            path: path.into(),
            root: root.into(),
            identity,
            parent,
            size: opened.len(),
            modified: opened.modified()?,
            rule: "manual-personal@1".into(),
            browser: None,
        },
        personal,
    ))
}

pub(crate) fn same_parent(candidate: &Candidate) -> bool {
    platform::checked_directory(&candidate.root).is_ok()
        && platform::directory_identity(&candidate.root)
            .is_ok_and(|identity| identity == candidate.parent)
}

pub(crate) fn recheck(
    candidate: &Candidate,
    sources: &[Source],
    exclusions: &[PathBuf],
) -> io::Result<()> {
    let source = sources
        .iter()
        .find(|source| {
            matches!(source.kind, SourceKind::Chromium | SourceKind::Firefox)
                && source.root == candidate.root
        })
        .ok_or_else(|| io::Error::other("источник кэша больше не доступен"))?;
    if candidate.path.parent() != Some(source.root.as_path())
        || is_excluded(&candidate.path, exclusions)
    {
        return Err(io::Error::other("расположение защищено"));
    }
    platform::checked_directory(&source.root)?;
    let parent = platform::directory_identity(&source.root)?;
    if parent != candidate.parent {
        return Err(io::Error::other("папка изменилась после проверки"));
    }
    let rules = rules::current();
    let fresh = inspect(
        &candidate.path,
        source,
        &parent,
        exclusions,
        rules.iter().find(|rule| rule.applies(source.kind)),
        SystemTime::now(),
    )?;
    if fresh.and_then(|row| row.candidate).as_ref() != Some(candidate) {
        return Err(io::Error::other(
            "файл изменился или больше не соответствует правилу",
        ));
    }
    Ok(())
}

fn old_enough(metadata: &Metadata, now: SystemTime, days: u64) -> bool {
    let age = Duration::from_secs(days * DAY);
    [metadata.modified(), metadata.accessed()]
        .into_iter()
        .all(|time| {
            time.ok()
                .and_then(|at| now.duration_since(at).ok())
                .is_some_and(|elapsed| elapsed >= age)
        })
}

fn serialize_path<S: serde::Serializer>(path: &Path, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&path.to_string_lossy())
}

pub fn same_location(left: &Path, right: &Path) -> bool {
    platform::contains(left, right) && platform::contains(right, left)
}

pub fn is_excluded(path: &Path, exclusions: &[PathBuf]) -> bool {
    exclusions.iter().any(|root| platform::contains(root, path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{File, FileTimes};
    use std::time::UNIX_EPOCH;

    fn write_age(path: &Path, bytes: &[u8], days: u64) {
        fs::write(path, bytes).unwrap();
        let when = SystemTime::now() - Duration::from_secs(days * DAY);
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_times(FileTimes::new().set_accessed(when).set_modified(when))
            .unwrap();
    }

    fn cache_entry() -> Vec<u8> {
        let mut data = Vec::new();
        data.extend(0xfcfb6d1ba7725c30u64.to_le_bytes());
        data.extend(5u32.to_le_bytes());
        data.extend(1u32.to_le_bytes());
        data.extend([0; 8]);
        data.push(b'K');
        data.extend(b"cache payload");
        data.extend(0xf4fa6f45970d41d8u64.to_le_bytes());
        data.extend([0; 16]);
        data
    }

    fn review(root: &Path, kind: SourceKind, protected: &[PathBuf], stop: &AtomicBool) -> Report {
        let mut report = Report::default();
        let source = Source {
            root: root.to_owned(),
            label: "Тест",
            kind,
        };
        let rules = rules::current();
        scan_source(
            &source,
            protected,
            rules.iter().find(|rule| rule.applies(source.kind)),
            stop,
            SystemTime::now(),
            &mut report,
            &mut |_, _| {},
        );
        report
    }

    fn status(report: &Report, name: &str) -> Status {
        report
            .rows
            .iter()
            .find(|row| row.path.file_name().unwrap() == name)
            .unwrap()
            .status
    }

    #[test]
    fn classification_checks_cache_format_and_protects_personal_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let cache = cache_entry();
        let mut corrupt = cache.clone();
        corrupt.truncate(corrupt.len() - 10);
        let mut newer_format = cache.clone();
        newer_format[8] = 6;
        let media = b"\xff\xd8\xff\xe0old picture";
        for (name, bytes, days) in [
            ("0000000000000010_0", cache.as_slice(), 42),
            ("0000000000000011_0", cache.as_slice(), 1),
            ("0000000000000012_0", corrupt.as_slice(), 42),
            ("0000000000000013_0", newer_format.as_slice(), 42),
            ("0000000000000014_0", media.as_slice(), 42),
            ("0000000000000015_0", cache.as_slice(), 42),
            ("IMG_0421.tmp", media.as_slice(), 42),
            ("Семейное видео", b"\x00\x00\x00\x14ftypqt  ".as_slice(), 42),
            ("данные.tmp", b"unknown".as_slice(), 60),
            ("архив.tmp", b"PK\x03\x04sample".as_slice(), 42),
        ] {
            write_age(&root.join(name), bytes, days);
        }
        let protected = root.join("0000000000000015_0");
        let report = review(
            root,
            SourceKind::Chromium,
            &[protected],
            &AtomicBool::new(false),
        );
        assert_eq!(report.rows.len(), 10, "{report:?}");
        assert_eq!(status(&report, "0000000000000010_0"), Status::Cache);
        assert_eq!(status(&report, "0000000000000011_0"), Status::Cache);
        for skipped in ["0000000000000012_0", "0000000000000013_0", "данные.tmp"] {
            assert_eq!(status(&report, skipped), Status::Skipped);
        }
        for protected in [
            "0000000000000014_0",
            "0000000000000015_0",
            "IMG_0421.tmp",
            "Семейное видео",
            "архив.tmp",
        ] {
            assert_eq!(status(&report, protected), Status::Protected);
        }
        assert_eq!(fs::read(root.join("IMG_0421.tmp")).unwrap(), media);
        let read_only = review(root, SourceKind::Review, &[], &AtomicBool::new(false));
        assert!(read_only.rows.iter().all(|row| row.status != Status::Cache));
    }

    #[test]
    fn firefox_cache_requires_matching_key_and_unpinned_metadata_at_any_age() {
        use sha1::{Digest as _, Sha1};

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs() as u32;
        for (key, fetch, modified, flags, version, corrupt_name, expected) in [
            ("normal", 1, 1, 0, 3, false, Status::Cache),
            ("recent-fetch", now, 1, 0, 3, false, Status::Cache),
            ("recent-modify", 1, now, 0, 3, false, Status::Cache),
            ("pinned", 1, 1, 1, 3, false, Status::Skipped),
            ("modern", now, now, 0, 4, false, Status::Cache),
            ("encrypted", now, now, 2, 4, false, Status::Skipped),
            ("unknown-version", 1, 1, 0, 5, false, Status::Skipped),
            ("wrong-key", 1, 1, 0, 3, true, Status::Skipped),
        ] {
            let key = format!(":https://example.test/{key}");
            let name = format!(
                "{:X}",
                Sha1::digest(if corrupt_name { "other" } else { &key })
            );
            let mut data = if key.ends_with("/normal") || key.ends_with("/modern") {
                b"\xff\xd8\xff\xe0cache response".to_vec()
            } else {
                b"cached example".to_vec()
            };
            let payload = data.len() as u32;
            data.extend([0; 6]); // Metadata checksum and one payload chunk hash.
            for field in [version, 1, fetch, modified, 0, 0, key.len() as u32, flags] {
                data.extend(field.to_be_bytes());
            }
            data.extend(key.as_bytes());
            data.push(0);
            if version == 4 {
                data.extend(version.to_be_bytes());
            }
            let offset = if flags == 2 {
                payload | 0x8000_0000
            } else {
                payload
            };
            data.extend(offset.to_be_bytes());
            write_age(&root.join(&name), &data, 0);
            let report = review(root, SourceKind::Firefox, &[], &AtomicBool::new(false));
            assert_eq!(status(&report, &name), expected, "{key}: {report:?}");
        }
        let plain_image = "A".repeat(40);
        write_age(
            &root.join(&plain_image),
            b"\xff\xd8\xff\xe0standalone image",
            42,
        );
        let report = review(root, SourceKind::Firefox, &[], &AtomicBool::new(false));
        assert_eq!(status(&report, &plain_image), Status::Protected);
    }

    #[test]
    fn temp_overview_respects_depth_age_and_type() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir(root.join("subdir")).unwrap();
        write_age(&root.join("subdir").join("hidden.tmp"), b"unknown", 45);
        write_age(&root.join("fresh.tmp"), b"unknown", 1);
        write_age(&root.join("old.txt"), b"data", 45);
        write_age(&root.join("old.TEMP"), b"unknown", 45);
        write_age(&root.join("photo.tmp"), b"\xff\xd8\xffdata", 45);

        let report = review(root, SourceKind::Temp, &[], &AtomicBool::new(false));
        assert_eq!(report.rows.len(), 2, "{report:?}");
        assert_eq!(status(&report, "old.TEMP"), Status::Skipped);
        assert_eq!(status(&report, "photo.tmp"), Status::Protected);
    }

    #[test]
    fn cancel_returns_partial_report() {
        let dir = tempfile::tempdir().unwrap();
        for id in 0..270 {
            fs::write(dir.path().join(format!("{id}.txt")), b"sample").unwrap();
        }
        let stop = AtomicBool::new(false);
        let report = run(Some(dir.path().to_owned()), &[], &stop, |_, entries| {
            if entries == 256 {
                stop.store(true, Ordering::Relaxed);
            }
        });
        assert!(report.stopped);
        assert_eq!(report.scanned_entries, 256);
        assert_eq!(report.rows.len(), 256);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn does_not_open_paths_through_symlinks_or_classify_hardlinks() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let target = other.path().join("sample");
        write_age(&target, &cache_entry(), 42);
        symlink(&target, dir.path().join("0000000000000000_0")).unwrap();
        fs::hard_link(&target, dir.path().join("0000000000000001_0")).unwrap();
        symlink(other.path(), dir.path().join("linked-dir")).unwrap();

        let stop = AtomicBool::new(false);
        let report = review(dir.path(), SourceKind::Chromium, &[], &stop);
        assert_eq!(report.rows.len(), 3);
        assert!(report.rows.iter().all(|row| row.status == Status::Skipped));
        let linked = run(Some(dir.path().join("linked-dir")), &[], &stop, |_, _| {});
        assert_eq!(linked.sources_scanned, 0);
        assert_eq!(linked.skipped_entries, 1);
    }
}
