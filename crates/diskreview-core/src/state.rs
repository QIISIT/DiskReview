use crate::operations::Outcome;
use crate::scan::Candidate;
use directories::BaseDirs;
use rusqlite::Connection;
use std::error::Error;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const FILE_PRESENT: &str =
    "Файл на месте. Незавершённая операция закрыта, путь снова можно очистить.";
const FILE_MISSING: &str =
    "Файла на месте нет. Проверьте корзину. Если всё в порядке, нажмите «Я проверил».";
const FILE_OTHER: &str = "По этому пути не обычный файл. Удаление не выполнялось. Нажмите «Я проверил», когда проверите путь.";
const PERMANENT_UNCERTAIN: &str = "Операция прервана. Проверьте исходный путь и соседнюю папку .diskreview-pending-* перед закрытием записи.";
const ACKNOWLEDGED: &str = "Проверено вручную. Путь снова можно очистить.";

pub struct JournalEntry {
    pub id: i64,
    pub path: String,
    pub when: String,
    pub permanent_bytes: Option<i64>,
    pub rule: String,
    pub status: String,
    pub message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JournalDecision {
    Recheck,
    Acknowledge,
}

pub struct ReconcileReport {
    pub closed: usize,
    pub still_open: usize,
}

enum PathPresence {
    RegularFile,
    Missing,
    Other,
    Unreadable(String),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Appearance {
    pub accent: Option<[u8; 3]>,
    pub background: Option<[u8; 3]>,
    pub dim: bool,
}

fn encode_color(color: Option<[u8; 3]>) -> String {
    color.map_or_else(|| "-".into(), |[r, g, b]| format!("{r:02x}{g:02x}{b:02x}"))
}

fn decode_color(text: &str) -> Option<[u8; 3]> {
    if text.len() != 6 || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let bytes = u32::from_str_radix(text, 16).ok()?.to_be_bytes();
    Some([bytes[1], bytes[2], bytes[3]])
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Schedule {
    pub enabled: bool,
    pub weekly: bool,
    pub hour: u8,
    pub minute: u8,
}

impl Default for Schedule {
    fn default() -> Self {
        Self {
            enabled: false,
            weekly: false,
            hour: 18,
            minute: 0,
        }
    }
}

impl Schedule {
    pub fn time(self) -> String {
        format!("{:02}:{:02}", self.hour, self.minute)
    }

    fn valid(self) -> bool {
        self.hour < 24 && self.minute < 60
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TraySettings {
    pub hide: bool,
    pub startup: bool,
}

impl Default for TraySettings {
    fn default() -> Self {
        Self {
            hide: true,
            startup: false,
        }
    }
}

const DATABASE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(4);

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct WindowGeometry {
    pub width: u32,
    pub height: u32,
    pub position: Option<(i32, i32)>,
}
impl WindowGeometry {
    pub fn valid(&self) -> bool {
        (750..=16384).contains(&self.width) && (560..=16384).contains(&self.height)
    }
}

pub struct State {
    db: Connection,
    pub(crate) scheduled_operation: bool,
    lock_path: PathBuf,
}

impl State {
    pub fn last_scan(&self) -> Result<Option<String>> {
        self.preference("overview.last_scan_utc")
    }

    pub fn record_scan(&self) -> Result<()> {
        self.db.execute("INSERT OR REPLACE INTO preferences(key,value) VALUES ('overview.last_scan_utc',strftime('%Y-%m-%d %H:%M','now'))", [])?;
        Ok(())
    }

    pub fn open() -> Result<Self> {
        Self::open_at(&Self::path()?)
    }

    pub fn window_geometry(&self) -> Result<Option<WindowGeometry>> {
        Ok(self
            .preference("window.geometry")?
            .and_then(|v| serde_json::from_str::<WindowGeometry>(&v).ok())
            .filter(WindowGeometry::valid))
    }
    pub fn set_window_geometry(&self, g: WindowGeometry) -> Result<()> {
        if !g.valid() {
            return Err(crate::i18n::text("Недопустимый размер окна.").into());
        }
        self.set_preference("window.geometry", Some(&serde_json::to_string(&g)?))
    }
    pub fn read_english() -> Result<bool> {
        Self::open_read_only()?.map_or(Ok(false), |s| {
            Ok(s.preference("language")?.as_deref() == Some("en"))
        })
    }
    pub fn set_english(&self, english: bool) -> Result<()> {
        self.set_preference("language", Some(if english { "en" } else { "ru" }))
    }

    pub fn read_saved_exclusions() -> Result<Vec<PathBuf>> {
        Self::open_read_only()?.map_or_else(|| Ok(Vec::new()), |state| state.exclusions())
    }

    pub fn scheduled_scan_inputs() -> Result<Option<Vec<PathBuf>>> {
        let Some(state) = Self::open_read_only()? else {
            return Ok(None);
        };
        let _lock = state.cleanup_lock()?;
        if state.read_schedule()?.enabled {
            Ok(Some(state.exclusions()?))
        } else {
            Ok(None)
        }
    }

    fn open_read_only() -> Result<Option<Self>> {
        let path = Self::path()?;
        if !path.try_exists()? {
            return Ok(None);
        }
        let db = Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        db.busy_timeout(DATABASE_TIMEOUT)?;
        Ok(Some(Self {
            db,
            scheduled_operation: false,
            lock_path: path.with_file_name("cleanup-lock.sqlite3"),
        }))
    }

    pub(crate) fn path() -> Result<PathBuf> {
        let base = BaseDirs::new().ok_or(crate::i18n::text("системный профиль недоступен"))?;
        let root = if cfg!(target_os = "windows") {
            base.data_local_dir()
        } else {
            base.state_dir().unwrap_or(base.data_local_dir())
        };
        Ok(root.join("DiskReview").join("review.sqlite3"))
    }

    pub(crate) fn open_at(path: &Path) -> Result<Self> {
        let folder = path
            .parent()
            .ok_or(crate::i18n::text("папка настроек недоступна"))?;
        fs::create_dir_all(folder)?;
        let db = Connection::open(path)?;
        db.busy_timeout(DATABASE_TIMEOUT)?;
        let journal_mode: String = db.pragma_query_value(None, "journal_mode", |row| row.get(0))?;
        if !journal_mode.eq_ignore_ascii_case("wal") {
            db.pragma_update(None, "journal_mode", "WAL")?;
        }
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS preferences (
                key TEXT PRIMARY KEY NOT NULL,
                value TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS ready_plans(id INTEGER PRIMARY KEY AUTOINCREMENT, data TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS exclusions (path TEXT PRIMARY KEY NOT NULL);
             CREATE TABLE IF NOT EXISTS cleanup_log (
               id INTEGER PRIMARY KEY, path TEXT NOT NULL, rule TEXT NOT NULL,
               started TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
               status TEXT NOT NULL DEFAULT 'pending', message TEXT NOT NULL DEFAULT ''
             );
             CREATE TABLE IF NOT EXISTS permanent_intents (
                 id INTEGER PRIMARY KEY REFERENCES cleanup_log(id), bytes INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS permanent_recovery (
                 id INTEGER PRIMARY KEY REFERENCES permanent_intents(id), identity TEXT NOT NULL
             );
             CREATE UNIQUE INDEX IF NOT EXISTS cleanup_pending
               ON cleanup_log(path) WHERE status IN ('pending', 'verify');",
        )?;
        Ok(Self {
            db,
            scheduled_operation: false,
            lock_path: path.with_file_name("cleanup-lock.sqlite3"),
        })
    }

    pub(crate) fn cleanup_lock(&self) -> Result<Connection> {
        // A separate connection keeps the interprocess lock while journal entries
        // are committed independently before and after each system action.
        let lock = Connection::open(&self.lock_path)?;
        lock.busy_timeout(DATABASE_TIMEOUT)?;
        lock.execute_batch("BEGIN IMMEDIATE").map_err(|error| {
            localized_format!(
                "Не удалось заблокировать изменения очистки и исключений. {error}",
                error = error
            )
        })?;
        Ok(lock)
    }

    pub(crate) fn cleanup_intent(
        &mut self,
        candidate: &Candidate,
        mode: crate::operations::RemovalMode,
    ) -> Result<(i64, Vec<PathBuf>)> {
        let path = candidate
            .path
            .to_str()
            .ok_or(crate::i18n::text("кодировка пути не поддерживается"))?;
        let tx = self
            .db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let exclusions = {
            let mut stmt = tx.prepare("SELECT path FROM exclusions")?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(0).map(PathBuf::from))?;
            rows.collect::<std::result::Result<Vec<_>, _>>()?
        };
        let rule = if self.scheduled_operation {
            localized_format!("Расписание · {}", candidate.rule)
        } else {
            candidate.rule.clone()
        };
        let changed = tx.execute(
            "INSERT OR IGNORE INTO cleanup_log(path, rule) VALUES (?1, ?2)",
            [path, &rule],
        )?;
        if changed != 1 {
            return Err(crate::i18n::text(
                "Для этого пути есть операция, требующая проверки в журнале.",
            )
            .into());
        }
        let id = tx.last_insert_rowid();
        if mode.is_permanent() {
            tx.execute(
                "INSERT INTO permanent_intents(id, bytes) VALUES (?1, ?2)",
                rusqlite::params![id, i64::try_from(candidate.size())?],
            )?;
            #[cfg(target_os = "linux")]
            if let Some(identity) = candidate.recovery_identity() {
                tx.execute(
                    "INSERT INTO permanent_recovery(id, identity) VALUES (?1, ?2)",
                    rusqlite::params![id, serde_json::to_string(&identity)?],
                )?;
            }
        }
        tx.commit()?;
        Ok((id, exclusions))
    }

    pub(crate) fn cleanup_finish(&self, id: i64, result: Outcome, message: &str) -> Result<()> {
        let changed = self.db.execute(
            "UPDATE cleanup_log SET status=?2, message=?3 WHERE id=?1 AND status='pending'",
            rusqlite::params![id, result.key(), message],
        )?;
        if changed != 1 {
            return Err(crate::i18n::text("запись операции недоступна").into());
        }
        Ok(())
    }

    pub fn journal(&self) -> Result<Vec<JournalEntry>> {
        let mut entries = self.journal_where("status IN ('pending', 'verify') ORDER BY id DESC")?;
        entries.extend(
            self.journal_where("status NOT IN ('pending', 'verify') ORDER BY id DESC LIMIT 300")?,
        );
        Ok(entries)
    }

    fn journal_where(&self, filter: &str) -> Result<Vec<JournalEntry>> {
        let sql = format!(
            "SELECT id, path, started, rule, status, message,
                (SELECT bytes FROM permanent_intents p WHERE p.id=cleanup_log.id)
             FROM cleanup_log WHERE {filter}"
        );
        let mut stmt = self.db.prepare(&sql)?;
        let entries = stmt.query_map([], |row| {
            Ok(JournalEntry {
                permanent_bytes: row.get(6)?,
                id: row.get(0)?,
                path: row.get(1)?,
                when: row.get(2)?,
                rule: row.get(3)?,
                status: row.get(4)?,
                message: row.get(5)?,
            })
        })?;
        Ok(entries.collect::<std::result::Result<_, _>>()?)
    }

    /// Close interrupted rows when the original file is still present.
    /// A missing file stays open until the user confirms they checked the trash.
    pub fn reconcile_unresolved(&mut self) -> Result<ReconcileReport> {
        let _lock = self.cleanup_lock()?;
        let open = self.journal_where("status IN ('pending', 'verify') ORDER BY id")?;
        let mut closed = 0usize;
        for entry in open {
            if entry.permanent_bytes.is_some() {
                #[cfg(target_os = "linux")]
                match self.recover_permanent(&entry) {
                    Ok(Some(restored)) => {
                        let message =
                            localized_format!("Файл восстановлен: {}", restored.display());
                        if self.close_journal(entry.id, "restored", &message)? {
                            closed += 1;
                        }
                        continue;
                    }
                    Err(error) => {
                        let message = localized_format!(
                            "Не удалось восстановить прерванное удаление: {error}",
                            error = error
                        );
                        self.close_journal(entry.id, "verify", &message)?;
                        continue;
                    }
                    Ok(None) => {}
                }
                if entry.status == "pending" {
                    self.close_journal(entry.id, "verify", crate::i18n::text(PERMANENT_UNCERTAIN))?;
                }
                continue;
            }
            let decision = match (entry.status.as_str(), path_presence(Path::new(&entry.path))) {
                (_, PathPresence::RegularFile) => Some(("failed", FILE_PRESENT)),
                ("pending", PathPresence::Missing) => Some(("verify", FILE_MISSING)),
                _ => None,
            };
            let Some((status, message)) = decision else {
                continue;
            };
            if self.close_journal(entry.id, status, message)? && status != "verify" {
                closed += 1;
            }
        }
        Ok(ReconcileReport {
            closed,
            still_open: self.open_journal_count()?,
        })
    }

    #[cfg(target_os = "linux")]
    fn recover_permanent(&self, entry: &JournalEntry) -> Result<Option<PathBuf>> {
        use rusqlite::OptionalExtension;
        let identity: Option<String> = self
            .db
            .query_row(
                "SELECT identity FROM permanent_recovery JOIN cleanup_log USING(id)
             WHERE id=?1 AND status IN ('pending','verify')",
                [entry.id],
                |row| row.get(0),
            )
            .optional()?;
        let (Some(identity), Some(base)) = (identity, BaseDirs::new()) else {
            return Ok(None);
        };
        let identity: crate::permanent::RecoveryIdentity = serde_json::from_str(&identity)?;
        if entry.permanent_bytes != i64::try_from(identity.bytes).ok() {
            return Ok(None);
        }
        Ok(crate::permanent::recover(
            Path::new(&entry.path),
            &identity,
            base.home_dir(),
            entry.id,
        )?)
    }

    pub fn resolve_journal(&mut self, id: i64, decision: JournalDecision) -> Result<String> {
        let _lock = self.cleanup_lock()?;
        let (path, status, permanent): (String, String, bool) = self
            .db
            .query_row(
                "SELECT path, status, EXISTS(SELECT 1 FROM permanent_intents p WHERE p.id=cleanup_log.id) FROM cleanup_log WHERE id=?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .map_err(|_| crate::i18n::text("Запись журнала не найдена."))?;
        if status != "pending" && status != "verify" {
            return Err(crate::i18n::text("Эта запись уже закрыта.").into());
        }
        let (status, message) = match decision {
            JournalDecision::Acknowledge => ("checked", ACKNOWLEDGED.to_owned()),
            JournalDecision::Recheck if permanent => {
                ("verify", crate::i18n::text(PERMANENT_UNCERTAIN).to_owned())
            }
            JournalDecision::Recheck => match path_presence(Path::new(&path)) {
                PathPresence::RegularFile => ("failed", FILE_PRESENT.to_owned()),
                PathPresence::Missing => ("verify", FILE_MISSING.to_owned()),
                PathPresence::Other => ("verify", FILE_OTHER.to_owned()),
                PathPresence::Unreadable(error) => (
                    "verify",
                    localized_format!("Не удалось проверить путь: {error}", error = error),
                ),
            },
        };
        if !self.close_journal(id, status, &message)? {
            return Err(crate::i18n::text("Эта запись уже закрыта.").into());
        }
        Ok(message)
    }

    fn close_journal(&self, id: i64, status: &str, message: &str) -> Result<bool> {
        let changed = self.db.execute(
            "UPDATE cleanup_log SET status=?2, message=?3
             WHERE id=?1 AND status IN ('pending', 'verify')",
            rusqlite::params![id, status, message],
        )?;
        Ok(changed == 1)
    }

    fn open_journal_count(&self) -> Result<usize> {
        let count: i64 = self.db.query_row(
            "SELECT COUNT(*) FROM cleanup_log WHERE status IN ('pending', 'verify')",
            [],
            |row| row.get(0),
        )?;
        Ok(count as usize)
    }

    pub(crate) fn preference(&self, key: &str) -> Result<Option<String>> {
        use rusqlite::OptionalExtension;
        Ok(self
            .db
            .query_row("SELECT value FROM preferences WHERE key=?1", [key], |row| {
                row.get(0)
            })
            .optional()?)
    }

    pub(crate) fn set_preference(&self, key: &str, value: Option<&str>) -> Result<()> {
        if let Some(value) = value {
            self.db.execute(
                "INSERT OR REPLACE INTO preferences VALUES (?1, ?2)",
                [key, value],
            )?;
        } else {
            self.db
                .execute("DELETE FROM preferences WHERE key=?1", [key])?;
        }
        Ok(())
    }

    pub fn permanent_deletion(&self) -> Result<bool> {
        Ok(self.preference("cleanup.permanent")?.as_deref() == Some("1"))
    }

    pub fn set_permanent_deletion(&self, enabled: bool) -> Result<()> {
        self.set_preference("cleanup.permanent", enabled.then_some("1"))
    }

    pub fn tray_settings(&self) -> Result<TraySettings> {
        Ok(match self.preference("tray.behavior")?.as_deref() {
            Some("0,0") => TraySettings {
                hide: false,
                startup: false,
            },
            Some("0,1") => TraySettings {
                hide: false,
                startup: true,
            },
            Some("1,1") => TraySettings {
                hide: true,
                startup: true,
            },
            _ => TraySettings::default(),
        })
    }

    pub fn set_tray_settings(&self, settings: TraySettings) -> Result<()> {
        let value = format!("{},{}", u8::from(settings.hide), u8::from(settings.startup));
        self.set_preference("tray.behavior", Some(&value))
    }

    pub fn custom_rules(&self) -> Result<Vec<crate::custom_rules::CustomRule>> {
        self.preference("custom_rules")?
            .map_or_else(|| Ok(Vec::new()), |value| Ok(serde_json::from_str(&value)?))
    }

    pub fn add_custom_rule(&self, rule: crate::custom_rules::CustomRule) -> Result<()> {
        let _lock = self.cleanup_lock()?;
        let (sources, _) = crate::platform::sources(true);
        if sources
            .iter()
            .any(|source| crate::custom_rules::overlap(&source.root, rule.folder()))
        {
            return Err(
                crate::i18n::text("Папка пересекается со встроенным источником очистки.").into(),
            );
        }
        let mut rules = self.custom_rules()?;
        if rules.len() >= crate::custom_rules::LIMIT {
            return Err(
                crate::i18n::text("Достигнут предел количества пользовательских правил.").into(),
            );
        }
        if rules
            .iter()
            .any(|other| crate::custom_rules::overlap(other.folder(), rule.folder()))
        {
            return Err(
                crate::i18n::text("Для этой папки или соседнего уровня уже есть правило.").into(),
            );
        }
        rules.push(rule);
        self.set_preference("custom_rules", Some(&serde_json::to_string(&rules)?))
    }

    pub fn remove_custom_rule(&self, folder: &Path) -> Result<()> {
        let _lock = self.cleanup_lock()?;
        let mut rules = self.custom_rules()?;
        rules.retain(|rule| !crate::scan::same_location(rule.folder(), folder));
        self.set_preference("custom_rules", Some(&serde_json::to_string(&rules)?))
    }

    pub fn schedule(&self) -> Result<Schedule> {
        let _lock = self.cleanup_lock()?;
        self.read_schedule()
    }

    pub(crate) fn read_schedule(&self) -> Result<Schedule> {
        self.preference("schedule")?.map_or_else(
            || Ok(Schedule::default()),
            |value| {
                let schedule: Schedule = serde_json::from_str(&value)?;
                if !schedule.valid() {
                    return Err(crate::i18n::text(
                        "сохранённое расписание содержит недопустимое время",
                    )
                    .into());
                }
                Ok(schedule)
            },
        )
    }

    pub fn set_schedule(&self, schedule: Schedule) -> Result<()> {
        self.configure_schedule(schedule, |_| Ok(()))
    }

    /// Keep Windows/systemd registration and the stored preference serialized.
    pub fn configure_schedule(
        &self,
        schedule: Schedule,
        mut configure: impl FnMut(Schedule) -> std::io::Result<()>,
    ) -> Result<()> {
        if !schedule.valid() {
            return Err(crate::i18n::text("укажите время в диапазоне 00:00–23:59").into());
        }
        let _lock = self.cleanup_lock()?;
        let previous = self.read_schedule()?;
        let serialized = serde_json::to_string(&schedule)?;
        let update = configure(schedule)
            .map_err(|error| error.into())
            .and_then(|()| self.set_preference("schedule", Some(&serialized)));
        if let Err(error) = update {
            return Err(match configure(previous) {
                Ok(()) => localized_format!("Расписание не обновлено. Прежняя регистрация восстановлена. {error}", error = error).into(),
                Err(recovery) => localized_format!("Расписание не обновлено. Восстановление регистрации не удалось. {error}. {recovery}", error = error, recovery = recovery).into(),
            });
        }
        Ok(())
    }

    pub fn save_ready_plan(&mut self, plan: &crate::scan::ReadyPlan) -> Result<i64> {
        let data = serde_json::to_string(plan)?;
        let tx = self.db.transaction()?;
        tx.execute("INSERT INTO ready_plans(data) VALUES(?1)", [data])?;
        let id = tx.last_insert_rowid();
        tx.execute("DELETE FROM ready_plans WHERE id <= ?1", [id - 8])?;
        tx.commit()?;
        Ok(id)
    }

    pub fn ready_plan(&self, id: i64) -> Result<crate::scan::ReadyPlan> {
        let data: String =
            self.db
                .query_row("SELECT data FROM ready_plans WHERE id = ?1", [id], |r| {
                    r.get(0)
                })?;
        Ok(serde_json::from_str(&data)?)
    }
    pub fn latest_plan_id(&self) -> Result<Option<i64>> {
        Ok(self
            .db
            .query_row("SELECT MAX(id) FROM ready_plans", [], |r| r.get(0))?)
    }
    pub fn request_plan(&self, id: i64) -> Result<()> {
        self.set_preference("ready_plan_request", Some(&id.to_string()))
    }
    pub fn take_plan_request(&self) -> Result<Option<i64>> {
        use rusqlite::OptionalExtension;
        let id: Option<String> = self
            .db
            .query_row(
                "DELETE FROM preferences WHERE key='ready_plan_request' RETURNING value",
                [],
                |r| r.get(0),
            )
            .optional()?;
        Ok(id.and_then(|s| s.parse().ok()))
    }
    pub fn auto_safe(&self) -> Result<bool> {
        Ok(self.preference("schedule.auto_safe")?.as_deref() == Some("yes"))
    }
    pub fn set_auto_safe(&self, enable: bool) -> Result<()> {
        let _lock = self.cleanup_lock()?;
        self.set_preference("schedule.auto_safe", enable.then_some("yes"))
    }
    pub fn request_scheduled_review(&self) -> Result<()> {
        self.set_preference("scheduled_review", Some("1"))
    }

    pub fn take_scheduled_review(&self) -> Result<bool> {
        if self.preference("scheduled_review")?.is_none() {
            return Ok(false);
        }
        let count = self
            .db
            .execute("DELETE FROM preferences WHERE key='scheduled_review'", [])?;
        Ok(count > 0)
    }

    pub fn auto_update(&self) -> Result<bool> {
        Ok(self.preference("auto_update")?.as_deref() == Some("true"))
    }

    pub fn set_auto_update(&self, enabled: bool) -> Result<()> {
        self.set_preference("auto_update", enabled.then_some("true"))
    }

    pub fn light(&self) -> Result<bool> {
        Ok(self.preference("theme")?.as_deref() == Some("light"))
    }

    pub fn set_light(&self, light: bool) -> Result<()> {
        self.set_preference("theme", Some(if light { "light" } else { "dark" }))
    }

    pub fn appearance(&self) -> Result<Appearance> {
        let value = self.preference("appearance")?.unwrap_or_default();
        let mut parts = value.split(',');
        Ok(Appearance {
            accent: parts.next().and_then(decode_color),
            background: parts.next().and_then(decode_color),
            dim: parts.next() == Some("1"),
        })
    }

    pub fn set_appearance(&self, appearance: Appearance) -> Result<()> {
        let value = format!(
            "{},{},{}",
            encode_color(appearance.accent),
            encode_color(appearance.background),
            u8::from(appearance.dim)
        );
        self.set_preference("appearance", Some(&value))
    }

    pub fn retry_msi(&self) -> Result<bool> {
        Ok(self.preference("retry_msi")?.as_deref() != Some("0"))
    }

    pub fn set_retry_msi(&self, retry: bool) -> Result<()> {
        self.set_preference("retry_msi", Some(if retry { "1" } else { "0" }))
    }

    pub fn exclusions(&self) -> Result<Vec<PathBuf>> {
        let mut stmt = self
            .db
            .prepare("SELECT path FROM exclusions ORDER BY path")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0).map(PathBuf::from))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    pub fn add_exclusion(&self, path: &Path) -> Result<()> {
        if !crate::platform::valid_path(path) {
            return Err(
                crate::i18n::text("укажите абсолютный путь без переходов к родителю").into(),
            );
        }
        let path = path
            .to_str()
            .ok_or(crate::i18n::text("кодировка пути не поддерживается"))?;
        let _lock = self.cleanup_lock()?;
        self.db
            .execute("INSERT OR IGNORE INTO exclusions VALUES (?1)", [path])?;
        Ok(())
    }

    pub fn remove_exclusion(&self, path: &str) -> Result<()> {
        let _lock = self.cleanup_lock()?;
        self.db
            .execute("DELETE FROM exclusions WHERE path = ?1", [path])?;
        Ok(())
    }
}

fn path_presence(path: &Path) -> PathPresence {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && !crate::platform::special(&meta) => PathPresence::RegularFile,
        Ok(_) => PathPresence::Other,
        Err(error) if error.kind() == io::ErrorKind::NotFound => PathPresence::Missing,
        Err(error) => PathPresence::Unreadable(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dashboard_timestamp_survives_reopen() {
        let temp = crate::platform::test_tempdir();
        let path = temp.path().join("overview.sqlite3");
        let state = State::open_at(&path).unwrap();
        assert_eq!(state.last_scan().unwrap(), None);
        state.record_scan().unwrap();
        let timestamp = state.last_scan().unwrap().unwrap();
        assert_eq!(timestamp.len(), 16);
        drop(state);
        assert_eq!(
            State::open_at(&path).unwrap().last_scan().unwrap(),
            Some(timestamp)
        );
    }

    #[test]
    fn tray_settings_default_to_hide_with_login_disabled_and_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tray.sqlite3");
        let state = State::open_at(&path).unwrap();
        assert_eq!(
            state.tray_settings().unwrap(),
            TraySettings {
                hide: true,
                startup: false
            }
        );
        for hide in [true, false] {
            for startup in [true, false] {
                let settings = TraySettings { hide, startup };
                state.set_tray_settings(settings).unwrap();
                assert_eq!(
                    State::open_at(&path).unwrap().tray_settings().unwrap(),
                    settings
                );
            }
        }
    }

    #[test]
    fn retains_exact_notification_plans_and_defaults_to_review_only() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = State::open_at(&dir.path().join("state.sqlite3")).unwrap();
        assert!(!state.auto_safe().unwrap());
        let plan = crate::scan::ReadyPlan::from_report(&crate::scan::Report::default());
        let old = state.save_ready_plan(&plan).unwrap();
        let new = state.save_ready_plan(&plan).unwrap();
        state.request_plan(old).unwrap();
        assert_eq!(state.take_plan_request().unwrap(), Some(old));
        assert_eq!(state.take_plan_request().unwrap(), None);
        assert_eq!(state.latest_plan_id().unwrap(), Some(new));
        for _ in 0..7 {
            state.save_ready_plan(&plan).unwrap();
        }
        assert!(state.ready_plan(old).is_err());
        assert_eq!(state.ready_plan(new).unwrap().summary(), (0, 0, false));
    }

    #[test]
    fn bundled_sqlite_includes_the_wal_fix() {
        assert!(rusqlite::version_number() >= 3_054_000);
    }

    #[test]
    fn state_uses_wal_and_rolling_back_a_schedule_restores_registration() {
        let dir = tempfile::tempdir().unwrap();
        let state = State::open_at(&dir.path().join("state.sqlite3")).unwrap();
        let mode: String = state
            .db
            .pragma_query_value(None, "journal_mode", |row| row.get(0))
            .unwrap();
        assert_eq!(mode, "wal");
        let old = Schedule::default();
        let next = Schedule {
            enabled: true,
            ..old
        };
        let mut changes = Vec::new();
        let result = state.configure_schedule(next, |schedule| {
            changes.push(schedule);
            if schedule == next {
                return Err(std::io::Error::other("registration rejected"));
            }
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(changes, [next, old]);
        assert_eq!(state.schedule().unwrap(), old);
    }

    #[test]
    fn appearance_survives_restart_and_resets_to_theme_colors() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("review.sqlite3");
        let settings = Appearance {
            accent: Some([0, 132, 255]),
            background: Some([245, 222, 199]),
            dim: true,
        };
        let state = State::open_at(&path).unwrap();
        assert_eq!(state.appearance().unwrap(), Appearance::default());
        state.set_light(true).unwrap();
        state.set_appearance(settings).unwrap();
        drop(state);

        let reopened = State::open_at(&path).unwrap();
        assert_eq!(reopened.appearance().unwrap(), settings);
        assert!(reopened.light().unwrap());
        reopened.set_appearance(Appearance::default()).unwrap();
        assert_eq!(reopened.appearance().unwrap(), Appearance::default());
        assert!(decode_color("???xxx").is_none());
    }

    #[test]
    fn concurrent_exclusions_wait_until_cleanup_releases_the_profile() {
        let tmp = tempfile::tempdir().unwrap();
        let state_path = tmp.path().join("review.sqlite3");
        let state = State::open_at(&state_path).unwrap();
        let second = State::open_at(&state_path).unwrap();
        let path = tmp.path().join("protected");
        let lock = state.cleanup_lock().unwrap();
        assert!(second.add_exclusion(&path).is_err());
        drop(lock);
        second.add_exclusion(&path).unwrap();
        assert_eq!(state.exclusions().unwrap(), [path]);
    }

    #[test]
    fn schedule_starts_disabled_and_review_request_is_consumed_once() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("review.sqlite3");
        let profile = State::open_at(&path).unwrap();
        assert_eq!(profile.schedule().unwrap(), Schedule::default());
        let schedule = Schedule {
            enabled: true,
            weekly: true,
            hour: 23,
            minute: 59,
        };
        profile.set_schedule(schedule).unwrap();
        assert!(
            profile
                .set_schedule(Schedule {
                    hour: 24,
                    ..schedule
                })
                .is_err()
        );
        profile.request_scheduled_review().unwrap();
        let reopened = State::open_at(&path).unwrap();
        assert_eq!(reopened.schedule().unwrap(), schedule);
        assert!(reopened.take_scheduled_review().unwrap());
        assert!(!profile.take_scheduled_review().unwrap());
    }

    #[test]
    fn settings_survive_reopen() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("review.sqlite3");
        let protected = tmp.path().join("Личные файлы");
        {
            let state = State::open_at(&db).unwrap();
            assert!(!state.light().unwrap());
            assert!(state.add_exclusion(Path::new("relative")).is_err());
            assert!(
                state
                    .add_exclusion(&tmp.path().join("other").join(".."))
                    .is_err()
            );
            state.set_light(true).unwrap();
            state.add_exclusion(&protected).unwrap();
            state.add_exclusion(&protected).unwrap();
        }
        let state = State::open_at(&db).unwrap();
        assert!(state.light().unwrap());
        assert_eq!(
            state.exclusions().unwrap(),
            std::slice::from_ref(&protected)
        );
        state.remove_exclusion(protected.to_str().unwrap()).unwrap();
        assert!(state.exclusions().unwrap().is_empty());
    }

    fn insert_journal(state: &State, path: &Path, status: &str) -> i64 {
        state
            .db
            .execute(
                "INSERT INTO cleanup_log(path, rule, status, message) VALUES (?1, 'rule', ?2, '')",
                rusqlite::params![path.to_str().unwrap(), status],
            )
            .unwrap();
        state.db.last_insert_rowid()
    }

    #[test]
    fn unresolved_entries_stay_visible_past_the_history_limit() {
        let dir = tempfile::tempdir().unwrap();
        let state = State::open_at(&dir.path().join("review.sqlite3")).unwrap();
        let early = dir.path().join("early-pending");
        let late = dir.path().join("late-pending");
        insert_journal(&state, &early, "pending");
        for index in 0..305 {
            insert_journal(&state, &dir.path().join(format!("done-{index}")), "moved");
        }
        insert_journal(&state, &late, "verify");
        let journal = state.journal().unwrap();
        let open: Vec<_> = journal
            .iter()
            .filter(|entry| matches!(entry.status.as_str(), "pending" | "verify"))
            .map(|entry| entry.path.as_str())
            .collect();
        assert!(open.contains(&early.to_str().unwrap()));
        assert!(open.contains(&late.to_str().unwrap()));
        assert_eq!(open.len(), 2);
        assert!(journal.len() > 300);
        assert!(journal.len() <= 302);
    }

    #[test]
    fn startup_closes_a_present_file_and_keeps_a_missing_one_until_acknowledged() {
        let dir = tempfile::tempdir().unwrap();
        let present = dir.path().join("still-here");
        let missing = dir.path().join("gone");
        fs::write(&present, b"data").unwrap();
        let mut state = State::open_at(&dir.path().join("review.sqlite3")).unwrap();
        let present_id = insert_journal(&state, &present, "pending");
        let missing_id = insert_journal(&state, &missing, "pending");

        let report = state.reconcile_unresolved().unwrap();
        assert_eq!(report.closed, 1);
        assert_eq!(report.still_open, 1);
        let journal = state.journal().unwrap();
        let present_row = journal.iter().find(|entry| entry.id == present_id).unwrap();
        assert_eq!(present_row.status, "failed");
        let missing_row = journal.iter().find(|entry| entry.id == missing_id).unwrap();
        assert_eq!(missing_row.status, "verify");

        let again = state
            .resolve_journal(missing_id, JournalDecision::Recheck)
            .unwrap();
        assert!(again.contains("корзину"));
        assert_eq!(state.open_journal_count().unwrap(), 1);
        state
            .resolve_journal(missing_id, JournalDecision::Acknowledge)
            .unwrap();
        assert_eq!(state.open_journal_count().unwrap(), 0);
        insert_journal(&state, &missing, "pending");
        assert_eq!(state.open_journal_count().unwrap(), 1);
    }
}
