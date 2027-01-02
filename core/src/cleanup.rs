//! The places that are safe to empty: the Recycle Bin and the user's temp folder.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{
    DELETE, FILE_DISPOSITION_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY,
    FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, FileDispositionInfo, SetFileInformationByHandle,
};
use windows::Win32::UI::Shell::{
    FOLDERID_LocalAppData, SHERB_NOCONFIRMATION, SHERB_NOPROGRESSUI, SHERB_NOSOUND, SHEmptyRecycleBinW,
    SHQUERYRBINFO, SHQueryRecycleBinW,
};
use windows::core::PCWSTR;

use crate::ops::{self, known_folder};

const REPARSE: u32 = 0x400;
/// Newer files may belong to something that still runs.
const KEEP_FOR: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaceId {
    RecycleBin,
    Temp,
}

#[derive(Clone, Debug)]
pub struct Place {
    pub id: PlaceId,
    pub name: &'static str,
    pub detail: &'static str,
    pub bytes: u64,
    pub items: u64,
}

/// What cleaning would free. Walks the temp folder, so call it from a worker.
pub fn places() -> Vec<Place> {
    let bin = recycle_bin().unwrap_or_default();
    let temp = temp_folder().map_or((0, 0), |folder| sweep_folder(&folder, false));
    vec![
        Place {
            id: PlaceId::RecycleBin,
            name: "Recycle Bin",
            detail: "Files you deleted, on all drives",
            bytes: bin.0,
            items: bin.1,
        },
        Place {
            id: PlaceId::Temp,
            name: "Temporary files",
            detail: "Files in your temp folder older than a day",
            bytes: temp.0,
            items: temp.1,
        },
    ]
}

/// Empties one place for good and returns the bytes freed.
pub fn clean(id: PlaceId) -> Result<u64, String> {
    match id {
        PlaceId::RecycleBin => {
            let (bytes, items) = recycle_bin()?;
            if items == 0 {
                return Ok(0);
            }
            let quiet = SHERB_NOCONFIRMATION | SHERB_NOPROGRESSUI | SHERB_NOSOUND;
            unsafe { SHEmptyRecycleBinW(None, PCWSTR::null(), quiet) }
                .map_err(|e| format!("Could not empty the Recycle Bin: {}", e.message()))?;
            Ok(bytes)
        }
        PlaceId::Temp => clean_folder(&temp_folder()?),
    }
}

pub fn open_storage_settings() {
    let _ = ops::open_address("ms-settings:storagesense");
}

pub fn open_recycle_bin() {
    let _ = ops::open_address("shell:RecycleBinFolder");
}

/// Bytes and items in all bins.
fn recycle_bin() -> Result<(u64, u64), String> {
    let mut info = SHQUERYRBINFO { cbSize: size_of::<SHQUERYRBINFO>() as u32, ..Default::default() };
    unsafe { SHQueryRecycleBinW(PCWSTR::null(), &mut info) }
        .map_err(|e| format!("Could not read the Recycle Bin: {}", e.message()))?;
    let (bytes, items) = (info.i64Size, info.i64NumItems);
    Ok((bytes.max(0) as u64, items.max(0) as u64))
}

/// Asked from Windows, not from `%TEMP%`, which anything can point at anything.
fn temp_folder() -> Result<PathBuf, String> {
    known_folder(&FOLDERID_LocalAppData)
        .map(|local| local.join("Temp"))
        .ok_or_else(|| "The temp folder could not be found".to_string())
}

fn clean_folder(folder: &Path) -> Result<u64, String> {
    let fail = |e: io::Error| format!("The temp folder cannot be cleaned: {e}");
    let held = pin(folder).map_err(fail)?;
    // Everything below is compared with its real path.
    let real = fs::canonicalize(folder).map_err(fail)?;
    if !ops::is_at(&held, &real) {
        return Err(fail(io::Error::other("it is a link")));
    }
    Ok(sweep_folder(&real, true).0)
}

/// Opens a real folder so that it cannot be swapped for a link while its entries are handled.
fn pin(folder: &Path) -> io::Result<File> {
    let held = OpenOptions::new()
        .access_mode(FILE_LIST_DIRECTORY.0)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
        .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0)
        .open(folder)?;
    let meta = held.metadata()?;
    if meta.file_attributes() & REPARSE != 0 || !meta.is_dir() {
        return Err(io::Error::other("it is a link"));
    }
    Ok(held)
}

