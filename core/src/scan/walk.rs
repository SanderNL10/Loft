//! The standard scan: ask Windows for every folder's listing, several folders at a time.

use std::collections::HashSet;
use std::ffi::{OsString, c_void};
use std::fs::{File, OpenOptions};
use std::hash::{BuildHasherDefault, Hasher};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{
    FileFullDirectoryInfo, FileIdExtdDirectoryInfo, FindClose, FindExInfoBasic, FindExSearchNameMatch,
    FindFirstFileExW, FindNextFileW,
    GetDiskFreeSpaceW, GetFileInformationByHandleEx, GetVolumeInformationByHandleW, WIN32_FIND_DATAW,
};
use windows::core::PCWSTR;

use super::{Control, Progress, ScanError, Volume, VolumeKind, volumes};
use crate::index::{IndexBuilder, Meta, NodeId, ROOT, encode_name, flags, is_one_name};

const DIRECTORY: u32 = 0x10;
const REPARSE_POINT: u32 = 0x400;
/// Recall on open and recall on data access: the content is not on this disk.
pub(crate) const CLOUD_ATTRIBUTES: u32 = 0x0004_0000 | 0x0040_0000;
const BACKUP_SEMANTICS: u32 = 0x0200_0000;
const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const FILE_LIST_DIRECTORY: u32 = 1;
const SUPPORTS_HARD_LINKS: u32 = 0x0040_0000;
const NO_TOP: u32 = u32::MAX;

/// Junctions, symbolic links and mount points stand for another place. Cloud and similar reparse points do not.
pub(crate) fn is_name_surrogate(tag: u32) -> bool {
    tag & 0x2000_0000 != 0
}

