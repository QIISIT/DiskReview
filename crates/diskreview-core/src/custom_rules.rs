use crate::{platform, scan};
use directories::BaseDirs;
use serde::{Deserialize, Serialize};
use std::io;
use std::path::{Path, PathBuf};

pub(crate) const LIMIT: usize = 24;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomRule {
    folder: PathBuf,
    masks: String,
}

impl CustomRule {
    pub fn new(folder: PathBuf, masks: &str) -> io::Result<Self> {
        let base = BaseDirs::new()
            .ok_or_else(|| io::Error::other(crate::i18n::text("Профиль недоступен.")))?;
        let home = base.home_dir();
        if !platform::contains(home, &folder) || scan::same_location(home, &folder) {
            return Err(io::Error::other(crate::i18n::text(
                "Выберите подпапку внутри домашнего профиля.",
            )));
        }
        let mut protected = platform::personal_directories();
        for name in [
            ".ssh",
            ".gnupg",
            ".pki",
            ".local/share/DiskReview",
            ".local/state/DiskReview",
        ] {
            protected.push(home.join(name));
        }
        protected.push(base.data_local_dir().join("DiskReview"));
        if let Some(state) = base.state_dir() {
            protected.push(state.join("DiskReview"));
        }
        if protected.iter().any(|path| overlap(path, &folder)) {
            return Err(io::Error::other(crate::i18n::text(
                "Папка пересекается с защищёнными данными.",
            )));
        }
        platform::checked_directory(&folder)?;
        if !platform::owned(&folder, &std::fs::symlink_metadata(&folder)?) {
            return Err(io::Error::other(crate::i18n::text(
                "Папка принадлежит другому пользователю.",
            )));
        }
        let masks: Vec<_> = masks.split(';').map(str::trim).collect();
        if masks.len() > 12 || !masks.iter().all(|mask| valid_mask(mask)) {
            return Err(io::Error::other(crate::i18n::text(
                "Введите до 12 конкретных масок имён через «;», например *.log;report-??.tmp.",
            )));
        }
        Ok(Self {
            folder,
            masks: masks.join(";"),
        })
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }
    pub fn masks(&self) -> &str {
        &self.masks
    }
}

pub(crate) fn overlap(a: &Path, b: &Path) -> bool {
    platform::contains(a, b) || platform::contains(b, a)
}

fn valid_mask(mask: &str) -> bool {
    !mask.is_empty()
        && mask.len() <= 100
        && mask != "*.*"
        && mask.chars().any(|ch| !matches!(ch, '*' | '?' | '.'))
        && !mask
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '/' | '\\' | ':' | '<' | '>' | '"' | '|'))
}

pub(crate) fn matches(mask: &str, name: &Path) -> bool {
    let Some(name) = name.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let name = if cfg!(windows) {
        name.to_lowercase()
    } else {
        name.to_owned()
    };
    let name: Vec<_> = name.chars().collect();
    mask.split(';').any(|pattern| {
        let pattern = if cfg!(windows) {
            pattern.to_lowercase()
        } else {
            pattern.to_owned()
        };
        glob(&pattern.chars().collect::<Vec<_>>(), &name)
    })
}

fn glob(pattern: &[char], name: &[char]) -> bool {
    let (mut p, mut n, mut last_star, mut consumed) = (0, 0, None, 0);
    while n < name.len() {
        match pattern.get(p) {
            Some('*') => {
                p += 1;
                last_star = Some(p);
                consumed = n;
            }
            Some(ch) if *ch == '?' || *ch == name[n] => {
                p += 1;
                n += 1;
            }
            _ => {
                let Some(after_star) = last_star else {
                    return false;
                };
                consumed += 1;
                n = consumed;
                p = after_star;
            }
        }
    }
    pattern[p..].iter().all(|&ch| ch == '*')
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn filename_masks_are_bounded_and_match_unicode_by_character() {
        assert!(matches("*.log;log-??.tmp", Path::new("test.log")));
        assert!(matches("log-??.tmp", Path::new("log-ёж.tmp")));
        assert!(!matches("log-?.tmp", Path::new("log-ёж.tmp")));
        assert!(!matches("*.log", Path::new("test.log.bak")));
        for invalid in ["", "*", "*.*", "../*.tmp", "foo\\bar", "x\ny", "??"] {
            assert!(!valid_mask(invalid), "{invalid:?}");
        }
    }
}