/// The later of the two times, so that a freshly unpacked old file counts as new.
fn is_old(meta: &fs::Metadata) -> bool {
    let newest = meta.modified().ok().max(meta.created().ok());
    newest.is_some_and(|t| SystemTime::now().duration_since(t).is_ok_and(|age| age > KEEP_FOR))
}

/// Bytes and files that are old enough, and with `delete` only those that really went.
fn sweep_folder(folder: &Path, delete: bool) -> (u64, u64) {
    let mut total = (0u64, 0u64);
    let Ok(_held) = pin(folder) else { return total };
    let Ok(entries) = fs::read_dir(folder) else { return total };
    for entry in entries.flatten() {
        // Read from the listing, so links are seen as links.
        let Ok(meta) = entry.metadata() else { continue };
        if meta.file_attributes() & REPARSE != 0 {
            continue;
        }
        let path = entry.path();
        if meta.is_dir() {
            let old = is_old(&meta);
            let inside = sweep_folder(&path, delete);
            total = (total.0 + inside.0, total.1 + inside.1);
            if delete && old {
                // Fails unless empty.
                let _ = ops::open_to_delete(&path, true).and_then(|held| ops::delete_open(&held, &path));
            }
        } else if is_old(&meta) && (!delete || delete_unused(&path)) {
            total = (total.0 + meta.len(), total.1 + 1);
        }
    }
    total
}

/// Deletes through the same handle that checked the file, and only when nothing else has it open.
fn delete_unused(path: &Path) -> bool {
    let Ok(file) = OpenOptions::new()
        .access_mode((DELETE | FILE_READ_ATTRIBUTES).0)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
    else {
        return false;
    };
    let still_old =
        file.metadata().is_ok_and(|m| m.is_file() && m.file_attributes() & REPARSE == 0 && is_old(&m));
    let gone = FILE_DISPOSITION_INFO { DeleteFile: true };
    still_old
        && ops::is_at(&file, path)
        && unsafe {
            SetFileInformationByHandle(
                HANDLE(file.as_raw_handle()),
                FileDispositionInfo,
                (&gone as *const FILE_DISPOSITION_INFO).cast(),
                size_of::<FILE_DISPOSITION_INFO>() as u32,
            )
        }
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::testdir::{TestDir, junction};
    use std::fs;
    use std::os::windows::fs::{FileTimesExt, OpenOptionsExt};
    use std::path::Path;
    use std::time::{Duration, SystemTime};

    fn age(path: &Path, modified_days: u64, created_days: u64) {
        let ago = |days: u64| SystemTime::now() - Duration::from_secs(days * 86_400);
        let times = fs::FileTimes::new().set_modified(ago(modified_days)).set_created(ago(created_days));
        fs::OpenOptions::new().write(true).open(path).unwrap().set_times(times).unwrap();
    }

    #[test]
    fn only_old_free_files_in_the_folder_go() {
        let outside = TestDir::new();
        let secret = outside.file("secret", b"keep");
        age(&secret, 9, 9);
        let dir = TestDir::new();
        let old = dir.file(r"sub\old", b"12345");
        age(&old, 3, 3);
        let new = dir.file("new", b"1");
        let fresh_copy = dir.file("fresh_copy", b"1");
        age(&fresh_copy, 30, 0);
        let busy = dir.file("busy", b"1");
        age(&busy, 3, 3);
        junction(&dir.path("way_out"), &outside.0);
        let holder = fs::OpenOptions::new().read(true).share_mode(1).open(&busy).unwrap();

        assert_eq!(sweep_folder(&dir.0, false).0, 6);
        assert!(old.exists(), "counting must not delete");
        assert_eq!(clean_folder(&dir.0).unwrap(), 5);
        drop(holder);
        assert!(!old.exists());
        assert!(new.exists() && fresh_copy.exists() && busy.exists() && secret.exists());
        assert!(dir.path("way_out").exists());
    }

    #[test]
    fn a_linked_folder_is_refused() {
        let outside = TestDir::new();
        let secret = outside.file("secret", b"keep");
        age(&secret, 9, 9);
        let dir = TestDir::new();
        junction(&dir.path("temp"), &outside.0);
        assert!(clean_folder(&dir.path("temp")).is_err());
        assert!(secret.exists());
    }
}