/// The `\\?\` form, which lifts the length limit and keeps names as they are.
pub(crate) fn verbatim_path(path: &Path) -> PathBuf {
    let wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    let slash = u16::from(b'\\');
    let (prefix, rest) = if wide.starts_with(&[slash, slash, u16::from(b'?'), slash])
        || wide.starts_with(&[slash, slash, u16::from(b'.'), slash])
    {
        ("", &wide[..])
    } else if wide.starts_with(&[slash, slash]) {
        (r"\\?\UNC\", &wide[2..])
    } else {
        (r"\\?\", &wide[..])
    };
    let joined: Vec<u16> = prefix.encode_utf16().chain(rest.iter().copied()).collect();
    OsString::from_wide(&joined).into()
}

struct Entry {
    /// Where the name lies in `Batch::names`.
    name: std::ops::Range<u32>,
    size: u64,
    on_disk: u64,
    modified: i64,
    attributes: u32,
    reparse_tag: u32,
    /// Zero when unknown.
    id: u128,
}

/// The listing of one folder. Every worker reuses one.
#[derive(Default)]
struct Batch {
    entries: Vec<Entry>,
    names: Vec<u8>,
}

struct Job {
    path: PathBuf,
    node: NodeId,
    /// Which first-level folder this is inside.
    top: u32,
}

#[derive(Default)]
struct Queue {
    jobs: Vec<Job>,
    busy: usize,
}

struct Tree {
    builder: IndexBuilder,
    top: Vec<(String, u64)>,
    seen: Seen,
}

/// File ids already counted. NTFS ids fit 64 bits, which halves the memory; ReFS ids may not.
#[derive(Default)]
struct Seen {
    short: HashSet<u64, BuildHasherDefault<IdHasher>>,
    long: HashSet<u128>,
}

impl Seen {
    /// False when the id was already there.
    fn insert(&mut self, id: u128) -> bool {
        match u64::try_from(id) {
            Ok(id) => self.short.insert(id),
            Err(_) => self.long.insert(id),
        }
    }
}

/// File ids are nearly unique numbers already, so one multiplication spreads them well enough.
#[derive(Default)]
struct IdHasher(u64);

impl Hasher for IdHasher {
    fn write(&mut self, bytes: &[u8]) {
        bytes.iter().for_each(|&b| self.write_u64(u64::from(b)));
    }

    fn write_u64(&mut self, id: u64) {
        // Folding the high half in keeps ids that only differ up there apart.
        let product = u128::from(self.0 ^ id) * 0x9E37_79B9_7F4A_7C15;
        self.0 = product as u64 ^ (product >> 64) as u64;
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

struct Shared<'a> {
    control: &'a Control,
    root: PathBuf,
    cluster: u64,
    /// One queue that idle threads take from, so work spreads by itself.
    queue: Mutex<Queue>,
    wake: Condvar,
    tree: Mutex<Tree>,
    files: AtomicU64,
    folders: AtomicU64,
    bytes: AtomicU64,
    denied: AtomicU32,
    disconnected: AtomicBool,
    hard_links: bool,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn scan(
    root: &Path,
    volume: Option<&Volume>,
    control: &Control,
) -> Result<(IndexBuilder, u32), ScanError> {
    let long_root = verbatim_path(root);
    let handle = open_directory(&long_root, 0).map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => ScanError::NotFound,
        io::ErrorKind::PermissionDenied => ScanError::Other("Access to this folder is denied.".into()),
        _ => ScanError::Other(format!("This folder could not be read: {e}")),
    })?;
    let (kind, mount) = match volume {
        Some(v) => (v.kind, v.mount.clone()),
        None => kind_of(root),
    };
    let threads = match kind {
        VolumeKind::Network | VolumeKind::Removable | VolumeKind::Optical => 4,
        _ if volumes::has_seek_penalty(&mount) => 2,
        _ => std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(4, 12),
    };
    let shared = Shared {
        control,
        // Counting links would mean opening every file, so a repeated file id marks the extra name instead.
        hard_links: kind != VolumeKind::Network && supports_hard_links(&handle),
        cluster: cluster_size(&mount),
        root: long_root.clone(),
        queue: Mutex::new(Queue { jobs: vec![Job { path: long_root, node: ROOT, top: NO_TOP }], busy: 0 }),
        wake: Condvar::new(),
        tree: Mutex::new(Tree {
            builder: IndexBuilder::new(root.to_path_buf()),
            top: Vec::new(),
            seen: Seen::default(),
        }),
        files: AtomicU64::new(0),
        folders: AtomicU64::new(0),
        bytes: AtomicU64::new(0),
        denied: AtomicU32::new(0),
        disconnected: AtomicBool::new(false),
    };
    drop(handle);
    let used = volume.map(|v| v.total.saturating_sub(v.free));

    std::thread::scope(|scope| {
        let (alive, done) = mpsc::channel::<()>();
        for _ in 0..threads {
            let (shared, alive) = (&shared, alive.clone());
            scope.spawn(move || {
                let _alive = alive;
                work(shared);
            });
        }
        drop(alive);
        let mut last = Instant::now();
        // The channel closes when the last worker is gone.
        while done.recv_timeout(Duration::from_millis(20)) == Err(RecvTimeoutError::Timeout) {
            if control.cancelled() {
                shared.wake.notify_all();
            } else if last.elapsed() >= Duration::from_millis(100) {
                last = Instant::now();
                control.progress(progress(&shared, used));
            }
        }
    });

    if control.cancelled() {
        return Err(ScanError::Cancelled);
    }
    if shared.disconnected.load(Ordering::Relaxed) || open_directory(&shared.root, 0).is_err() {
        return Err(ScanError::Disconnected);
    }
    control.progress(progress(&shared, used));
    let denied = shared.denied.load(Ordering::Relaxed);
    Ok((shared.tree.into_inner().unwrap_or_else(PoisonError::into_inner).builder, denied))
}

fn progress(shared: &Shared, used: Option<u64>) -> Progress {
    let bytes = shared.bytes.load(Ordering::Relaxed);
    let mut top = lock(&shared.tree).top.clone();
    top.sort_by(|a, b| b.1.cmp(&a.1));
    top.truncate(200);
    Progress {
        files: shared.files.load(Ordering::Relaxed),
        folders: shared.folders.load(Ordering::Relaxed),
        bytes,
        fraction: used.filter(|&u| u > 0).map(|u| (bytes as f64 / u as f64).min(0.99) as f32),
        top,
    }
}

fn work(shared: &Shared) {
    // u64 keeps the records aligned.
    let mut buffer = vec![0u64; 8 * 1024];
    let mut batch = Batch::default();
    loop {
        let job = {
            let mut queue = lock(&shared.queue);
            loop {
                if shared.control.cancelled() || shared.disconnected.load(Ordering::Relaxed) {
                    return;
                }
                if let Some(job) = queue.jobs.pop() {
                    queue.busy += 1;
                    break job;
                }
                if queue.busy == 0 {
                    return;
                }
                queue = shared
                    .wake
                    .wait_timeout(queue, Duration::from_millis(20))
                    .unwrap_or_else(PoisonError::into_inner)
                    .0;
            }
        };
        let found = folder(shared, &job, &mut buffer, &mut batch);
        let mut queue = lock(&shared.queue);
        queue.busy -= 1;
        let news = !found.is_empty() || queue.busy == 0;
        queue.jobs.extend(found);
        drop(queue);
        if news {
            shared.wake.notify_all();
        }
    }
}

/// Reads one folder, adds its entries and returns the folders still to read.
fn folder(shared: &Shared, job: &Job, buffer: &mut [u64], batch: &mut Batch) -> Vec<Job> {
    batch.clear();
    let flags_to_open = if job.node == ROOT { 0 } else { OPEN_REPARSE_POINT };
    let read = open_directory(&job.path, flags_to_open)
        .and_then(|handle| list(shared, &handle, &job.path, buffer, batch));
    if let Err(error) = read {
        // A vanished folder is normal. A vanished root means the drive is gone.
        if open_directory(&shared.root, 0).is_err() {
            shared.disconnected.store(true, Ordering::Relaxed);
        } else if error.kind() != io::ErrorKind::NotFound {
            shared.denied.fetch_add(1, Ordering::Relaxed);
            lock(&shared.tree).builder.add_flags(job.node, flags::DENIED);
        }
    }

    let mut found = Vec::new();
    let (mut files, mut folders, mut bytes) = (0, 0, 0u64);
    let mut tree = lock(&shared.tree);
    for entry in batch.entries.drain(..) {
        let link = entry.attributes & REPARSE_POINT != 0 && is_name_surrogate(entry.reparse_tag);
        let directory = entry.attributes & DIRECTORY != 0;
        let mut meta = Meta { size: entry.size, on_disk: entry.on_disk, modified: entry.modified, flags: 0 };
        if directory {
            meta.flags |= flags::FOLDER;
            meta.size = 0;
        }
        if entry.attributes & CLOUD_ATTRIBUTES != 0 {
            meta.flags |= flags::CLOUD;
            meta.on_disk = 0;
        }
        if link {
            meta = Meta { size: 0, on_disk: 0, flags: meta.flags | flags::LINK, ..meta };
        } else if !directory && shared.hard_links && entry.id != 0 && entry.id != u128::MAX && !tree.seen.insert(entry.id)
        {
            meta = Meta { size: 0, on_disk: 0, flags: meta.flags | flags::HARD_LINK, ..meta };
        }
        let node = tree.builder.add_encoded(job.node, &batch.names[entry.name.start as usize..entry.name.end as usize], meta);
        let top = if job.top != NO_TOP {
            job.top
        } else if directory && !link {
            let name = tree.builder.name(node);
            tree.top.push((name, 0));
            (tree.top.len() - 1) as u32
        } else {
            NO_TOP
        };
        if let Some(total) = tree.top.get_mut(top as usize) {
            total.1 = total.1.saturating_add(meta.on_disk);
        }
        bytes = bytes.saturating_add(meta.on_disk);
        if directory {
            folders += 1;
            let name = tree.builder.os_name(node);
            if !is_one_name(name) {
                tree.builder.add_flags(node, flags::DENIED);
            } else if !link {
                found.push(Job { path: job.path.join(name), node, top });
            }
        } else {
            files += 1;
        }
    }
    drop(tree);
    shared.files.fetch_add(files, Ordering::Relaxed);
    shared.folders.fetch_add(folders, Ordering::Relaxed);
    shared.bytes.fetch_add(bytes, Ordering::Relaxed);
    found
}

fn open_directory(path: &Path, extra: u32) -> io::Result<File> {
    OpenOptions::new().access_mode(FILE_LIST_DIRECTORY).custom_flags(BACKUP_SEMANTICS | extra).open(path)
}

/// The listing shapes Windows offers, best first. Not `FileIdBothDirectoryInfo`: it also collects
/// short names, which made NTFS ten times slower.
#[derive(Clone, Copy)]
enum Listing {
    /// Carries file ids.
    Ids,
    /// For file systems and servers without ids.
    Plain,
}

fn list(shared: &Shared, handle: &File, path: &Path, buffer: &mut [u64], out: &mut Batch) -> io::Result<()> {
    let mut listing = Listing::Ids;
    loop {
        if shared.control.cancelled() {
            return Ok(());
        }
        let class = match listing {
            Listing::Ids => FileIdExtdDirectoryInfo,
            Listing::Plain => FileFullDirectoryInfo,
        };
        // SAFETY: the buffer is writable for exactly the length given.
        let read = unsafe {
            GetFileInformationByHandleEx(
                HANDLE(handle.as_raw_handle()),
                class,
                buffer.as_mut_ptr().cast::<c_void>(),
                (buffer.len() * 8) as u32,
            )
        };
        if read.is_err() {
            let error = io::Error::last_os_error();
            match error.raw_os_error() {
                // No more files. FAT reports an empty root as "file not found".
                Some(18) => return Ok(()),
                Some(2) if out.entries.is_empty() => return Ok(()),
                // Invalid function, not supported, bad parameter or level: ask an older way.
                Some(1 | 50 | 87 | 124) if out.entries.is_empty() => match listing {
                    Listing::Ids => listing = Listing::Plain,
                    Listing::Plain => return list_old(shared, path, out),
                },
                _ => return Err(error),
            }
            continue;
        }
        // SAFETY: any u64 buffer is a valid byte buffer.
        let bytes = unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), buffer.len() * 8) };
        parse_listing(bytes, listing, out);
    }
}

