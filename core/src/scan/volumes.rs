//! What is mounted, and the few facts about a volume that decide how to scan it.

use std::ffi::{OsString, c_void};
use std::fs::{File, OpenOptions};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::Storage::FileSystem::{
    FindFirstVolumeW, FindNextVolumeW, FindVolumeClose, GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives,
    GetVolumeInformationW, GetVolumeNameForVolumeMountPointW, GetVolumePathNameW,
    GetVolumePathNamesForVolumeNameW,
};
use windows::Win32::System::Diagnostics::Debug::{SEM_FAILCRITICALERRORS, SetThreadErrorMode};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::{
    IOCTL_DISK_GET_PARTITION_INFO_EX, IOCTL_STORAGE_QUERY_PROPERTY, PARTITION_INFORMATION_EX,
    PropertyStandardQuery, STORAGE_PROPERTY_QUERY, StorageDeviceSeekPenaltyProperty,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::core::PCWSTR;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VolumeKind {
    Fixed,
    Removable,
    Network,
    Optical,
    Ram,
}

#[derive(Clone, Debug)]
pub struct Volume {
    pub mount: PathBuf,
    pub label: String,
    pub fs: String,
    pub kind: VolumeKind,
    pub total: u64,
    pub free: u64,
    /// "GPT" or "MBR", when the volume says.
    pub style: Option<&'static str>,
}

fn wide(text: &std::ffi::OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
}

fn until_nul(buffer: &[u16]) -> &[u16] {
    &buffer[..buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len())]
}

/// Every mounted volume, folder mounts included. Volumes that do not answer within 2 seconds are left out.
pub fn volumes() -> Vec<Volume> {
    let (found, results) = mpsc::channel();
    // Listing runs on its own thread too, so even a stuck listing cannot hang the caller.
    std::thread::spawn(move || {
        for mount in mount_points() {
            let found = found.clone();
            std::thread::spawn(move || {
                if let Some(volume) = query(mount) {
                    let _ = found.send(volume);
                }
            });
        }
    });
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut all = Vec::new();
    while let Ok(volume) = results.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        all.push(volume);
    }
    all.sort_by(|a: &Volume, b| a.mount.cmp(&b.mount));
    all
}

fn mount_points() -> Vec<PathBuf> {
    let mut mounts = Vec::new();
    let mut name = [0u16; 64];
    // SAFETY: every buffer is passed with its real length, and the find handle is closed once.
    unsafe {
        if let Ok(find) = FindFirstVolumeW(&mut name) {
            loop {
                let mut paths = vec![0u16; 32 * 1024];
                let mut used = 0;
                if GetVolumePathNamesForVolumeNameW(PCWSTR(name.as_ptr()), Some(&mut paths), &mut used).is_ok() {
                    mounts.extend(
                        paths.split(|&c| c == 0).take_while(|p| !p.is_empty()).map(|p| PathBuf::from(OsString::from_wide(p))),
                    );
                }
                if FindNextVolumeW(find, &mut name).is_err() {
                    break;
                }
            }
            let _ = FindVolumeClose(find);
        }
        // Mapped network drives are not volumes, so they only show up as letters.
        let letters = GetLogicalDrives();
        for i in 0..26u8 {
            if letters & (1 << i) != 0 {
                let root = PathBuf::from(format!("{}:\\", char::from(b'A' + i)));
                if !mounts.contains(&root) {
                    mounts.push(root);
                }
            }
        }
    }
    mounts
}

pub(crate) fn drive_kind(mount: &Path) -> VolumeKind {
    let path = wide(mount.as_os_str());
    // SAFETY: NUL terminated path.
    match unsafe { GetDriveTypeW(PCWSTR(path.as_ptr())) } {
        // DRIVE_REMOVABLE, DRIVE_REMOTE, DRIVE_CDROM, DRIVE_RAMDISK. The rest counts as fixed.
        2 => VolumeKind::Removable,
        4 => VolumeKind::Network,
        5 => VolumeKind::Optical,
        6 => VolumeKind::Ram,
        _ => VolumeKind::Fixed,
    }
}

/// `None` when the volume does not answer, such as an empty card reader.
fn query(mount: PathBuf) -> Option<Volume> {
    let path = wide(mount.as_os_str());
    let path = PCWSTR(path.as_ptr());
    let mut label = [0u16; 261];
    let mut fs = [0u16; 261];
    let (mut total, mut free) = (0u64, 0u64);
    let kind = drive_kind(&mount);
    // SAFETY: `path` is NUL terminated and the outputs live through the calls.
    unsafe {
        let _ = SetThreadErrorMode(SEM_FAILCRITICALERRORS, None);
        GetVolumeInformationW(path, Some(&mut label), None, None, None, Some(&mut fs)).ok()?;
        GetDiskFreeSpaceExW(path, None, Some(&mut total), Some(&mut free)).ok()?;
    }
    let style = if kind == VolumeKind::Network { None } else { partition_style(&mount) };
    let text = |b: &[u16]| String::from_utf16_lossy(until_nul(b));
    Some(Volume { label: text(&label), fs: text(&fs), mount, kind, total, free, style })
}

