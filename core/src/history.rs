//! Remembers how large the folders of a drive were, to tell what grew since an earlier scan.

use std::collections::HashMap;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::index::{Index, NodeId, ROOT, flags};
use crate::scan::root_of_volume;

const MB: u64 = 1 << 20;
/// Scans closer together than this count as one, so scanning twice in a row does not hide what grew.
const APART: u64 = 12 * 3600;
const MOST: usize = 4;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Grown {
    /// Windows FILETIME of the scan compared with.
    pub since: i64,
    /// Folders and how much larger they are, largest first.
    pub folders: Vec<(NodeId, u64)>,
}

/// The folders that matter, by path below the top of the drive.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Sizes {
    /// Seconds since 1970.
    taken: u64,
    /// The two kinds of scan see different folders, so they are never compared with each other.
    fast: bool,
    least: u64,
    folders: HashMap<String, u64>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Record {
    before: Option<Sizes>,
    last: Option<Sizes>,
}

/// Compares a fresh scan of a whole drive with an earlier one, and remembers it when `save` is set.
pub fn update(index: &Index, fast: bool, save: bool) -> Option<Grown> {
    let volume = root_of_volume(index.root_path())?;
    // Another disk can get the same letter.
    let place = format!("{}|{}|{fast}", volume.mount.to_string_lossy().to_lowercase(), volume.total);
    let name = blake3::hash(place.as_bytes()).to_hex();
    let file = PathBuf::from(std::env::var_os("APPDATA")?).join(r"Loft\sizes").join(format!("{}.json", &name[..16]));
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
    update_in(&file, index, fast, save, now)
}

fn update_in(file: &Path, index: &Index, fast: bool, save: bool, now: u64) -> Option<Grown> {
    let mut record = load(file);
    let sizes = Sizes::of(index, fast, now);
    let old_enough = |s: &Option<Sizes>| s.as_ref().is_some_and(|s| s.fast == fast && now.saturating_sub(s.taken) >= APART);
    if old_enough(&record.last) {
        record.before = record.last.take();
    }
    let grown = record.before.as_ref().filter(|s| s.fast == fast).map(|before| Grown {
        since: (before.taken as i64).saturating_add(11_644_473_600).saturating_mul(10_000_000),
        folders: grown(index, before),
    });
    if save {
        record.last = Some(sizes);
        // Losing this only means there is nothing to compare with next time.
        let _ = store(file, &record);
    }
    grown.filter(|g| !g.folders.is_empty())
}

fn load(file: &Path) -> Record {
    let mut text = Vec::new();
    let read = fs::File::open(file).and_then(|f| f.take(64 * MB).read_to_end(&mut text));
    read.ok().and_then(|_| serde_json::from_slice(&text).ok()).unwrap_or_default()
}

fn store(file: &Path, record: &Record) -> io::Result<()> {
    if let Some(folder) = file.parent() {
        fs::create_dir_all(folder)?;
    }
    let part = file.with_extension(format!("json.{}", std::process::id()));
    let written = fs::write(&part, serde_json::to_vec(record)?).and_then(|()| fs::rename(&part, file));
    if written.is_err() {
        let _ = fs::remove_file(&part);
    }
    written
}

/// Real folders with their own content, directly inside `id`.
fn folders(index: &Index, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
    let real = |id: &NodeId| index.is_folder(*id) && !index.has(*id, flags::LINK | flags::SYNTHETIC);
    index.children(id).iter().copied().filter(real)
}

impl Sizes {
    fn of(index: &Index, fast: bool, taken: u64) -> Self {
        // Small folders are left out, which keeps this a few hundred kilobytes for a full drive.
        let least = (index.on_disk(ROOT) / 50_000).max(16 * MB);
        let mut found = HashMap::new();
        let mut stack = vec![(ROOT, String::new())];
        while let Some((id, path)) = stack.pop() {
            for child in folders(index, id).filter(|&c| index.on_disk(c) >= least) {
                let path = format!("{path}\\{}", index.name(child));
                found.insert(path.clone(), index.on_disk(child));
                stack.push((child, path));
            }
        }
        Self { taken, fast, least, folders: found }
    }
}