/// Walks `FILE_ID_EXTD_DIR_INFO` or `FILE_FULL_DIR_INFO` records, stopping at anything that does not fit.
fn parse_listing(buffer: &[u8], listing: Listing, out: &mut Batch) {
    let name_at = match listing {
        Listing::Ids => 88,
        Listing::Plain => 68,
    };
    let mut at = 0;
    while let Some(record) = buffer.get(at..).filter(|r| r.len() >= name_at) {
        let u32_at = |o: usize| u32::from_le_bytes([record[o], record[o + 1], record[o + 2], record[o + 3]]);
        let u64_at = |o: usize| u64::from(u32_at(o)) | u64::from(u32_at(o + 4)) << 32;
        let Some(name) = record.get(name_at..name_at.saturating_add(u32_at(60) as usize)) else { return };
        if name != [b'.', 0] && name != [b'.', 0, b'.', 0] {
            let attributes = u32_at(56);
            let (tag_at, id) = match listing {
                Listing::Ids => (68, u128::from(u64_at(72)) | u128::from(u64_at(80)) << 64),
                // The extended attribute size field carries the tag for reparse points.
                Listing::Plain => (64, 0),
            };
            let wide = name.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]]));
            out.push(wide, Entry {
                name: 0..0,
                modified: u64_at(24) as i64,
                size: u64_at(40),
                on_disk: u64_at(48),
                attributes,
                reparse_tag: if attributes & REPARSE_POINT != 0 { u32_at(tag_at) } else { 0 },
                id,
            });
        }
        match u32_at(0) as usize {
            0 => return,
            next => at = at.saturating_add(next),
        }
    }
}

