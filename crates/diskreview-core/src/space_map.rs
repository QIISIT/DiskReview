//! Cancellable inspection and proportional layout of a local folder tree.

use crate::{operations, platform};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

const MAX_ENTRIES: usize = 100_000;
const MAX_DEPTH: usize = 64;
pub const MAX_TILES: usize = 50;
const MAX_REVIEW_FILES: usize = 500;

#[derive(Debug)]
pub struct Node {
    pub path: PathBuf,
    pub parent: Option<usize>,
    pub is_dir: bool,
    pub bytes: u64,
    pub children: Vec<usize>,
}

impl Node {
    pub fn name(&self) -> &std::ffi::OsStr {
        self.path.file_name().unwrap_or(self.path.as_os_str())
    }
}

pub struct Tree {
    nodes: Vec<Node>,
    pub stopped: bool,
    pub limited: bool,
    pub skipped: usize,
    pub entries: usize,
}

impl Tree {
    pub fn node(&self, id: usize) -> Option<&Node> {
        self.nodes.get(id)
    }

    pub fn tiles(&self, folder: usize) -> Vec<Tile> {
        let Some(node) = self.node(folder) else {
            return Vec::new();
        };
        let mut weights: Vec<_> = node
            .children
            .iter()
            .copied()
            .filter(|&id| self.nodes[id].bytes > 0)
            .map(|id| (Some(id), self.nodes[id].bytes))
            .collect();
        if weights.len() > MAX_TILES {
            let remainder = weights
                .drain(MAX_TILES - 1..)
                .fold(0u64, |sum, (_, bytes)| sum.saturating_add(bytes));
            weights.push((None, remainder));
        }
        let mut tiles = Vec::with_capacity(weights.len());
        layout(
            &weights,
            Rect {
                x: 0.0,
                y: 0.0,
                w: 1.0,
                h: 1.0,
            },
            &mut tiles,
        );
        tiles
    }
}

pub fn read(root: &Path, stop: &AtomicBool, mut progress: impl FnMut(usize)) -> io::Result<Tree> {
    platform::checked_directory(root)?;
    let volume = platform::directory_identity(root)?.volume;
    let mut tree = Tree {
        nodes: vec![Node {
            path: root.into(),
            parent: None,
            is_dir: true,
            bytes: 0,
            children: Vec::new(),
        }],
        stopped: false,
        limited: false,
        skipped: 0,
        entries: 0,
    };
    if stop.load(Relaxed) {
        tree.stopped = true;
        return Ok(tree);
    }
    let mut walk = Walk {
        stop,
        volume,
        progress: &mut progress,
        tree: &mut tree,
    };
    walk.directory(0, 0);
    tree.stopped = stop.load(Relaxed);
    Ok(tree)
}

struct Walk<'a, F> {
    stop: &'a AtomicBool,
    volume: u64,
    progress: &'a mut F,
    tree: &'a mut Tree,
}

