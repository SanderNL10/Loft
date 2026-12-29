//! Files with the same content, found by size, then by a hash of both ends, then of everything.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use windows::Win32::Storage::FileSystem::{FILE_FLAG_OPEN_NO_RECALL, FILE_FLAG_OPEN_REPARSE_POINT};

use crate::index::{Index, NodeId, flags};
use crate::ops::{file_id, is_exact_name};

/// Bytes hashed at each end in the first round.
const END: u64 = 64 * 1024;
/// Reparse points and content that is not on this PC.
const SKIPPED_ATTRIBUTES: u32 = 0x400 | 0x1000 | 0x4_0000 | 0x40_0000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    pub size: u64,
    pub files: Vec<NodeId>,
}

#[derive(Debug)]
pub enum DupeEvent {
    /// In bytes of the files that had a size twin.
    Progress { done: u64, total: u64 },
    Done(Vec<Group>),
}

/// A running search. Dropping it stops it.
pub struct DupeScan {
    pub events: Receiver<DupeEvent>,
    cancel: Arc<AtomicBool>,
}

impl DupeScan {
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Drop for DupeScan {
    fn drop(&mut self) {
        self.cancel();
    }
}

pub fn start(index: Arc<Index>, min_size: u64) -> DupeScan {
    let (send, events) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let stop = cancel.clone();
    std::thread::spawn(move || {
        let mut progress = Progress { send, done: 0, total: 0, last: Instant::now() };
        if let Some(groups) = search(&index, min_size.max(1), &stop, &mut progress) {
            let _ = progress.send.send(DupeEvent::Done(groups));
        }
    });
    DupeScan { events, cancel }
}

struct Progress {
    send: Sender<DupeEvent>,
    done: u64,
    total: u64,
    last: Instant,
}

impl Progress {
    fn add(&mut self, bytes: u64) {
        self.done = self.done.saturating_add(bytes).min(self.total);
        if self.last.elapsed() >= Duration::from_millis(100) {
            self.last = Instant::now();
            let _ = self.send.send(DupeEvent::Progress { done: self.done, total: self.total });
        }
    }
}

/// Opens a file that is still the size the scan saw, without downloading anything.
fn open(path: &Path, size: u64) -> Option<File> {
    // Such a name would open a neighbour, and its content would be compared in its place.
    if !is_exact_name(path) {
        return None;
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags((FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_OPEN_NO_RECALL).0)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    (meta.file_attributes() & SKIPPED_ATTRIBUTES == 0 && meta.is_file() && meta.len() == size).then_some(file)
}

/// Feeds `length` bytes into the hash. A file that ends early is an error.
fn feed(
    file: &mut File,
    length: u64,
    hash: &mut blake3::Hasher,
    stop: &AtomicBool,
    mut read: impl FnMut(u64),
) -> io::Result<()> {
    let mut buffer = vec![0u8; 64 * 1024];
    let mut left = length;
    while left > 0 {
        if stop.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let want = left.min(buffer.len() as u64) as usize;
        file.read_exact(&mut buffer[..want])?;
        hash.update(&buffer[..want]);
        left -= want as u64;
        read(want as u64);
    }
    Ok(())
}

fn ends(file: &mut File, size: u64, stop: &AtomicBool) -> io::Result<blake3::Hash> {
    let mut hash = blake3::Hasher::new();
    feed(file, size.min(END), &mut hash, stop, |_| {})?;
    if size > END {
        let tail = (size - END).min(END);
        file.seek(SeekFrom::Start(size - tail))?;
        feed(file, tail, &mut hash, stop, |_| {})?;
    }
    Ok(hash.finalize())
}

/// Keeps only the sets that still have at least two files.
fn pairs<K>(sets: HashMap<K, Vec<NodeId>>) -> impl Iterator<Item = (K, Vec<NodeId>)> {
    sets.into_iter().filter(|(_, files)| files.len() > 1)
}

fn search(index: &Index, min_size: u64, stop: &AtomicBool, progress: &mut Progress) -> Option<Vec<Group>> {
    let skipped = flags::LINK | flags::CLOUD | flags::HARD_LINK;
    let mut sizes: HashMap<u64, Vec<NodeId>> = HashMap::new();
    for id in index.all_files() {
        if !index.has(id, skipped) && index.size(id) >= min_size {
            sizes.entry(index.size(id)).or_default().push(id);
        }
    }
    let sizes: Vec<_> = pairs(sizes).collect();
    progress.total = sizes.iter().fold(0, |sum, (size, files)| sum + size * files.len() as u64);

    let mut groups = Vec::new();
    let mut seen = HashSet::new();
    for (size, files) in sizes {
        let mut by_ends: HashMap<blake3::Hash, Vec<NodeId>> = HashMap::new();
        for id in files {
            if stop.load(Ordering::Relaxed) {
                return None;
            }
            let hashed = index.path(id).and_then(|path| {
                let mut file = open(&path, size)?;
                // Two names for one file are one file, not two copies.
                if !seen.insert(file_id(&file)?) {
                    return None;
                }
                ends(&mut file, size, stop).ok()
            });
            match hashed {
                Some(hash) => by_ends.entry(hash).or_default().push(id),
                None => progress.add(size),
            }
        }
        for (_, files) in pairs(by_ends) {
            // Small files were already read in full.
            if size <= 2 * END {
                progress.add(size * files.len() as u64);
                groups.push(Group { size, files });
                continue;
            }
            let mut by_content: HashMap<blake3::Hash, Vec<NodeId>> = HashMap::new();
            for id in files {
                let mut read = 0;
                let mut hash = blake3::Hasher::new();
                let whole = index.path(id).and_then(|path| open(&path, size)).and_then(|mut file| {
                    feed(&mut file, size, &mut hash, stop, |n| {
                        read += n;
                        progress.add(n);
                    })
                    .ok()
                });
                if stop.load(Ordering::Relaxed) {
                    return None;
                }
                progress.add(size - read);
                if whole.is_some() {
                    by_content.entry(hash.finalize()).or_default().push(id);
                }
            }
            groups.extend(pairs(by_content).map(|(_, files)| Group { size, files }));
        }
    }
    for group in &mut groups {
        group.files.sort_unstable();
    }
    // Most wasted space first.
    groups.sort_by_key(|g| (Reverse(g.size.saturating_mul(g.files.len() as u64 - 1)), g.files[0]));
    Some(groups)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::{IndexBuilder, Meta, ROOT};
    use crate::ops::testdir::TestDir;
    use std::fs;
    use std::sync::Arc;

    fn scan(dir: &TestDir, names: &[&str]) -> Arc<Index> {
        let mut builder = IndexBuilder::new(dir.0.clone());
        for name in names {
            let size = fs::metadata(dir.path(name)).unwrap().len();
            builder.add(ROOT, name.as_ref(), Meta { size, on_disk: size, ..Meta::default() });
        }
        Arc::new(builder.finish())
    }

    fn groups(index: &Arc<Index>, min: u64) -> Vec<Vec<String>> {
        let scan = start(index.clone(), min);
        let groups = scan.events.iter().find_map(|e| match e {
            DupeEvent::Done(groups) => Some(groups),
            DupeEvent::Progress { done, total } => {
                assert!(done <= total);
                None
            }
        });
        groups
            .unwrap()
            .iter()
            .map(|g| {
                let mut names: Vec<_> = g.files.iter().map(|&f| index.name(f)).collect();
                names.sort();
                names
            })
            .collect()
    }

    #[test]
    fn finds_equal_files_only() {
        let dir = TestDir::new();
        let big = vec![7u8; 1 << 20];
        let mut middle = big.clone();
        middle[1 << 19] = 8;
        dir.file("a", &big);
        dir.file("b", &big);
        dir.file("middle", &middle);
        dir.file("small1", b"same");
        dir.file("small2", b"same");
        dir.file("other", b"diff");
        dir.file("empty1", b"");
        dir.file("empty2", b"");
        let names = ["a", "b", "middle", "small1", "small2", "other", "empty1", "empty2"];
        let index = scan(&dir, &names);
        // Sorted by wasted space.
        assert_eq!(groups(&index, 0), [vec!["a", "b"], vec!["small1", "small2"]]);
        assert_eq!(groups(&index, 100), [vec!["a", "b"]]);
    }

    #[test]
    fn hard_links_and_changed_files_are_not_duplicates() {
        let dir = TestDir::new();
        dir.file("one", b"content");
        fs::hard_link(dir.path("one"), dir.path("two")).unwrap();
        dir.file("x", b"abc");
        dir.file("y", b"abc");
        let index = scan(&dir, &["one", "two", "x", "y"]);
        fs::write(dir.path("y"), b"abcd").unwrap();
        assert!(groups(&index, 0).is_empty());
    }

    #[test]
    fn cancel_stops_the_scan() {
        let dir = TestDir::new();
        dir.file("a", b"1");
        let scan = start(scan(&dir, &["a"]), 0);
        scan.cancel();
        // The channel closes once the worker has left.
        scan.events.iter().for_each(drop);
    }
}