/// For file systems without the listing above: no file ids, and no size on disk.
fn list_old(shared: &Shared, path: &Path, out: &mut Batch) -> io::Result<()> {
    let pattern: Vec<u16> = path.join("*").as_os_str().encode_wide().chain([0]).collect();
    let mut data = WIN32_FIND_DATAW::default();
    // SAFETY: NUL terminated pattern, and `data` is the structure this info level fills.
    let find = unsafe {
        FindFirstFileExW(
            PCWSTR(pattern.as_ptr()),
            FindExInfoBasic,
            std::ptr::from_mut(&mut data).cast(),
            FindExSearchNameMatch,
            None,
            Default::default(),
        )
    };
    let find = match find {
        Ok(find) => find,
        Err(_) => {
            let error = io::Error::last_os_error();
            return if error.raw_os_error() == Some(2) { Ok(()) } else { Err(error) };
        }
    };
    let result = loop {
        let length = data.cFileName.iter().position(|&c| c == 0).unwrap_or(data.cFileName.len());
        let name = &data.cFileName[..length];
        let dot = u16::from(b'.');
        if name != [dot] && name != [dot, dot] {
            let size = u64::from(data.nFileSizeHigh) << 32 | u64::from(data.nFileSizeLow);
            let time = data.ftLastWriteTime;
            out.push(name.iter().copied(), Entry {
                name: 0..0,
                size,
                on_disk: size.checked_next_multiple_of(shared.cluster).unwrap_or(size),
                modified: (u64::from(time.dwHighDateTime) << 32 | u64::from(time.dwLowDateTime)) as i64,
                attributes: data.dwFileAttributes,
                reparse_tag: if data.dwFileAttributes & REPARSE_POINT != 0 { data.dwReserved0 } else { 0 },
                id: 0,
            });
        }
        // SAFETY: a live find handle and the same structure as above.
        if shared.control.cancelled() || unsafe { FindNextFileW(find, &mut data) }.is_err() {
            let error = io::Error::last_os_error();
            break if shared.control.cancelled() || error.raw_os_error() == Some(18) { Ok(()) } else { Err(error) };
        }
    };
    // SAFETY: the handle from above, closed once.
    let _ = unsafe { FindClose(find) };
    result
}