impl<F: FnMut(usize)> Walk<'_, F> {
    fn directory(&mut self, parent: usize, depth: usize) {
        if depth >= MAX_DEPTH {
            self.tree.limited = true;
            return;
        }
        let path = &self.tree.nodes[parent].path;
        let files = platform::checked_directory(path)
            .and_then(|()| platform::directory_identity(path))
            .and_then(|id| {
                if id.volume != self.volume {
                    return Err(io::Error::other("Другой том"));
                }
                fs::read_dir(path)
            });
        let files = match files {
            Ok(files) => files,
            Err(_) => {
                self.tree.skipped += 1;
                return;
            }
        };
        let mut ids = Vec::new();
        let mut total = 0u64;
        for entry in files {
            if self.stop.load(Relaxed) {
                break;
            }
            if self.tree.entries == MAX_ENTRIES {
                self.tree.limited = true;
                break;
            }
            self.tree.entries += 1;
            if self.tree.entries.is_multiple_of(256) {
                (self.progress)(self.tree.entries);
            }
            let Ok(path) = entry.map(|entry| entry.path()) else {
                self.tree.skipped += 1;
                continue;
            };
            let Ok(meta) = fs::symlink_metadata(&path) else {
                self.tree.skipped += 1;
                continue;
            };
            if platform::special(&meta) || (!meta.is_file() && !meta.is_dir()) {
                self.tree.skipped += 1;
                continue;
            }
            let id = self.tree.nodes.len();
            let is_dir = meta.is_dir();
            self.tree.nodes.push(Node {
                path,
                parent: Some(parent),
                is_dir,
                bytes: if is_dir { 0 } else { meta.len() },
                children: Vec::new(),
            });
            if is_dir {
                self.directory(id, depth + 1);
            }
            ids.push(id);
            total = total.saturating_add(self.tree.nodes[id].bytes);
        }
        ids.sort_unstable_by(|&left, &right| {
            let left = &self.tree.nodes[left];
            let right = &self.tree.nodes[right];
            right
                .bytes
                .cmp(&left.bytes)
                .then_with(|| left.path.cmp(&right.path))
        });
        let node = &mut self.tree.nodes[parent];
        node.children = ids;
        node.bytes = total;
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

pub struct Tile {
    pub id: Option<usize>,
    pub bytes: u64,
    pub rect: Rect,
}

fn layout(weights: &[(Option<usize>, u64)], rect: Rect, tiles: &mut Vec<Tile>) {
    match weights {
        [] => return,
        [(id, bytes)] => {
            tiles.push(Tile {
                id: *id,
                bytes: *bytes,
                rect,
            });
            return;
        }
        _ => (),
    }
    let total: f64 = weights.iter().map(|(_, bytes)| *bytes as f64).sum();
    let mut sum = weights[0].1 as f64;
    let mut split = 1;
    while split + 1 < weights.len() && sum + (weights[split].1 as f64) / 2.0 < total / 2.0 {
        sum += weights[split].1 as f64;
        split += 1;
    }
    let fraction = sum / total;
    let (a, b) = if 1.6 * rect.w >= rect.h {
        let w = rect.w * fraction;
        (
            Rect { w, ..rect },
            Rect {
                x: rect.x + w,
                w: rect.w - w,
                ..rect
            },
        )
    } else {
        let h = rect.h * fraction;
        (
            Rect { h, ..rect },
            Rect {
                y: rect.y + h,
                h: rect.h - h,
                ..rect
            },
        )
    };
    layout(&weights[..split], a, tiles);
    layout(&weights[split..], b, tiles);
}

pub struct ReviewFile {
    pub path: PathBuf,
    file: operations::PersonalFile,
}

impl ReviewFile {
    pub fn bytes(&self) -> u64 {
        self.file.size()
    }

    pub fn is_personal(&self) -> bool {
        self.file.is_personal()
    }

    pub fn clean(self, stop: &AtomicBool) -> Result<operations::Batch, String> {
        operations::trash_personal_file(&self.file, stop)
    }
}

pub struct Review {
    pub files: Vec<ReviewFile>,
    pub limited: bool,
    pub skipped: usize,
}

pub fn review(tree: &Tree, id: usize, stop: &AtomicBool) -> Review {
    let mut report = Review {
        files: Vec::new(),
        limited: false,
        skipped: 0,
    };
    let Some(node) = tree.node(id) else {
        return report;
    };
    let paths: Box<dyn Iterator<Item = &Path>> = if node.is_dir {
        Box::new(
            node.children
                .iter()
                .map(|&id| &tree.nodes[id])
                .filter(|entry| !entry.is_dir)
                .map(|entry| entry.path.as_path()),
        )
    } else {
        Box::new(std::iter::once(node.path.as_path()))
    };
    for (index, path) in paths.enumerate() {
        if stop.load(Relaxed) {
            break;
        }
        if index == MAX_REVIEW_FILES {
            report.limited = true;
            break;
        }
        match operations::prepare_personal_file(path) {
            Ok(file) => report.files.push(ReviewFile {
                path: path.into(),
                file,
            }),
            Err(_) => report.skipped += 1,
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_sizes_include_descendants_and_stop_is_honored() {
        let root = tempfile::tempdir().unwrap();
        let child = root.path().join("child");
        fs::create_dir(&child).unwrap();
        fs::write(child.join("data"), [42; 100]).unwrap();
        fs::write(root.path().join("other"), [42; 20]).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&child, root.path().join("shortcut")).unwrap();

        let tree = read(root.path(), &AtomicBool::new(false), |_| {}).unwrap();
        assert_eq!(tree.node(0).unwrap().bytes, 120);
        assert_eq!(tree.node(0).unwrap().children.len(), 2);
        let child_id = tree.node(0).unwrap().children[0];
        assert_eq!(tree.node(child_id).unwrap().bytes, 100);
        assert_eq!(tree.node(child_id).unwrap().parent, Some(0));

        let stopped = read(root.path(), &AtomicBool::new(true), |_| {}).unwrap();
        assert!(stopped.stopped);
        assert_eq!(stopped.entries, 0);
    }

    #[test]
    fn tile_area_is_proportional_and_normalized() {
        let mut tiles = Vec::new();
        layout(
            &[(Some(0), 70), (Some(1), 20), (Some(2), 10)],
            Rect {
                x: 0.0,
                y: 0.0,
                w: 1.0,
                h: 1.0,
            },
            &mut tiles,
        );
        assert_eq!(tiles.len(), 3);
        for tile in tiles {
            assert!((tile.rect.w * tile.rect.h - tile.bytes as f64 / 100.0).abs() < 1e-10);
            assert!(tile.rect.x >= 0.0 && tile.rect.x + tile.rect.w <= 1.0 + 1e-10);
            assert!(tile.rect.y >= 0.0 && tile.rect.y + tile.rect.h <= 1.0 + 1e-10);
        }
    }
}
