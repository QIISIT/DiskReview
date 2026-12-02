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
const MAX_NESTED_LEVELS: usize = 8;
const MAX_ROWS: usize = 10_000;
const MAX_ERRORS: usize = 30;
const DAY: u64 = 86_400;
const TEMP_AGE_DAYS: u64 = if cfg!(target_os = "windows") { 2 } else { 30 };

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Cache,
    Protected,
    Skipped,
    Moved,
    Deleted,
    Verify,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Self::Cache => crate::i18n::text("Кэш распознан"),
            Self::Protected => crate::i18n::text("Защищён"),
            Self::Skipped => crate::i18n::text("Пропущен"),
            Self::Moved => crate::i18n::text("В корзине"),
            Self::Deleted => crate::i18n::text("Удалён безвозвратно"),
            Self::Verify => crate::i18n::text("Проверить"),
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
    ApplicationCache,
    CrashReports,
    Custom,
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
    directories: Box<[Identity]>,
    pub(crate) size: u64,
    modified: SystemTime,
    pub(crate) rule: String,
    pub(crate) browser: Option<&'static str>,
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub(crate) struct FileStamp {
    identity: (u64, u64, u64),
    directories: Vec<(u64, u64)>,
    pub(crate) size: u64,
    modified: SystemTime,
}

impl Candidate {
    pub(crate) fn stamp(&self) -> FileStamp {
        FileStamp {
            identity: (
                self.identity.volume,
                self.identity.entry,
                self.identity.links,
            ),
            directories: self
                .directories
                .iter()
                .map(|id| (id.volume, id.entry))
                .collect(),
            size: self.size,
            modified: self.modified,
        }
    }