impl Batch {
    /// Empties it, and gives back what one huge folder needed.
    fn clear(&mut self) {
        self.entries.clear();
        self.entries.shrink_to(1024);
        self.names.clear();
        self.names.shrink_to(64 * 1024);
    }

    fn push(&mut self, wide: impl Iterator<Item = u16> + Clone, mut entry: Entry) {
        let start = self.names.len() as u32;
        encode_name(wide, &mut self.names);
        entry.name = start..self.names.len() as u32;
        self.entries.push(entry);
    }
}

/// Drive type and mount point for a folder that is not the top of a volume.
fn kind_of(root: &Path) -> (VolumeKind, PathBuf) {
    let mut mount = root;
    while let Some(parent) = mount.parent() {
        mount = parent;
    }
    let text = mount.as_os_str().to_string_lossy();
    let kind = if text.starts_with(r"\\") && !text.starts_with(r"\\?\") {
        VolumeKind::Network
    } else {
        volumes::drive_kind(mount)
    };
    (kind, mount.to_path_buf())
}

fn supports_hard_links(handle: &File) -> bool {
    let mut features = 0;
    // SAFETY: an open handle and one writable u32.
    let asked = unsafe {
        GetVolumeInformationByHandleW(HANDLE(handle.as_raw_handle()), None, None, None, Some(&mut features), None)
    };
    asked.is_ok() && features & SUPPORTS_HARD_LINKS != 0
}