/// The volume that `path` is the top of, if it is one.
pub(crate) fn root_of_volume(path: &Path) -> Option<Volume> {
    let input = wide(path.as_os_str());
    let mut mount = vec![0u16; input.len() + 64];
    // SAFETY: NUL terminated input, output with its real length.
    unsafe { GetVolumePathNameW(PCWSTR(input.as_ptr()), &mut mount).ok()? };
    let mount = PathBuf::from(OsString::from_wide(until_nul(&mount)));
    // `components` ignores a trailing backslash.
    let same = mount.components().count() == path.components().count()
        && mount.as_os_str().to_string_lossy().trim_end_matches('\\').eq_ignore_ascii_case(
            path.as_os_str().to_string_lossy().trim_end_matches('\\'),
        );
    if same { query(mount) } else { None }
}

/// Changes when a drive letter comes or goes. Cheap enough to ask every second.
pub fn letters() -> u32 {
    // SAFETY: takes and returns plain values.
    unsafe { GetLogicalDrives() }
}

/// `\\?\Volume{...}` for a mount point, without the trailing backslash, so it opens the volume itself.
pub(crate) fn volume_device(mount: &Path) -> Option<PathBuf> {
    let mut text = mount.as_os_str().to_owned();
    if !text.to_string_lossy().ends_with('\\') {
        text.push("\\");
    }
    let input = wide(&text);
    let mut name = [0u16; 64];
    // SAFETY: NUL terminated input, output with its real length.
    unsafe { GetVolumeNameForVolumeMountPointW(PCWSTR(input.as_ptr()), &mut name).ok()? };
    let name = until_nul(&name);
    Some(PathBuf::from(OsString::from_wide(name.strip_suffix(&[u16::from(b'\\')]).unwrap_or(name))))
}

/// Opens a volume or disk for questions only, which needs no rights.
fn open_for_query(device: &Path) -> Option<File> {
    OpenOptions::new().access_mode(0).open(device).ok()
}

/// One `DeviceIoControl` call with plain data in and out. Returns the bytes written.
pub(crate) fn control<I, O>(file: &File, code: u32, input: Option<&I>, output: &mut O) -> Option<u32> {
    let mut returned = 0;
    // SAFETY: the sizes are those of the referenced values, which outlive this synchronous call.
    unsafe {
        DeviceIoControl(
            HANDLE(file.as_raw_handle()),
            code,
            input.map(|i| std::ptr::from_ref(i).cast::<c_void>()),
            input.map_or(0, |_| size_of::<I>() as u32),
            Some(std::ptr::from_mut(output).cast::<c_void>()),
            size_of::<O>() as u32,
            Some(&mut returned),
            None,
        )
        .ok()?;
    }
    Some(returned)
}

fn partition_style(mount: &Path) -> Option<&'static str> {
    let file = open_for_query(&volume_device(mount)?)?;
    let mut info = PARTITION_INFORMATION_EX::default();
    control::<(), _>(&file, IOCTL_DISK_GET_PARTITION_INFO_EX, None, &mut info)?;
    match info.PartitionStyle.0 {
        0 => Some("MBR"),
        1 => Some("GPT"),
        _ => None,
    }
}

/// True for spinning disks, where parallel reads only make the head jump.
pub(crate) fn has_seek_penalty(mount: &Path) -> bool {
    let Some(file) = volume_device(mount).and_then(|d| open_for_query(&d)) else { return false };
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceSeekPenaltyProperty,
        QueryType: PropertyStandardQuery,
        ..Default::default()
    };
    // DEVICE_SEEK_PENALTY_DESCRIPTOR: version, size, then one boolean.
    let mut answer = [0u32; 3];
    control(&file, IOCTL_STORAGE_QUERY_PROPERTY, Some(&query), &mut answer)
        .is_some_and(|n| n >= 9 && answer[2] & 0xFF != 0)
}

pub fn is_elevated() -> bool {
    let mut token = HANDLE::default();
    let mut elevation = TOKEN_ELEVATION::default();
    let mut length = 0;
    // SAFETY: the token is closed once, and the output size matches the structure.
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let asked = GetTokenInformation(
            token,
            TokenElevation,
            Some(std::ptr::from_mut(&mut elevation).cast()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut length,
        );
        let _ = CloseHandle(token);
        asked.is_ok() && elevation.TokenIsElevated != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_the_system_drive_quickly() {
        let started = Instant::now();
        let all = volumes();
        assert!(started.elapsed() < Duration::from_millis(2500));
        let system = std::env::var("SystemDrive").unwrap() + "\\";
        let c = all.iter().find(|v| v.mount == Path::new(&system)).unwrap();
        assert!(c.total > c.free && c.kind == VolumeKind::Fixed && c.style.is_some(), "{c:?}");
    }

    #[test]
    fn only_tops_of_volumes_are_volume_roots() {
        let system = std::env::var("SystemDrive").unwrap() + "\\";
        assert!(root_of_volume(Path::new(&system)).is_some());
        assert!(root_of_volume(&std::env::temp_dir()).is_none());
    }
}
