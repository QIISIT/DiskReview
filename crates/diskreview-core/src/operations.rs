use crate::platform::{self, Source};
use crate::scan::{self, Candidate};
use crate::state::State;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Moved,
    Skipped,
    Failed,
    Verify,
}

impl Outcome {
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::Moved => "moved",
            Self::Skipped => "skipped",
            Self::Failed => "failed",
            Self::Verify => "verify",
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
}

pub fn clean(
    items: &[Candidate],
    stop: &AtomicBool,
    progress: impl FnMut(usize, usize),
) -> Result<Batch, String> {
    let mut state = State::open().map_err(|error| error.to_string())?;
    let _lock = state.cleanup_lock().map_err(|error| error.to_string())?;
    let (sources, _) = platform::sources(true);
    Ok(execute(
        &mut state,
        items,
        &sources,
        stop,
        progress,
        crate::recycle::put,
    ))
}

pub fn open_trash() -> io::Result<()> {
    crate::recycle::open()
}

fn execute(
    state: &mut State,
    items: &[Candidate],
    sources: &[Source],
    stop: &AtomicBool,
    mut progress: impl FnMut(usize, usize),
    mut move_to_trash: impl FnMut(&Path) -> io::Result<()>,
) -> Batch {
    let mut batch = Batch::default();
    for (index, candidate) in items.iter().enumerate() {
        if stop.load(Ordering::Relaxed) {
            batch.stopped = true;
            break;
        }
        progress(index + 1, items.len());
        let item = process(state, candidate, sources, &mut move_to_trash);
        if item.outcome == Outcome::Moved {
            batch.moved_bytes = batch.moved_bytes.saturating_add(candidate.size);
        }
        batch.items.push(item);
    }
    batch
}

fn process(
    state: &mut State,
    candidate: &Candidate,
    sources: &[Source],
    move_to_trash: &mut impl FnMut(&Path) -> io::Result<()>,
) -> ItemResult {
    let result = |outcome, message| ItemResult {
        path: candidate.path.clone(),
        outcome,
        message,
    };
    let (id, mut exclusions) = match state.cleanup_intent(candidate) {
        Ok(value) => value,
        Err(error) => return result(Outcome::Skipped, error.to_string()),
    };
    exclusions.extend(platform::personal_directories());
    let (outcome, message) = match scan::recheck(candidate, sources, &exclusions) {
        Err(error) => (Outcome::Skipped, error.to_string()),
        Ok(()) => {
            let moved = move_to_trash(&candidate.path);
            match (moved, fs::symlink_metadata(&candidate.path)) {
                (Ok(()), Err(error))
                    if error.kind() == io::ErrorKind::NotFound && scan::same_parent(candidate) =>
                {
                    (Outcome::Moved, "Передано системной корзине.".into())
                }
                (Err(error), Ok(meta)) if same_entry(candidate, &meta) => {
                    (Outcome::Failed, format!("Файл остался на месте. {error}"))
                }
                (result, _) => (
                    Outcome::Verify,
                    format!(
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
            format!("Не удалось записать итог: {error}"),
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

    fn fixture() -> (tempfile::TempDir, State, Source, Candidate) {
        let dir = tempfile::tempdir().unwrap();
        let source = Source {
            root: dir.path().join("cache"),
            label: "Chromium",
            kind: SourceKind::Chromium,
        };
        fs::create_dir(&source.root).unwrap();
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
        let parent = platform::directory_identity(&source.root).unwrap();
        let row = scan::inspect(
            &path,
            &source,
            &parent,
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

    #[test]
    fn journal_commit_precedes_trash_and_survives_reopen() {
        let (dir, mut state, source, candidate) = fixture();
        let db = dir.path().join("state.sqlite3");
        let dest = dir.path().join("trash");
        let batch = execute(
            &mut state,
            std::slice::from_ref(&candidate),
            &[source],
            &AtomicBool::new(false),
            |_, _| {},
            |path| {
                let competing = State::open_at(&db).unwrap();
                assert_eq!(competing.journal().unwrap()[0].status, "pending");
                fs::rename(path, &dest)
            },
        );
        assert_eq!(batch.items[0].outcome, Outcome::Moved);
        assert_eq!(batch.moved_bytes, candidate.size());
        let after = State::open_at(&db).unwrap().journal().unwrap();
        assert_eq!(after[0].status, "moved");
        assert!(dest.exists());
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
                &AtomicBool::new(false),
                |_, _| {},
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
            &AtomicBool::new(false),
            |_, _| {},
            |_| Err(io::Error::other("корзина недоступна")),
        );
        assert_eq!(batch.items[0].outcome, Outcome::Failed);
        assert!(candidate.path.exists());
        state.cleanup_intent(&candidate).unwrap();
        drop(state);
        let mut state = State::open_at(&dir.path().join("state.sqlite3")).unwrap();
        assert_eq!(state.journal().unwrap()[0].status, "pending");
        let batch = execute(
            &mut state,
            &[candidate],
            &source,
            &AtomicBool::new(false),
            |_, _| {},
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
            &AtomicBool::new(true),
            |_, _| {},
            |_| panic!("cancelled batch"),
        );
        assert!(batch.stopped);
        assert!(batch.items.is_empty());
        assert!(state.journal().unwrap().is_empty());
        assert!(candidate.path.exists());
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
            &AtomicBool::new(false),
            |_, _| {},
            |_| panic!("root was replaced"),
        );
        assert_eq!(batch.items[0].outcome, Outcome::Skipped);
        assert!(candidate.path.exists());
    }
}