fn cluster_size(mount: &Path) -> u64 {
    let path: Vec<u16> = mount.as_os_str().encode_wide().chain([0]).collect();
    let (mut sectors, mut bytes) = (0u32, 0u32);
    // SAFETY: NUL terminated path and two writable u32.
    let asked =
        unsafe { GetDiskFreeSpaceW(PCWSTR(path.as_ptr()), Some(&mut sectors), Some(&mut bytes), None, None) };
    let cluster = u64::from(sectors) * u64::from(bytes);
    if asked.is_ok() && cluster > 0 { cluster } else { 4096 }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::super::{Event, ScanError, start};
    use super::*;

    /// A folder of its own, removed again afterwards.
    pub(crate) struct TempDir(pub PathBuf);

    impl TempDir {
        pub(crate) fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("loft-{name}-{}", std::process::id()));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(verbatim_path(&self.0));
        }
    }

    #[test]
    fn verbatim_forms() {
        let long = |p: &str| verbatim_path(Path::new(p)).to_string_lossy().into_owned();
        assert_eq!(long(r"C:\a"), r"\\?\C:\a");
        assert_eq!(long(r"\\server\share\a"), r"\\?\UNC\server\share\a");
        assert_eq!(long(r"\\?\C:\a"), r"\\?\C:\a");
    }

    #[test]
    fn broken_listings_stop() {
        let mut record = vec![0u8; 120];
        record[60..64].copy_from_slice(&2u32.to_le_bytes());
        record[0..4].copy_from_slice(&u32::MAX.to_le_bytes());
        let mut out = Batch::default();
        parse_listing(&record, Listing::Ids, &mut out);
        assert_eq!(out.entries.len(), 1);
        record[60..64].copy_from_slice(&u32::MAX.to_le_bytes());
        out = Batch::default();
        parse_listing(&record, Listing::Ids, &mut out);
        parse_listing(&record[..50], Listing::Ids, &mut out);
        assert!(out.entries.is_empty());
    }

    #[test]
    fn cancel_stops_quickly() {
        let temp = TempDir::new("cancel");
        for a in 0..100 {
            for b in 0..20 {
                let dir = temp.0.join(format!("{a}")).join(format!("{b}"));
                std::fs::create_dir_all(&dir).unwrap();
                std::fs::write(dir.join("f"), b"x").unwrap();
            }
        }
        let scan = start(temp.0.clone(), false);
        std::thread::sleep(Duration::from_millis(5));
        let cancelled = Instant::now();
        scan.cancel();
        loop {
            if let Event::Done(result) = scan.events.recv_timeout(Duration::from_secs(10)).unwrap() {
                assert!(cancelled.elapsed() < Duration::from_millis(200), "{:?}", cancelled.elapsed());
                // A very fast machine may have finished already.
                assert!(matches!(result, Err(ScanError::Cancelled) | Ok(_)));
                break;
            }
        }
    }

    #[test]
    fn links_streams_and_times() {
        use std::os::windows::fs::MetadataExt;
        let temp = TempDir::new("links");
        let root = &temp.0;
        std::fs::create_dir(root.join("target")).unwrap();
        std::fs::write(root.join("target").join("inside"), b"1234567").unwrap();
        std::fs::write(root.join("page.htm"), b"hello").unwrap();
        std::fs::write(root.join("page.htm:Zone.Identifier"), vec![b'z'; 5000]).unwrap();
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(root.join("junction"))
            .arg(root.join("target"))
            .output()
            .unwrap();
        assert!(made.status.success());
        // Symbolic links need developer mode, so they are only checked where they can be made.
        let dir_link = std::os::windows::fs::symlink_dir(root.join("target"), root.join("dirlink")).is_ok();
        let file_link = std::os::windows::fs::symlink_file(root.join("page.htm"), root.join("filelink")).is_ok();

        let scan = start(root.clone(), false);
        let index = loop {
            if let Event::Done(result) = scan.events.recv_timeout(Duration::from_secs(60)).unwrap() {
                break result.unwrap().index;
            }
        };
        let find = |name: &str| {
            index.children(ROOT).iter().copied().find(|&c| index.name(c) == name).unwrap()
        };
        let page = find("page.htm");
        let live = std::fs::metadata(root.join("page.htm")).unwrap();
        assert_eq!(index.size(page), live.len());
        assert_eq!(index.modified(page), live.last_write_time() as i64);
        let mut folder_links = vec!["junction"];
        folder_links.extend(dir_link.then_some("dirlink"));
        for name in folder_links {
            let link = find(name);
            assert!(index.has(link, flags::FOLDER) && index.has(link, flags::LINK), "{name}");
            assert!(index.children(link).is_empty());
            assert_eq!((index.size(link), index.on_disk(link)), (0, 0));
        }
        if file_link {
            let link = find("filelink");
            assert!(index.has(link, flags::LINK) && !index.has(link, flags::FOLDER));
            assert_eq!((index.size(link), index.on_disk(link)), (0, 0));
        }
        println!("symbolic links checked: folder {dir_link}, file {file_link}");
        assert_eq!(index.size(ROOT), 12);
    }

    /// Relative path to (is folder, size), read the plain way.
    fn reference(root: &Path, at: &Path, out: &mut std::collections::BTreeMap<PathBuf, (bool, u64)>) {
        let Ok(entries) = std::fs::read_dir(at) else { return };
        for entry in entries.flatten() {
            let meta = entry.metadata().unwrap();
            let path = entry.path();
            let directory = entry.file_type().unwrap().is_dir();
            let size = if meta.is_file() { meta.len() } else { 0 };
            out.insert(path.strip_prefix(root).unwrap().to_path_buf(), (directory, size));
            if directory {
                reference(root, &path, out);
            }
        }
    }

    #[test]
    #[ignore = "needs the F:, G: and H: test disks"]
    fn live_disks_match() {
        use std::os::windows::fs::MetadataExt;
        for root in [r"F:\", r"G:\", r"H:\"] {
            let scan = start(PathBuf::from(root), false);
            let index = loop {
                if let Event::Done(result) = scan.events.recv_timeout(Duration::from_secs(60)).unwrap() {
                    break result.unwrap().index;
                }
            };
            let mut expected = std::collections::BTreeMap::new();
            reference(Path::new(root), Path::new(root), &mut expected);
            let mut seen = 0;
            let mut stack = vec![ROOT];
            while let Some(id) = stack.pop() {
                stack.extend_from_slice(index.children(id));
                if id == ROOT || index.has(id, flags::SYNTHETIC) {
                    continue;
                }
                let path = index.path(id).unwrap();
                let relative = path.strip_prefix(root).unwrap();
                let &(directory, size) = expected.get(relative).unwrap_or_else(|| panic!("extra {relative:?}"));
                // A junction is a folder here and a link to std.
                let folder = index.is_folder(id) && !index.has(id, flags::LINK);
                assert_eq!(folder, directory, "{relative:?}");
                if !folder && !index.has(id, flags::HARD_LINK | flags::LINK) {
                    assert_eq!(index.size(id), size, "{relative:?}");
                }
                if !index.has(id, flags::HARD_LINK) {
                    let live = std::fs::symlink_metadata(&path).unwrap();
                    assert_eq!(index.modified(id), live.last_write_time() as i64, "{relative:?}");
                }
                seen += 1;
            }
            assert_eq!(seen, expected.len(), "{root}");
            println!("{root} {seen} entries agree");
        }
    }
}
