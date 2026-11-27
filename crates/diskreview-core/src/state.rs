use directories::BaseDirs;
use rusqlite::Connection;
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

pub struct State {
    db: Connection,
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
        let db = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        Self { db }.exclusions()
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

    fn open_at(path: &Path) -> Result<Self> {
        let folder = path.parent().ok_or("папка настроек недоступна")?;
        fs::create_dir_all(folder)?;
        let db = Connection::open(path)?;
        db.busy_timeout(std::time::Duration::from_millis(150))?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS preferences (
                key TEXT PRIMARY KEY NOT NULL,
                value TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS exclusions (path TEXT PRIMARY KEY NOT NULL);",
        )?;
        Ok(Self { db })
    }

    pub fn light(&self) -> Result<bool> {
        let value = self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM preferences WHERE key = 'theme' AND value = 'light')",
            [],
            |row| row.get(0),
        )?;
        Ok(value)
    }

    pub fn set_light(&self, light: bool) -> Result<()> {
        self.db.execute(
            "INSERT INTO preferences VALUES ('theme', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [if light { "light" } else { "dark" }],
        )?;
        Ok(())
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
        self.db
            .execute("INSERT OR IGNORE INTO exclusions VALUES (?1)", [path])?;
        Ok(())
    }

    pub fn remove_exclusion(&self, path: &str) -> Result<()> {
        self.db
            .execute("DELETE FROM exclusions WHERE path = ?1", [path])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
