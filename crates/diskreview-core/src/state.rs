use crate::operations::Outcome;
use crate::scan::Candidate;
use directories::BaseDirs;
use rusqlite::Connection;
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

pub struct JournalEntry {
    pub path: String,
    pub when: String,
    pub rule: String,
    pub status: String,
    pub message: String,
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

pub struct State {
    db: Connection,
    lock_path: PathBuf,
}

impl State {
    pub fn open() -> Result<Self> {
        Self::open_at(&Self::path()?)
    }

    pub fn read_saved_exclusions() -> Result<Vec<PathBuf>> {
        let path = Self::path()?;
        if !path.try_exists()? {
            return Ok(Vec::new());
        }
        let db = Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        Self {
            db,
            lock_path: path.with_file_name("cleanup-lock.sqlite3"),
        }
        .exclusions()
    }

    fn path() -> Result<PathBuf> {
        let base = BaseDirs::new().ok_or("системный профиль недоступен")?;
        let root = if cfg!(target_os = "windows") {
            base.data_local_dir()
        } else {
            base.state_dir().unwrap_or(base.data_local_dir())
        };
        Ok(root.join("DiskReview").join("review.sqlite3"))
    }

    pub(crate) fn open_at(path: &Path) -> Result<Self> {
        let folder = path.parent().ok_or("папка настроек недоступна")?;
        fs::create_dir_all(folder)?;
        let db = Connection::open(path)?;
        db.busy_timeout(std::time::Duration::from_millis(150))?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS preferences (
                key TEXT PRIMARY KEY NOT NULL,
                value TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS exclusions (path TEXT PRIMARY KEY NOT NULL);
             CREATE TABLE IF NOT EXISTS cleanup_log (
               id INTEGER PRIMARY KEY, path TEXT NOT NULL, rule TEXT NOT NULL,
               started TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
               status TEXT NOT NULL DEFAULT 'pending', message TEXT NOT NULL DEFAULT ''
             );
             CREATE UNIQUE INDEX IF NOT EXISTS cleanup_pending
               ON cleanup_log(path) WHERE status IN ('pending', 'verify');",
        )?;
        Ok(Self {
            db,
            lock_path: path.with_file_name("cleanup-lock.sqlite3"),
        })
    }

    pub(crate) fn cleanup_lock(&self) -> Result<Connection> {
        // A separate connection keeps the interprocess lock while journal entries
        // are committed independently before and after each system action.
        let lock = Connection::open(&self.lock_path)?;
        lock.busy_timeout(std::time::Duration::from_millis(150))?;
        lock.execute_batch("BEGIN IMMEDIATE").map_err(|error| {
            format!("Не удалось заблокировать изменения очистки и исключений. {error}")
        })?;
        Ok(lock)
    }

    pub(crate) fn cleanup_intent(&mut self, candidate: &Candidate) -> Result<(i64, Vec<PathBuf>)> {
        let path = candidate
            .path
            .to_str()
            .ok_or("кодировка пути не поддерживается")?;
        let tx = self
            .db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let exclusions = {
            let mut stmt = tx.prepare("SELECT path FROM exclusions")?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(0).map(PathBuf::from))?;
            rows.collect::<std::result::Result<Vec<_>, _>>()?
        };
        let changed = tx.execute(
            "INSERT OR IGNORE INTO cleanup_log(path, rule) VALUES (?1, ?2)",
            [path, &candidate.rule],
        )?;
        if changed != 1 {
            return Err("Для этого пути есть операция, требующая проверки в журнале.".into());
        }
        let id = tx.last_insert_rowid();
        tx.commit()?;
        Ok((id, exclusions))
    }

    pub(crate) fn cleanup_finish(&self, id: i64, result: Outcome, message: &str) -> Result<()> {
        let changed = self.db.execute(
            "UPDATE cleanup_log SET status=?2, message=?3 WHERE id=?1 AND status='pending'",
            rusqlite::params![id, result.key(), message],
        )?;
        if changed != 1 {
            return Err("запись операции недоступна".into());
        }
        Ok(())
    }

    pub fn journal(&self) -> Result<Vec<JournalEntry>> {
        let mut stmt = self.db.prepare(
            "SELECT path, started, rule, status, message FROM cleanup_log
             ORDER BY (status IN ('pending', 'verify')) DESC, id DESC LIMIT 300",
        )?;
        let entries = stmt.query_map([], |row| {
            Ok(JournalEntry {
                path: row.get(0)?,
                when: row.get(1)?,
                rule: row.get(2)?,
                status: row.get(3)?,
                message: row.get(4)?,
            })
        })?;
        Ok(entries.collect::<std::result::Result<_, _>>()?)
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
            return Err("укажите абсолютный путь без переходов к родителю".into());
        }
        let path = path.to_str().ok_or("кодировка пути не поддерживается")?;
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