/// The folders that explain best where the growth is: deep enough to be useful, few enough to read.
fn grown(index: &Index, before: &Sizes) -> Vec<(NodeId, u64)> {
    struct Entry {
        id: NodeId,
        path: String,
        more: u64,
        new: bool,
    }
    let least = (before.least.saturating_mul(3)).max(50 * MB);
    let inside = |id: NodeId, path: &str| -> Vec<Entry> {
        folders(index, id)
            .filter(|&c| index.on_disk(c) >= least)
            .filter_map(|id| {
                let path = format!("{path}\\{}", index.name(id));
                let old = before.folders.get(&path).copied();
                let more = index.on_disk(id).saturating_sub(old.unwrap_or(0));
                (more >= least).then_some(Entry { id, path, more, new: old.is_none() })
            })
            .collect()
    };
    let mut list = inside(ROOT, "");
    loop {
        list.sort_by_key(|e| std::cmp::Reverse(e.more));
        list.truncate(MOST);
        let opened = list.iter().enumerate().find_map(|(at, entry)| {
            // A new folder is the answer itself, whatever is in it.
            if entry.new {
                return None;
            }
            let inside = inside(entry.id, &entry.path);
            let sum = inside.iter().fold(0u64, |sum, e| sum.saturating_add(e.more));
            // Windows gives some files several names, so parts can seem to grow while the whole did not.
            let explains = sum >= entry.more / 10 * 7 && sum <= entry.more / 10 * 13;
            (!inside.is_empty() && list.len() - 1 + inside.len() <= MOST && explains).then_some((at, inside))
        });
        let Some((at, inside)) = opened else { break };
        list.splice(at..=at, inside);
    }
    list.into_iter().map(|e| (e.id, e.more)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::{IndexBuilder, Meta};
    use crate::ops::testdir::TestDir;

    const DAY: u64 = 24 * 3600;

    /// Builds a drive from paths and megabytes.
    fn drive(files: &[(&str, u64)]) -> Index {
        let mut builder = IndexBuilder::new(PathBuf::from(r"X:\"));
        let mut known: HashMap<String, NodeId> = HashMap::new();
        for (path, mb) in files {
            let (mut at, mut so_far) = (ROOT, String::new());
            for part in path.split('\\') {
                so_far = format!("{so_far}\\{part}");
                at = *known.entry(so_far.clone()).or_insert_with(|| {
                    builder.add(at, part.as_ref(), Meta { flags: flags::FOLDER, ..Meta::default() })
                });
            }
            builder.add(at, "file.bin".as_ref(), Meta { size: mb * MB, on_disk: mb * MB, ..Meta::default() });
        }
        builder.finish()
    }

    fn names(index: &Index, grown: Option<Grown>) -> Vec<(String, u64)> {
        let folders = grown.map(|g| g.folders).unwrap_or_default();
        folders.into_iter().map(|(id, more)| (index.path(id).unwrap().to_string_lossy()[3..].into(), more / MB)).collect()
    }

    #[test]
    fn finds_the_folder_that_grew() {
        let dir = TestDir::new();
        let file = dir.path("sizes.json");
        let old = drive(&[(r"Users\Me\Videos", 100), (r"Users\Me\Music", 300), (r"Windows\System32", 900)]);
        assert_eq!(update_in(&file, &old, false, true, DAY), None);
        let new = drive(&[
            (r"Users\Me\Videos", 5100),
            (r"Users\Me\Music", 300),
            (r"Windows\System32", 910),
            (r"Games\Big\Data\Paks", 2000),
        ]);
        let grown = update_in(&file, &new, false, true, 3 * DAY);
        assert_eq!(grown.as_ref().unwrap().since, (DAY as i64 + 11_644_473_600) * 10_000_000);
        // The new folder is named as a whole, the old one as deep as it goes.
        assert_eq!(names(&new, grown), [(r"Users\Me\Videos".into(), 5000), ("Games".into(), 2000)]);
    }

    #[test]
    fn a_second_scan_soon_after_shows_the_same() {
        let dir = TestDir::new();
        let file = dir.path("sizes.json");
        let (old, new) = (drive(&[("a", 100)]), drive(&[("a", 400)]));
        update_in(&file, &old, false, true, DAY);
        let first = update_in(&file, &new, false, true, 3 * DAY);
        assert_eq!(names(&new, first.clone()), [("a".into(), 300)]);
        assert_eq!(update_in(&file, &new, false, true, 3 * DAY + 60), first);
        // A day later the comparison moves on.
        assert_eq!(update_in(&file, &new, false, true, 4 * DAY), None);
    }

    #[test]
    fn shared_files_and_other_scans_do_not_count() {
        let dir = TestDir::new();
        let file = dir.path("sizes.json");
        update_in(&file, &drive(&[(r"Windows\WinSxS", 4000), (r"Windows\System32", 1000)]), false, true, DAY);
        // The same files counted under another name.
        let moved = drive(&[(r"Windows\WinSxS", 1000), (r"Windows\System32", 4100)]);
        let grown = update_in(&file, &moved, false, false, 3 * DAY);
        assert_eq!(names(&moved, grown), [("Windows".into(), 100)]);
        assert_eq!(update_in(&file, &moved, true, false, 3 * DAY), None);
    }

    #[test]
    fn broken_files_mean_nothing_to_compare() {
        let dir = TestDir::new();
        for bad in ["", "{", "[]", r#"{"before":3}"#, r#"{"before":{"taken":-1}}"#] {
            let file = dir.file("bad.json", bad.as_bytes());
            assert_eq!(update_in(&file, &drive(&[("a", 400)]), false, true, DAY), None, "{bad}");
            std::fs::remove_file(file).unwrap();
        }
    }

    #[test]
    fn never_lists_more_than_fits() {
        let dir = TestDir::new();
        let file = dir.path("sizes.json");
        let paths: Vec<String> = (0..20).map(|n| format!(r"deep\{n}")).collect();
        let of = |mb: u64| drive(&paths.iter().map(|p| (p.as_str(), mb)).collect::<Vec<_>>());
        update_in(&file, &of(60), false, true, DAY);
        let new = of(200);
        assert_eq!(names(&new, update_in(&file, &new, false, true, 3 * DAY)), [("deep".into(), 2800)]);
    }
}
