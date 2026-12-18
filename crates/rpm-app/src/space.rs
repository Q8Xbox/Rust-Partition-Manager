//! Space analysis: which folders and files take the room on a drive. It reads names and sizes
//! only (from the directory listing itself, so one call per folder), never file contents, and
//! needs no administrator rights: folders the user may not open are counted and skipped.
//! Links and junctions are not followed, so nothing is counted twice through them.
//! The top-level folders are walked in parallel; small folders keep their total but not their
//! subfolders, which keeps memory low on drives with millions of files.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Folders smaller than this keep their size but not their subfolders.
const TINY: u64 = 8 * 1024 * 1024;
/// Subfolders kept per folder, largest first; the rest are summed.
const KEEP: usize = 200;
/// Largest files kept for the whole drive.
pub const LARGEST: usize = 30;

#[derive(Debug, Clone, Default)]
pub struct Node {
    pub name: String,
    /// Everything below, files and folders.
    pub size: u64,
    pub files: u64,
    /// Files directly in this folder.
    pub own: u64,
    pub own_files: u64,
    /// Subfolders, largest first.
    pub dirs: Vec<Node>,
    /// Subfolders not kept (too many, or this folder is small), summed.
    pub rest: u64,
    pub rest_count: u64,
}

#[derive(Debug, Default)]
pub struct Progress {
    pub files: AtomicU64,
    pub bytes: AtomicU64,
    pub denied: AtomicU64,
    pub cancel: AtomicBool,
}

#[derive(Debug, Clone, Default)]
pub struct Scan {
    pub path: PathBuf,
    pub root: Node,
    /// (size, full path), largest first.
    pub largest: Vec<(u64, PathBuf)>,
    pub denied: u64,
    pub cancelled: bool,
    pub seconds: f32,
}

#[derive(Default)]
struct Top(Vec<(u64, PathBuf)>);

impl Top {
    fn offer(&mut self, size: u64, path: impl FnOnce() -> PathBuf) {
        if self.0.len() < LARGEST {
            self.0.push((size, path()));
            self.0.sort_by_key(|x| std::cmp::Reverse(x.0));
        } else if size > self.0.last().map_or(0, |l| l.0) {
            self.0.pop();
            self.0.push((size, path()));
            self.0.sort_by_key(|x| std::cmp::Reverse(x.0));
        }
    }
}

fn finish(node: &mut Node) {
    node.dirs.sort_by_key(|d| std::cmp::Reverse(d.size));
    let drop_from = if node.size < TINY { 0 } else { KEEP.min(node.dirs.len()) };
    for d in node.dirs.drain(drop_from..) {
        node.rest += d.size;
        node.rest_count += 1;
    }
}

fn walk(path: &Path, name: String, p: &Progress, top: &mut Top) -> Node {
    let mut node = Node { name, ..Default::default() };
    if p.cancel.load(Ordering::Relaxed) {
        return node;
    }
    let Ok(rd) = std::fs::read_dir(path) else {
        p.denied.fetch_add(1, Ordering::Relaxed);
        return node;
    };
    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        // Symbolic links and junctions point elsewhere: counting them would count twice.
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() {
            let child = walk(&entry.path(), entry.file_name().to_string_lossy().into_owned(), p, top);
            node.size += child.size;
            node.files += child.files;
            node.dirs.push(child);
        } else {
            let len = entry.metadata().map_or(0, |m| m.len());
            node.size += len;
            node.own += len;
            node.files += 1;
            node.own_files += 1;
            p.files.fetch_add(1, Ordering::Relaxed);
            p.bytes.fetch_add(len, Ordering::Relaxed);
            top.offer(len, || entry.path());
        }
    }
    finish(&mut node);
    node
}

