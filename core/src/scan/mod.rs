//! Finding volumes and turning a folder or drive into an `Index`.

mod ntfs;
mod volumes;
mod walk;

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use crate::index::{Index, IndexBuilder, Meta, ROOT, flags};

pub use ntfs::scan_mft_file;
pub(crate) use volumes::root_of_volume;
pub use volumes::{Volume, VolumeKind, is_elevated, letters, volumes};

pub enum Event {
    Progress(Progress),
    Done(Result<ScanResult, ScanError>),
}

#[derive(Clone, Debug, Default)]
pub struct Progress {
    pub files: u64,
    pub folders: u64,
    pub bytes: u64,
    pub fraction: Option<f32>,
    /// First-level folders with their size so far, largest first. Empty during a fast scan.
    pub top: Vec<(String, u64)>,
}

pub struct ScanResult {
    pub index: Index,
    pub fast: bool,
    pub note: Option<String>,
    pub elapsed: Duration,
    pub denied: u32,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ScanError {
    Cancelled,
    NotFound,
    Disconnected,
    Other(String),
}

impl fmt::Display for ScanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Cancelled => "The scan was cancelled.",
            Self::NotFound => "This folder or drive was not found.",
            Self::Disconnected => "The drive was disconnected during the scan.",
            Self::Other(text) => text,
        })
    }
}

impl std::error::Error for ScanError {}

pub struct Scan {
    pub events: Receiver<Event>,
    cancel: Arc<AtomicBool>,
}

impl Scan {
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Drop for Scan {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// What a running scan reports to and listens to.
pub(crate) struct Control {
    cancel: Arc<AtomicBool>,
    events: Sender<Event>,
}

impl Control {
    pub(crate) fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    pub(crate) fn progress(&self, progress: Progress) {
        // A closed channel only means nobody is listening any more.
        let _ = self.events.send(Event::Progress(progress));
    }
}

pub fn start(root: PathBuf, allow_fast: bool) -> Scan {
    let (events, receiver) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let control = Control { cancel: cancel.clone(), events };
    let spawned = std::thread::Builder::new().name("scan".into()).spawn(move || {
        let result = run(&root, allow_fast, &control);
        let _ = control.events.send(Event::Done(result));
    });
    // Without a thread the channel closes, which the caller sees as a scan that ended.
    drop(spawned);
    Scan { events: receiver, cancel }
}

fn run(root: &Path, allow_fast: bool, control: &Control) -> Result<ScanResult, ScanError> {
    let started = Instant::now();
    let root = full_path(root)?;
    match std::fs::metadata(walk::verbatim_path(&root)) {
        Ok(m) if m.is_dir() => {}
        Ok(_) => return Err(ScanError::Other("This is not a folder.".into())),
        // A drive or network name that does not answer is as good as missing.
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            return Err(ScanError::Other("Access to this folder is denied.".into()));
        }
        Err(_) => return Err(ScanError::NotFound),
    }
    let volume = root_of_volume(&root);

    let mut note = None;
    let mut found = None;
    if let Some(volume) = &volume
        && allow_fast
        && volume.fs.eq_ignore_ascii_case("NTFS")
        && volume.kind != VolumeKind::Network
        && is_elevated()
    {
        match ntfs::scan_volume(&root, control) {
            Ok(builder) => found = Some((builder, 0, true)),
            Err(_) if control.cancelled() => return Err(ScanError::Cancelled),
            Err(e) => {
                note = Some(format!("The fast scan did not work ({e}), so the standard scan was used."));
            }
        }
    }
    let (mut builder, denied, fast) = match found {
        Some(found) => found,
        None => {
            let (builder, denied) = walk::scan(&root, volume.as_ref(), control)?;
            (builder, denied, false)
        }
    };
    if let Some(volume) = &volume {
        add_unaccounted(&mut builder, volume.total.saturating_sub(volume.free));
    }
    let index = builder.finish();
    if control.cancelled() {
        return Err(ScanError::Cancelled);
    }
    Ok(ScanResult { index, fast, note, elapsed: started.elapsed(), denied })
}

fn add_unaccounted(builder: &mut IndexBuilder, used: u64) {
    let seen = builder.on_disk_so_far();
    if used > seen.saturating_add(seen / 100) {
        let rest = used - seen;
        let meta = Meta { size: rest, on_disk: rest, modified: 0, flags: flags::SYNTHETIC };
        builder.add(ROOT, "System and hidden".as_ref(), meta);
    }
}

fn full_path(root: &Path) -> Result<PathBuf, ScanError> {
    let mut text = root.as_os_str().to_owned();
    // "C:" alone means the current folder on C:, which nobody picking a drive wants.
    if text.len() == 2 && text.as_encoded_bytes()[1] == b':' {
        text.push("\\");
    }
    std::path::absolute(text).map_err(|_| ScanError::NotFound)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unaccounted_space_needs_more_than_one_percent() {
        let build = |used| {
            let mut b = IndexBuilder::new(PathBuf::from(r"X:\"));
            b.add(ROOT, "f".as_ref(), Meta { size: 1000, on_disk: 1000, ..Meta::default() });
            add_unaccounted(&mut b, used);
            b.finish()
        };
        assert_eq!(build(1010).children(ROOT).len(), 1);
        let index = build(5000);
        assert_eq!(index.on_disk(ROOT), 5000);
        assert!(index.has(index.children(ROOT)[0], flags::SYNTHETIC));
    }

    #[test]
    fn bare_drive_letters_mean_the_root() {
        assert_eq!(full_path(Path::new("C:")).unwrap(), PathBuf::from(r"C:\"));
    }

    fn wait(scan: &Scan) -> Result<ScanResult, ScanError> {
        loop {
            match scan.events.recv_timeout(Duration::from_secs(60)).expect("scan ended without a result") {
                Event::Done(result) => return result,
                Event::Progress(_) => {}
            }
        }
    }

    #[test]
    fn missing_root_is_not_found() {
        let gone = std::env::temp_dir().join("loft-no-such-folder-5831").join("x");
        assert_eq!(wait(&start(gone, false)).err(), Some(ScanError::NotFound));
    }

    #[test]
    fn standard_scan_of_a_temp_folder() {
        let temp = walk::tests::TempDir::new("standard");
        let root = &temp.0;
        std::fs::create_dir(root.join("sub")).unwrap();
        std::fs::write(root.join("sub").join("a.bin"), vec![1u8; 100_000]).unwrap();
        std::fs::write(root.join("b.txt"), b"hello").unwrap();
        std::fs::hard_link(root.join("sub").join("a.bin"), root.join("again.bin")).unwrap();
        // Longer than the old 260 character limit.
        let mut long = walk::verbatim_path(root);
        for _ in 0..6 {
            long.push("a folder name that is fifty characters long, here");
        }
        std::fs::create_dir_all(&long).unwrap();
        std::fs::write(long.join("deep.dat"), b"123").unwrap();

        let result = wait(&start(root.clone(), true)).unwrap();
        let index = result.index;
        assert!(!result.fast);
        assert_eq!((index.size(ROOT), index.files(ROOT), index.folders(ROOT), result.denied), (100_008, 4, 7, 0));
        let linked = index.all_files().filter(|&id| index.has(id, flags::HARD_LINK)).count();
        assert_eq!(linked, 1);
    }
}
