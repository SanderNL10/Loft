//! Recently Deleted: what this app removed, and whether the Recycle Bin can still give it back.

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::ops::{self, Binned};

const MOST_BYTES: u64 = 64 << 20;
/// The longest time that can be set, in hours.
const LONGEST: u32 = 24 * 365;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    pub size: u64,
    /// `None` when it was deleted for good.
    pub bin: Option<Binned>,
}

/// Everything that went in one go.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Batch {
    pub id: u64,
    /// Seconds since 1970.
    pub at: u64,
    pub name: String,
    /// The folder it was in.
    pub place: String,
    pub items: Vec<Item>,
}

impl Batch {
    pub fn new(name: String, place: String, items: Vec<Item>) -> Self {
        let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        Self { id: since.as_nanos() as u64, at: since.as_secs(), name, place, items }
    }

    pub fn size(&self) -> u64 {
        self.items.iter().fold(0, |sum, i| sum.saturating_add(i.size))
    }

    /// Whether any of it went to the Recycle Bin.
    pub fn recycled(&self) -> bool {
        self.items.iter().any(|i| i.bin.is_some())
    }

    /// How many items the Recycle Bin still holds. Touches the disk.
    pub fn in_bin(&self) -> usize {
        self.items.iter().filter(|i| i.bin.as_ref().is_some_and(ops::in_bin)).count()
    }

    /// Seconds until the history forgets this.
    pub fn left(&self, keep_hours: u32, now: u64) -> u64 {
        self.at.saturating_add(u64::from(keep_hours.clamp(1, LONGEST)) * 3600).saturating_sub(now)
    }
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

/// Drops what is older than `keep_hours`. A time in the future comes from a clock that was wrong, and starts again now.
pub fn prune(list: &mut Vec<Batch>, keep_hours: u32, now: u64) {
    for batch in list.iter_mut() {
        batch.at = batch.at.min(now);
    }
    list.retain(|b| b.left(keep_hours, now) > 0);
}

/// Puts back what the bin still holds, and says what came back and what did not.
/// `own` is for what this run of the app deleted itself.
pub fn restore(batch: &Batch, own: bool) -> (Vec<Binned>, Vec<String>) {
    let (mut done, mut failed) = (Vec::new(), Vec::new());
    for binned in batch.items.iter().filter_map(|i| i.bin.as_ref()) {
        match ops::restore(binned, own) {
            Ok(()) => done.push(binned.clone()),
            Err(why) => {
                let name = Path::new(&binned.original).file_name().unwrap_or(&binned.original);
                failed.push(format!("“{}” was not restored. {why}", name.to_string_lossy()));
            }
        }
    }
    (done, failed)
}

/// Takes restored items out of the history, and their entry once nothing is left of it.
pub fn forget(list: &mut Vec<Batch>, id: u64, done: &[Binned]) {
    if let Some(batch) = list.iter_mut().find(|b| b.id == id) {
        batch.items.retain(|i| !i.bin.as_ref().is_some_and(|b| done.contains(b)));
    }
    list.retain(|b| !b.items.is_empty());
}

fn file() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("APPDATA")?).join(r"Loft\deleted.json"))
}

/// Newest first. Missing or broken files give an empty list.
pub fn load() -> Vec<Batch> {
    file().map_or_else(Vec::new, |path| load_from(&path))
}

pub fn save(list: &[Batch]) -> io::Result<()> {
    save_to(&file().ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?, list)
}

fn load_from(path: &Path) -> Vec<Batch> {
    let mut text = Vec::new();
    let read = fs::File::open(path).and_then(|f| f.take(MOST_BYTES).read_to_end(&mut text));
    read.ok().and_then(|_| serde_json::from_slice(&text).ok()).unwrap_or_default()
}

fn save_to(path: &Path, list: &[Batch]) -> io::Result<()> {
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    let part = path.with_extension(format!("json.{}", std::process::id()));
    let written = fs::write(&part, serde_json::to_vec(list)?).and_then(|()| fs::rename(&part, path));
    if written.is_err() {
        let _ = fs::remove_file(&part);
    }
    written
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::testdir::TestDir;
    use crate::ops::{Expect, Removal, remove};

    fn batch(id: u64, at: u64) -> Batch {
        Batch { id, at, name: "a".into(), place: r"C:\t".into(), items: vec![Item { size: 5, bin: None }] }
    }

    #[test]
    fn entries_expire_after_the_chosen_time() {
        let now = 1_000_000;
        let day = 24 * 3600;
        let mut list = vec![batch(4, now + 500), batch(3, now), batch(2, now - day + 1), batch(1, now - day)];
        assert_eq!(list[2].left(24, now), 1);
        prune(&mut list, 24, now);
        assert_eq!(list.iter().map(|b| b.id).collect::<Vec<_>>(), [4, 3, 2]);
        assert_eq!(list[0].left(24, now), day);
        prune(&mut list, 24, now + 1);
        assert_eq!(list.len(), 2);
        prune(&mut list, 1, now + 3600);
        assert!(list.is_empty());
        // Values no one can pick must not empty the list or overflow.
        assert!(batch(1, now).left(0, now) > 0 && batch(1, u64::MAX).left(u32::MAX, now) > 0);
    }

    #[test]
    fn survives_a_restart() {
        use std::os::windows::ffi::OsStringExt;
        let dir = TestDir::new();
        let path = dir.path(r"new\deleted.json");
        let odd = std::ffi::OsString::from_wide(&[0x43, 0x3A, 0x5C, 0xD800]);
        let mut list = vec![batch(2, 20), batch(1, 10)];
        list[0].items[0].bin = Some(Binned { original: odd, stored: r"C:\x".into() });
        save_to(&path, &list).unwrap();
        assert_eq!(load_from(&path), list);
        for bad in ["", "{", "[1]", "{}"] {
            assert_eq!(load_from(&dir.file("bad.json", bad.as_bytes())), []);
        }
    }

    #[test]
    fn a_batch_comes_back_together() {
        let dir = TestDir::new();
        let items: Vec<Expect> = ["loft_test_1", "loft_test_2"]
            .map(|name| {
                let path = dir.file(name, b"12");
                let modified = std::os::windows::fs::MetadataExt::last_write_time(&fs::metadata(&path).unwrap());
                Expect { path, root: dir.0.clone(), is_dir: false, size: 2, modified: modified as i64 }
            })
            .into();
        let removed = remove(&items, Removal::Recycle, false, 0).unwrap();
        let items = removed.bin.into_iter().map(|bin| Item { size: 2, bin }).collect();
        let mut list = vec![Batch::new("2 items".into(), String::new(), items)];
        assert_eq!((list[0].in_bin(), list[0].size(), list[0].recycled()), (2, 4, true));
        // One place is taken, so that one stays in the history.
        dir.file("loft_test_2", b"new");
        let (done, failed) = restore(&list[0], false);
        assert_eq!((done.len(), failed.len()), (1, 1));
        assert!(failed[0].contains("loft_test_2"), "{failed:?}");
        let id = list[0].id;
        forget(&mut list, id, &done);
        assert_eq!((list[0].items.len(), list[0].in_bin()), (1, 1));
        fs::remove_file(dir.path("loft_test_2")).unwrap();
        let (done, failed) = restore(&list[0], false);
        assert_eq!(failed, [] as [String; 0]);
        forget(&mut list, id, &done);
        assert!(list.is_empty() && dir.path("loft_test_1").exists() && dir.path("loft_test_2").exists());
    }
}