    pub fn needs_path_confirmation(&self) -> bool {
        let verified_format = self.rule.rsplit_once('@').is_some_and(|(id, version)| {
            rules::current()
                .iter()
                .any(|rule| rule.id == id && version.parse::<u32>().ok() == Some(rule.version))
        });
        !(verified_format || self.rule == "windows-nvidia-shader@1")
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn recovery_identity(&self) -> Option<crate::permanent::RecoveryIdentity> {
        self.directories
            .last()
            .map(|parent| crate::permanent::RecoveryIdentity {
                device: self.identity.volume,
                inode: self.identity.entry,
                parent_device: parent.volume,
                parent_inode: parent.entry,
                bytes: self.size,
            })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
    #[cfg(target_os = "linux")]
    pub(crate) fn matches_parent(&self, volume: u64, entry: u64) -> bool {
        self.directories
            .last()
            .is_some_and(|id| id.volume == volume && id.entry == entry)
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

#[derive(serde::Serialize, serde::Deserialize)]
pub struct ReadyPlan {
    files: std::collections::BTreeMap<PathBuf, FileStamp>,
    limited: bool,
}
impl ReadyPlan {
    pub fn from_report(report: &Report) -> Self {
        Self {
            limited: report.limited || report.stopped,
            files: report
                .rows
                .iter()
                .filter_map(Row::candidate)
                .filter(|c| c.path().to_str().is_some())
                .map(|c| (c.path.clone(), c.stamp()))
                .collect(),
        }
    }
    pub fn summary(&self) -> (usize, u64, bool) {
        (
            self.files.len(),
            self.files
                .values()
                .fold(0u64, |n, s| n.saturating_add(s.size)),
            self.limited,
        )
    }
    pub fn review(self, mut fresh: Report) -> Report {
        let mut saved = self.files;
        fresh.rows.retain(|r| {
            r.candidate()
                .is_some_and(|c| saved.get(c.path()) == Some(&c.stamp()))
        });
        for row in &fresh.rows {
            saved.remove(&row.path);
        }
        for (path, stamp) in saved {
            fresh.rows.push(Row {
                path,
                source: crate::i18n::text("План проверки"),
                category: Category::Other,
                size: stamp.size,
                status: Status::Skipped,
                reason: crate::i18n::text(
                    "Файл исчез, изменился или больше не подходит под правила.",
                )
                .into(),
                rule: None,
                candidate: None,
                manual: true,
            });
        }
        fresh.limited |= self.limited;
        fresh
    }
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
    scan(folder, Depth::Deep, exclusions, &[], stop, progress)
}

pub fn cleanup_scan(
    depth: Depth,
    exclusions: &[PathBuf],
    stop: &AtomicBool,
    progress: impl FnMut(&str, usize),
) -> Report {
    scan(None, depth, exclusions, &[], stop, progress)
}

pub fn cleanup_scan_with_rules(
    depth: Depth,
    exclusions: &[PathBuf],
    custom: &[crate::custom_rules::CustomRule],
    stop: &AtomicBool,
    progress: impl FnMut(&str, usize),
) -> Report {
    scan(None, depth, exclusions, custom, stop, progress)
}

fn scan(
    folder: Option<PathBuf>,
    depth: Depth,
    exclusions: &[PathBuf],
    custom: &[crate::custom_rules::CustomRule],
    stop: &AtomicBool,
    mut progress: impl FnMut(&str, usize),
) -> Report {
    let (mut sources, mut notes) = match folder {
        Some(root) => (
            vec![Source {
                mask: None,
                root,
                kind: SourceKind::Review,
                label: crate::i18n::text("Обзор папки"),
            }],
            Vec::new(),
        ),
        None => platform::sources(depth == Depth::Deep),
    };
    if depth == Depth::Deep {
        platform::include_custom(&mut sources, custom, &mut notes);
    }
    let mut protected = platform::personal_directories();
    protected.extend(exclusions.iter().cloned());
    let rules = rules::current();
    let mut report = Report {
        notes,
        ..Report::default()
    };
    if rules.is_empty() {
        report.notes.push(
            crate::i18n::text("Каталог правил не распознан. Распознавание кэша отключено.").into(),
        );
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
                .push(crate::i18n::text("Достигнут общий предел результатов проверки.").into());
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
        report.notes.push(localized_format!(
            "Защищённая папка пропущена: {}",
            source.root.display()
        ));
        return;
    }
    let mut pending = vec![source.root.clone()];
    let mut entries = 0;
    let mut depth_notice = false;
    while let Some(directory) = pending.pop() {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let opened = directory_chain(&source.root, &directory)
            .and_then(|chain| Ok((chain, fs::read_dir(&directory)?)));
        let (chain, files) = match opened {
            Ok(result) => result,
            Err(error) => {
                if error.kind() != io::ErrorKind::NotFound || source.kind == SourceKind::Review {
                    record_error(report, &directory, error);
                }
                continue;
            }
        };
        if chain.len() == 1 {
            report.sources_scanned += 1;
        }
        for entry in files {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            if entries >= MAX_ENTRIES_PER_SOURCE || report.rows.len() >= MAX_ROWS {
                report.limited = true;
                report.notes.push(localized_format!(
                    "Лимит обхода достигнут в {}.",
                    source.root.display()
                ));
                return;
            }
            entries += 1;
            report.scanned_entries += 1;
            if report.scanned_entries.is_multiple_of(256) {
                progress(source.label, report.scanned_entries);
            }
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    record_error(report, &directory, error);
                    continue;
                }
            };
            let path = entry.path();
            #[cfg(target_os = "linux")]
            if source.kind == SourceKind::Temp
                && !fs::symlink_metadata(&path)
                    .is_ok_and(|metadata| platform::owned(&path, &metadata))
            {
                report.skipped_entries += 1;
                continue;
            }
            match entry.file_type() {
                Ok(kind) if kind.is_dir() && nested_source(source.kind) => {
                    if is_excluded(&path, protected) {
                        continue;
                    }
                    if chain.len() <= MAX_NESTED_LEVELS {
                        pending.push(path);
                        continue;
                    }
                    report.limited = true;
                    if !depth_notice {
                        report.notes.push(localized_format!(
                            "Достигнута предельная глубина проверки в {}.",
                            source.root.display()
                        ));
                        depth_notice = true;
                    }
                }
                Ok(_) => match inspect(&path, source, &chain, protected, rule, now) {
                    Ok(Some(row)) => report.rows.push(row),
                    Ok(None) => {}
                    Err(error) => record_error(report, &path, error),
                },
                Err(error) => record_error(report, &path, error),
            }
        }
    }
}

fn nested_source(kind: SourceKind) -> bool {
    match kind {
        SourceKind::Review => false,
        #[cfg(target_os = "windows")]
        SourceKind::CrashReport => false,
        _ => true,
    }
}

pub(crate) fn directory_chain(root: &Path, parent: &Path) -> io::Result<Vec<Identity>> {
    let relative = parent.strip_prefix(root).map_err(|_| {
        io::Error::other(crate::i18n::text("папка находится вне источника очистки"))
    })?;
    if relative.components().count() > MAX_NESTED_LEVELS {
        return Err(io::Error::other(crate::i18n::text(
            "папка находится за пределами глубины проверки",
        )));
    }
    platform::checked_directory(parent)?;
    let mut chain = vec![directory_identity(root)?];
    let mut path = root.to_path_buf();
    for part in relative.components() {
        path.push(part);
        let metadata = fs::symlink_metadata(&path)?;
        if !platform::owned(&path, &metadata) {
            return Err(io::Error::other(crate::i18n::text(
                "папка принадлежит другому пользователю",
            )));
        }
        let identity = directory_identity(&path)?;
        if identity.volume != chain[0].volume {
            return Err(io::Error::other(crate::i18n::text(
                "папка находится на другом томе",
            )));
        }
        chain.push(identity);
    }
    Ok(chain)
}

fn directory_identity(path: &Path) -> io::Result<Identity> {
    let mut identity = platform::directory_identity(path)?;
    // Adding a sibling directory changes the link count on Linux.
    identity.links = 0;
    Ok(identity)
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
    directories: &[Identity],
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
    let supported_entry = match source.kind {
        SourceKind::Custom => source
            .mask
            .as_ref()
            .is_some_and(|mask| crate::custom_rules::matches(mask, path)),
        SourceKind::Temp => {
            matches!(ext.as_str(), "tmp" | "temp") && old_enough(&metadata, now, TEMP_AGE_DAYS)
        }
        #[cfg(target_os = "windows")]
        SourceKind::NvidiaShader => {
            ext == "nvph"
                && path
                    .file_stem()
                    .and_then(OsStr::to_str)
                    .is_some_and(nvidia_shader_stem)
                && old_enough(&metadata, now, 2)
        }
        #[cfg(target_os = "windows")]
        SourceKind::CrashReport => {
            ext == "dmp"
                && path
                    .file_stem()
                    .and_then(OsStr::to_str)
                    .is_some_and(crash_report_stem)
                && old_enough(&metadata, now, 14)
        }
        _ => true,
    };
    if !supported_entry {
        return Ok(None);
    }
    let category = match source.kind {
        SourceKind::Chromium
            if source.root.parent().and_then(Path::file_name) == Some(OsStr::new("Code Cache")) =>
        {
            Category::CodeCache
        }
        SourceKind::Chromium | SourceKind::Firefox => Category::WebCache,
        SourceKind::ChromiumApp => Category::ApplicationCache,
        SourceKind::Temp => Category::Temporary,
        #[cfg(target_os = "windows")]
        SourceKind::NvidiaShader => Category::ApplicationCache,
        #[cfg(target_os = "windows")]
        SourceKind::CrashReport => Category::CrashReports,
        SourceKind::Custom => Category::Custom,
        SourceKind::Review => Category::Other,
    };
    // Temporary directories may contain entries supplied by another account.
    // Drop them before composing any row that would expose their pathname.
    #[cfg(target_os = "linux")]
    if source.kind == SourceKind::Temp && !platform::owned(path, &metadata) {
        return Ok(None);
    }

    let row = |status, reason: &str, rule| Row {
        path: path.into(),
        source: source.label,
        category,
        size: metadata.len(),
        status,
        reason: crate::i18n::text(reason).into(),
        rule,
        candidate: None,
        manual: false,
    };
    if is_excluded(path, protected) {
        return Ok(Some(row(
            Status::Protected,
            crate::i18n::text("Путь входит в список защищённых расположений."),
            None,
        )));
    }
    if platform::special(&metadata) || !metadata.is_file() {
        return Ok(Some(row(
            Status::Skipped,
            crate::i18n::text("Ссылка, облачная заглушка или специальная запись."),
            None,
        )));
    }
    if !platform::owned(path, &metadata) {
        return Ok(None);
    }
    if rules::personal_extension(&ext)
        || (matches!(source.kind, SourceKind::Temp | SourceKind::Custom)
            && path
                .file_stem()
                .and_then(|stem| Path::new(stem).extension())
                .and_then(OsStr::to_str)
                .is_some_and(|extension| {
                    rules::personal_extension(&extension.to_ascii_lowercase())
                }))
    {
        return Ok(Some(row(
            Status::Protected,
            crate::i18n::text("Расширение соответствует личным данным."),
            None,
        )));
    }

    #[cfg(target_os = "linux")]
    let mut file = platform::open_file(path)?;
    #[cfg(target_os = "windows")]
    let mut file = match source.kind {
        // A writer can grant delete sharing. Probe for exclusive access here and
        // again at cleanup so an open temp, shader or dump is excluded.
        SourceKind::Temp
        | SourceKind::NvidiaShader
        | SourceKind::CrashReport
        | SourceKind::Custom => platform::open_idle_file(path)?,
        _ => platform::open_file(path)?,
    };
    let opened = file.metadata()?;
    let identity = platform::identity(&file, &opened)?;
    if !opened.is_file()
        || platform::special(&opened)
        || !platform::owned_open(&file, &opened)
        || identity.volume != directories.last().unwrap().volume
        || identity.links != 1
    {
        return Ok(Some(row(
            Status::Skipped,
            crate::i18n::text("Другой том, несколько жёстких ссылок или специальная запись."),
            None,
        )));
    }
    if metadata.len() != opened.len() || metadata.modified()? != opened.modified()? {
        return Ok(Some(row(
            Status::Skipped,
            crate::i18n::text("Файл изменился при чтении."),
            None,
        )));
    }
    #[cfg(target_os = "linux")]
    if platform::identity(&file, &metadata)? != identity {
        return Ok(Some(row(
            Status::Skipped,
            crate::i18n::text("Запись заменена при чтении."),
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
    let header = &header[..header_len];
    let mut decision = if let Some(rule) = rule.filter(|_| valid_cache) {
        row(
            Status::Cache,
            &rule.reason,
            Some(format!("{}@{}", rule.id, rule.version)),
        )
    } else if rules::personal_signature(header)
        || header.starts_with(b"MZ")
        || header.starts_with(b"\x7fELF")
    {
        row(
            Status::Protected,
            crate::i18n::text("Заголовок соответствует личным данным."),
            None,
        )
    } else {
        match source.kind {
            SourceKind::Custom => row(
                Status::Cache,
                crate::i18n::text(
                    "Имя файла соответствует пользовательскому правилу. Проверьте его перед переносом.",
                ),
                source
                    .mask
                    .as_ref()
                    .map(|mask| format!("custom-mask@1:{mask}")),
            ),
            #[cfg(target_os = "windows")]
            SourceKind::Temp => row(
                Status::Cache,
                crate::i18n::text(
                    "Временный файл старше двух суток в папке Temp текущего пользователя.",
                ),
                Some("windows-user-temp@1".into()),
            ),
            #[cfg(target_os = "windows")]
            SourceKind::NvidiaShader => row(
                Status::Cache,
                crate::i18n::text("Файл .nvph старше двух суток в каталоге кэша шейдеров NVIDIA."),
                Some("windows-nvidia-shader@1".into()),
            ),
            #[cfg(target_os = "windows")]
            SourceKind::CrashReport if minidump_header(header, opened.len()) => row(
                Status::Cache,
                crate::i18n::text(
                    "Дамп сбоя приложения старше 14 суток. В нём могут быть данные рабочего сеанса.",
                ),
                Some("windows-user-crashdump@1".into()),
            ),
            _ => row(
                Status::Skipped,
                crate::i18n::text("Поддерживаемый технический формат не подтверждён."),
                None,
            ),
        }
    };
    let after = file.metadata()?;
    if after.len() != opened.len()
        || after.modified()? != opened.modified()?
        || platform::identity(&file, &after)? != identity
    {
        return Ok(Some(row(
            Status::Skipped,
            crate::i18n::text("Файл изменился при чтении."),
            None,
        )));
    }
    if path.to_str().is_some() {
        if let Some(rule) = &decision.rule {
            decision.candidate = Some(Candidate {
                path: path.to_owned(),
                root: source.root.clone(),
                identity,
                directories: directories.into(),
                size: after.len(),
                modified: after.modified()?,
                rule: rule.clone(),
                browser: source.kind.requires_closed_app().then_some(source.label),
            });
        } else {
            decision.manual = true;
        }
    }
    Ok(Some(decision))
}

pub(crate) fn personal_snapshot(path: &Path) -> io::Result<(Candidate, bool)> {
    if !platform::valid_path(path) || path.to_str().is_none() {
        return Err(io::Error::other(crate::i18n::text(
            "Путь к файлу недоступен.",
        )));
    }
    let root = path
        .parent()
        .ok_or_else(|| io::Error::other(crate::i18n::text("Папка файла недоступна.")))?;
    let directories = directory_chain(root, root)?;
    let meta = fs::symlink_metadata(path)?;
    let valid = |meta: &Metadata| meta.is_file() && !platform::special(meta);
    if !valid(&meta) || !platform::owned(path, &meta) {
        return Err(io::Error::other(crate::i18n::text(
            "Для этого типа файла корзина недоступна.",
        )));
    }
    let mut file = platform::open_file(path)?;
    let opened = file.metadata()?;
    let identity = platform::identity(&file, &opened)?;
    if !valid(&opened)
        || !platform::owned_open(&file, &opened)
        || identity.volume != directories[0].volume
        || identity.links != 1
        || meta.len() != opened.len()
        || meta.modified()? != opened.modified()?
    {
        return Err(io::Error::other(crate::i18n::text(
            "Файл изменился или корзина для него недоступна.",
        )));
    }
    #[cfg(target_os = "linux")]
    if platform::identity(&file, &meta)? != identity {
        return Err(io::Error::other(crate::i18n::text("Файл был заменён.")));
    }
    let extension = path.extension().and_then(OsStr::to_str).unwrap_or_default();
    let mut header = Vec::with_capacity(SIMPLE_RECORD_LEN as usize);
    (&mut file)
        .take(SIMPLE_RECORD_LEN)
        .read_to_end(&mut header)?;
    let personal = platform::sensitive_path(path, false)
        || rules::personal_extension(&extension.to_ascii_lowercase())
        || rules::personal_signature(&header)
        || is_excluded(path, &platform::personal_directories());
    let after = file.metadata()?;
    if after.len() != opened.len() || after.modified()? != opened.modified()? {
        return Err(io::Error::other(crate::i18n::text(
            "Файл изменился при чтении.",
        )));
    }
    Ok((
        Candidate {
            path: path.into(),
            root: root.into(),
            identity,
            directories: directories.into(),
            size: opened.len(),
            modified: opened.modified()?,
            rule: "manual-personal@1".into(),
            browser: None,
        },
        personal,
    ))
}

/// Validate the exact reviewed object inside the recycle backend, after its setup.
pub(crate) fn checked_for_recycle(candidate: &Candidate) -> io::Result<fs::File> {
    #[cfg(target_os = "linux")]
    platform::check_home_mount(candidate.path())?;
    if !same_parent(candidate) {
        return Err(io::Error::other(crate::i18n::text(
            "Расположение файла изменилось после проверки.",
        )));
    }
    let file = platform::open_file(candidate.path())?;
    validate_opened(candidate, &file)?;
    Ok(file)
}

pub(crate) fn validate_opened(candidate: &Candidate, file: &fs::File) -> io::Result<()> {
    let opened = file.metadata()?;
    if !opened.is_file()
        || platform::special(&opened)
        || !platform::owned_open(file, &opened)
        || platform::identity(file, &opened)? != candidate.identity
        || opened.len() != candidate.size()
        || opened.modified()? != candidate.modified
    {
        return Err(io::Error::other(crate::i18n::text(
            "Файл изменился после проверки.",
        )));
    }
    Ok(())
}

pub(crate) fn same_parent(candidate: &Candidate) -> bool {
    candidate.path.parent().is_some_and(|parent| {
        directory_chain(&candidate.root, parent)
            .is_ok_and(|chain| chain.as_slice() == candidate.directories.as_ref())
    })
}

pub(crate) fn recheck(
    candidate: &Candidate,
    sources: &[Source],
    exclusions: &[PathBuf],
) -> io::Result<()> {
    let source = sources
        .iter()
        .find(|source| source.kind != SourceKind::Review && source.root == candidate.root)
        .ok_or_else(|| {
            io::Error::other(crate::i18n::text("источник очистки больше не доступен"))
        })?;
    let parent = candidate
        .path
        .parent()
        .ok_or_else(|| io::Error::other(crate::i18n::text("папка файла недоступна")))?;
    if (!nested_source(source.kind) && parent != source.root)
        || is_excluded(&candidate.path, exclusions)
    {
        return Err(io::Error::other(crate::i18n::text("расположение защищено")));
    }
    let directories = directory_chain(&source.root, parent)?;
    if directories.as_slice() != candidate.directories.as_ref() {
        return Err(io::Error::other(crate::i18n::text(
            "папка изменилась после проверки",
        )));
    }
    let rules = rules::current();
    let fresh = inspect(
        &candidate.path,
        source,
        &directories,
        exclusions,
        rules.iter().find(|rule| rule.applies(source.kind)),
        SystemTime::now(),
    )?;
    if fresh.and_then(|row| row.candidate).as_ref() != Some(candidate) {
        return Err(io::Error::other(crate::i18n::text(
            "файл изменился или больше не соответствует правилу",
        )));
    }
    Ok(())
}

fn old_enough(metadata: &Metadata, now: SystemTime, days: u64) -> bool {
    let age = Duration::from_secs(days * DAY);
    let check = |time: io::Result<SystemTime>| {
        time.ok()
            .and_then(|at| now.duration_since(at).ok())
            .is_some_and(|elapsed| elapsed >= age)
    };
    // On Windows, reading a file during preview can advance its access time.
    check(metadata.modified()) && (cfg!(target_os = "windows") || check(metadata.accessed()))
}

#[cfg(any(test, target_os = "windows"))]
fn nvidia_shader_stem(name: &str) -> bool {
    name.len() == 16 && name.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(any(test, target_os = "windows"))]
fn crash_report_stem(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(app, pid)| {
        Path::new(app)
            .extension()
            .and_then(OsStr::to_str)
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
            && pid.parse::<u32>().is_ok_and(|pid| pid != 0)
            && pid.bytes().all(|byte| byte.is_ascii_digit())
    })
}

#[cfg(any(test, target_os = "windows"))]
fn minidump_header(header: &[u8], size: u64) -> bool {
    let Some(header) = header.get(..16) else {
        return false;
    };
    let field = |at: usize| u32::from_le_bytes(header[at..at + 4].try_into().unwrap());
    let streams = field(8);
    let directory = field(12);
    header.starts_with(b"MDMP")
        && field(4) as u16 == 0xa793
        && streams != 0
        && directory >= 32
        && u64::from(directory) + 12 * u64::from(streams) <= size
}

fn serialize_path<S: serde::Serializer>(path: &Path, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&path.to_string_lossy())
}

/// Default cleanup selection. Proven cache is checked. Ambiguous temporary
/// files and crash dumps stay visible until the user selects them.
pub fn preselect_for_cleanup(category: Category, rule: Option<&str>) -> bool {
    !matches!(category, Category::CrashReports | Category::Custom)
        && rule.is_some_and(|rule| !rule.starts_with("windows-user-temp@"))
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

    #[test]
    fn default_plan_checks_only_proven_cache() {
        assert!(preselect_for_cleanup(
            Category::WebCache,
            Some("chromium-simple-entry@3")
        ));
        assert!(preselect_for_cleanup(
            Category::ApplicationCache,
            Some("windows-nvidia-shader@1")
        ));
        assert!(!preselect_for_cleanup(
            Category::Temporary,
            Some("windows-user-temp@1")
        ));
        assert!(!preselect_for_cleanup(
            Category::CrashReports,
            Some("windows-user-crashdump@1")
        ));
        assert!(!preselect_for_cleanup(Category::Temporary, None));
    }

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
            mask: None,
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
        let dir = crate::platform::test_tempdir();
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

        let dir = crate::platform::test_tempdir();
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
    fn custom_mask_preserves_personal_files_and_requires_the_original_rule() {
        let fixture = crate::platform::test_tempdir();
        let root = fixture.path();
        fs::write(root.join("plain.log"), b"example cache data").unwrap();
        fs::write(root.join("photo.log"), b"\xff\xd8\xff\xe0photo data").unwrap();
        fs::write(root.join("notes.docx.log"), b"document data").unwrap();
        fs::write(root.join("outside.tmp"), b"example temp data").unwrap();
        let mut source = Source {
            root: root.into(),
            kind: SourceKind::Custom,
            label: "Тест",
            mask: Some("*.log".into()),
        };
        let mut report = Report::default();
        scan_source(
            &source,
            &[],
            None,
            &AtomicBool::new(false),
            SystemTime::now(),
            &mut report,
            &mut |_, _| {},
        );
        assert_eq!(report.rows.len(), 3);
        assert_eq!(status(&report, "photo.log"), Status::Protected);
        assert_eq!(status(&report, "notes.docx.log"), Status::Protected);
        let row = report
            .rows
            .iter()
            .find(|row| row.path.ends_with("plain.log"))
            .unwrap();
        let candidate = row.candidate().unwrap();
        assert!(!preselect_for_cleanup(row.category, row.rule.as_deref()));
        assert!(recheck(candidate, std::slice::from_ref(&source), &[]).is_ok());
        assert!(recheck(candidate, &[], &[]).is_err());
        source.mask = Some("plain.*".into());
        assert!(recheck(candidate, &[source], &[]).is_err());
    }

    #[test]
    fn nested_cache_requires_the_same_ancestors_and_current_exclusions() {
        let fixture = crate::platform::test_tempdir();
        let root = fixture.path().join("cache");
        let first = root.join("first");
        let parent = first.join("second");
        fs::create_dir_all(&parent).unwrap();
        let path = parent.join("0000000000000001_0");
        fs::write(&path, cache_entry()).unwrap();
        let excluded = root.join("excluded");
        fs::create_dir(&excluded).unwrap();
        fs::write(excluded.join("0000000000000002_0"), cache_entry()).unwrap();
        let mut too_deep = root.clone();
        for _ in 0..=MAX_NESTED_LEVELS {
            too_deep.push("more");
        }
        fs::create_dir_all(&too_deep).unwrap();
        fs::write(too_deep.join("0000000000000003_0"), cache_entry()).unwrap();

        let stop = AtomicBool::new(false);
        let report = review(&root, SourceKind::Chromium, &[excluded], &stop);
        assert!(report.limited);
        assert_eq!(report.rows.len(), 1, "{report:?}");
        assert_eq!(report.rows[0].path, path);
        assert!(
            review(&root, SourceKind::Review, &[], &stop)
                .rows
                .is_empty()
        );
        let candidate = report.rows[0].candidate().unwrap();
        let sources = [Source {
            mask: None,
            root,
            kind: SourceKind::Chromium,
            label: "Тест",
        }];
        assert!(recheck(candidate, &sources, &[]).is_ok());
        assert!(recheck(candidate, &sources, std::slice::from_ref(&first)).is_err());

        // Restore the original file and immediate parent at the same path,
        // but under a different ancestor.
        let previous = fixture.path().join("previous");
        fs::rename(&first, &previous).unwrap();
        fs::create_dir(&first).unwrap();
        fs::rename(previous.join("second"), parent).unwrap();
        assert!(path.is_file());
        assert!(!same_parent(candidate));
        assert!(recheck(candidate, &sources, &[]).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn nested_cache_does_not_scan_through_directory_symlinks() {
        let fixture = crate::platform::test_tempdir();
        let root = fixture.path().join("cache");
        let outside = fixture.path().join("outside");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&outside).unwrap();
        let path = outside.join("0000000000000001_0");
        fs::write(&path, cache_entry()).unwrap();
        std::os::unix::fs::symlink(outside, root.join("linked")).unwrap();
        let report = review(&root, SourceKind::Chromium, &[], &AtomicBool::new(false));
        assert!(report.rows.iter().all(|row| row.candidate().is_none()));
        assert_eq!(fs::read(&path).unwrap(), cache_entry());
    }

    #[test]
    fn temp_overview_respects_depth_age_and_type() {
        let dir = crate::platform::test_tempdir();
        let root = dir.path();
        fs::create_dir(root.join("subdir")).unwrap();
        write_age(&root.join("subdir").join("hidden.tmp"), b"unknown", 45);
        write_age(&root.join("fresh.tmp"), b"unknown", 1);
        write_age(&root.join("old.txt"), b"data", 45);
        write_age(&root.join("old.TEMP"), b"unknown", 45);
        write_age(&root.join("photo.tmp"), b"\xff\xd8\xffdata", 45);
        write_age(&root.join("notes.docx.tmp"), b"editing data", 45);

        let report = review(root, SourceKind::Temp, &[], &AtomicBool::new(false));
        assert_eq!(report.rows.len(), 4, "{report:?}");
        let expected = if cfg!(target_os = "windows") {
            Status::Cache
        } else {
            Status::Skipped
        };
        assert_eq!(status(&report, "old.TEMP"), expected);
        assert_eq!(status(&report, "hidden.tmp"), expected);
        assert_eq!(status(&report, "photo.tmp"), Status::Protected);
        assert_eq!(status(&report, "notes.docx.tmp"), Status::Protected);
    }

    #[test]
    fn saved_plan_refuses_replacements_and_ignores_new_files() {
        let dir = crate::platform::test_tempdir();
        let file = dir.path().join("0000000000000001_0");
        fs::write(&file, cache_entry()).unwrap();
        let current = || {
            review(
                dir.path(),
                SourceKind::ChromiumApp,
                &[],
                &AtomicBool::new(false),
            )
        };
        let plan = ReadyPlan::from_report(&current());
        assert_eq!(plan.summary().0, 1);
        fs::rename(&file, dir.path().join("saved-old")).unwrap();
        fs::write(&file, cache_entry()).unwrap();
        fs::write(dir.path().join("0000000000000002_0"), cache_entry()).unwrap();
        let ready = plan.review(current());
        assert_eq!(ready.rows.len(), 1);
        assert_eq!(ready.rows[0].path, file);
        assert!(ready.rows[0].candidate().is_none());
    }

    #[test]
    fn classifies_only_verified_electron_cache_entries() {
        let dir = crate::platform::test_tempdir();
        let kept = dir.path().join("Cookies");
        let file = dir.path().join("0000000000000001_0");
        fs::write(&kept, b"SQLite format 3\0").unwrap();
        fs::write(&file, cache_entry()).unwrap();
        let report = review(
            dir.path(),
            SourceKind::ChromiumApp,
            &[],
            &AtomicBool::new(false),
        );
        assert_eq!(status(&report, "Cookies"), Status::Protected);
        let eligible = report.rows.iter().find(|row| row.path == file).unwrap();
        assert_eq!(eligible.category, Category::ApplicationCache);
        assert_eq!(eligible.candidate().unwrap().browser, Some("Тест"));
    }

    #[test]
    fn requires_known_shader_name_and_bounded_minidump_directory() {
        assert!(nvidia_shader_stem("0000a91d1234ABCD"));
        assert!(!nvidia_shader_stem("work"));
        assert!(crash_report_stem("Demo.EXE.1234"));
        assert!(!crash_report_stem("Demo.exe.0"));
        assert!(!crash_report_stem("Demo.log.1234"));
        let mut header = vec![0; 32];
        header[..4].copy_from_slice(b"MDMP");
        header[4..8].copy_from_slice(&0xa793u32.to_le_bytes());
        header[8..12].copy_from_slice(&3u32.to_le_bytes());
        header[12..16].copy_from_slice(&32u32.to_le_bytes());
        assert!(minidump_header(&header, 68));
        assert!(!minidump_header(&header, 67));
        assert!(!minidump_header(&header[..4], 68));
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn temp_and_deep_candidates_use_the_same_validation_on_retry() {
        let dir = crate::platform::test_tempdir();
        let root = dir.path();
        let temp = root.join("old.tmp");
        let shader = root.join("0000a91d1234ABCD.nvph");
        let dump = root.join("demo.exe.1234.dmp");
        let invalid = root.join("demo.exe.1235.dmp");
        let mut header = vec![0; 44];
        header[..4].copy_from_slice(b"MDMP");
        header[4..8].copy_from_slice(&0xa793u32.to_le_bytes());
        header[8..12].copy_from_slice(&1u32.to_le_bytes());
        header[12..16].copy_from_slice(&32u32.to_le_bytes());
        write_age(&temp, b"temporary", 3);
        write_age(&shader, b"shader", 3);
        write_age(&dump, &header, 15);
        write_age(&invalid, b"not a minidump", 15);
        for (path, kind) in [
            (&temp, SourceKind::Temp),
            (&shader, SourceKind::NvidiaShader),
            (&dump, SourceKind::CrashReport),
        ] {
            let report = review(root, kind, &[], &AtomicBool::new(false));
            let candidate = report
                .rows
                .iter()
                .find(|row| &row.path == path)
                .and_then(Row::candidate)
                .unwrap();
            let sources = [Source {
                mask: None,
                root: root.into(),
                kind,
                label: "Тест",
            }];
            assert!(recheck(candidate, &sources, &[]).is_ok());
            assert!(recheck(candidate, &sources, std::slice::from_ref(path)).is_err());
            let now = SystemTime::now();
            let handle = File::options().write(true).open(path).unwrap();
            handle
                .set_times(FileTimes::new().set_accessed(now))
                .unwrap();
            assert!(recheck(candidate, &sources, &[]).is_err());
            drop(handle);
            assert!(
                recheck(candidate, &sources, &[]).is_ok(),
                "access time changes during preview on Windows"
            );
            File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_times(FileTimes::new().set_modified(now))
                .unwrap();
            assert!(recheck(candidate, &sources, &[]).is_err());
        }
        let report = review(root, SourceKind::CrashReport, &[], &AtomicBool::new(false));
        assert_eq!(status(&report, "demo.exe.1235.dmp"), Status::Skipped);
    }

    #[test]
    fn cancel_returns_partial_report() {
        let dir = crate::platform::test_tempdir();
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
        let dir = crate::platform::test_tempdir();
        let other = crate::platform::test_tempdir();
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