/// Walk `root` (like "D:\"). Blocking; call from a worker thread. `progress` can be read meanwhile
/// and its `cancel` flag stops the walk (what was read so far is returned).
pub fn scan(root: &Path, progress: &Progress) -> Scan {
    let started = std::time::Instant::now();
    let mut top = Top::default();
    let mut root_node = Node { name: root.display().to_string(), ..Default::default() };
    let mut subdirs: Vec<(PathBuf, String)> = Vec::new();
    match std::fs::read_dir(root) {
        Ok(rd) => {
            for entry in rd.flatten() {
                let Ok(ft) = entry.file_type() else { continue };
                if ft.is_symlink() {
                    continue;
                }
                if ft.is_dir() {
                    subdirs.push((entry.path(), entry.file_name().to_string_lossy().into_owned()));
                } else {
                    let len = entry.metadata().map_or(0, |m| m.len());
                    root_node.own += len;
                    root_node.own_files += 1;
                    progress.files.fetch_add(1, Ordering::Relaxed);
                    progress.bytes.fetch_add(len, Ordering::Relaxed);
                    top.offer(len, || entry.path());
                }
            }
        }
        Err(_) => {
            progress.denied.fetch_add(1, Ordering::Relaxed);
        }
    }
    // The top-level folders, shared out among a few threads (the disk is the limit, not the CPU).
    let queue = Mutex::new(subdirs.into_iter().enumerate().collect::<Vec<_>>());
    let results: Mutex<Vec<(usize, Node)>> = Mutex::new(Vec::new());
    let tops: Mutex<Vec<Top>> = Mutex::new(Vec::new());
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(2, 8);
    std::thread::scope(|s| {
        for _ in 0..threads {
            let _ = std::thread::Builder::new().stack_size(16 * 1024 * 1024).spawn_scoped(s, || {
                let mut local = Top::default();
                loop {
                    let next = queue.lock().ok().and_then(|mut q| q.pop());
                    let Some((i, (path, name))) = next else { break };
                    let node = walk(&path, name, progress, &mut local);
                    if let Ok(mut r) = results.lock() {
                        r.push((i, node));
                    }
                }
                if let Ok(mut t) = tops.lock() {
                    t.push(local);
                }
            });
        }
    });
    let mut nodes = results.into_inner().unwrap_or_default();
    nodes.sort_by_key(|(i, _)| *i);
    for (_, n) in nodes {
        root_node.size += n.size;
        root_node.files += n.files;
        root_node.dirs.push(n);
    }
    root_node.size += root_node.own;
    root_node.files += root_node.own_files;
    // The root keeps its subfolders whatever its size.
    root_node.dirs.sort_by_key(|d| std::cmp::Reverse(d.size));
    for t in tops.into_inner().unwrap_or_default() {
        for (size, path) in t.0 {
            top.offer(size, || path);
        }
    }
    Scan {
        path: root.to_path_buf(),
        root: root_node,
        largest: top.0,
        denied: progress.denied.load(Ordering::Relaxed),
        cancelled: progress.cancel.load(Ordering::Relaxed),
        seconds: started.elapsed().as_secs_f32(),
    }
}

impl Scan {
    /// The folder reached by following `trail` (indices into `dirs`) from the root.
    pub fn node(&self, trail: &[usize]) -> &Node {
        let mut n = &self.root;
        for &i in trail {
            match n.dirs.get(i) {
                Some(c) => n = c,
                None => break,
            }
        }
        n
    }

    /// Full path of the folder at `trail`.
    pub fn path_of(&self, trail: &[usize]) -> PathBuf {
        let mut p = self.path.clone();
        let mut n = &self.root;
        for &i in trail {
            match n.dirs.get(i) {
                Some(c) => {
                    p.push(&c.name);
                    n = c;
                }
                None => break,
            }
        }
        p
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_add_up_and_the_largest_files_are_found() {
        let base = std::env::temp_dir().join(format!("rpm-space-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("a/deep/er")).unwrap();
        std::fs::create_dir_all(base.join("b")).unwrap();
        std::fs::write(base.join("top.bin"), vec![0u8; 1000]).unwrap();
        std::fs::write(base.join("a/one.bin"), vec![0u8; 3000]).unwrap();
        std::fs::write(base.join("a/deep/er/two.bin"), vec![0u8; 5000]).unwrap();
        std::fs::write(base.join("b/three.bin"), vec![0u8; 2000]).unwrap();
        let p = Progress::default();
        let s = scan(&base, &p);
        assert_eq!(s.root.size, 11_000);
        assert_eq!(s.root.files, 4);
        assert_eq!(s.root.own, 1000);
        assert_eq!(p.files.load(Ordering::Relaxed), 4);
        assert_eq!(s.largest[0].0, 5000);
        assert!(s.largest[0].1.ends_with("two.bin"));
        // "a" (8000) comes before "b" (2000); small folders keep their totals
        assert_eq!(s.root.dirs[0].name, "a");
        assert_eq!(s.root.dirs[0].size, 8000);
        assert_eq!(s.path_of(&[0]), base.join("a"));
        assert_eq!(s.node(&[1]).size, 2000);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_cancelled_scan_returns_quickly() {
        let p = Progress::default();
        p.cancel.store(true, Ordering::Relaxed);
        let s = scan(&std::env::temp_dir(), &p);
        assert!(s.cancelled);
    }
}
