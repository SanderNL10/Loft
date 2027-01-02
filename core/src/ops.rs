//! Actions on real files. Every check sits here so that no caller can skip one.

use std::ffi::{OsStr, OsString, c_void};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Component, Path, PathBuf, Prefix};
use std::process::Command;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{CloseHandle, E_ABORT, ERROR_CANCELLED, HANDLE, HWND};
use windows::Win32::Security::{
    AdjustTokenPrivileges, GetTokenInformation, ImpersonateSelf, LUID_AND_ATTRIBUTES, LookupPrivilegeValueW, SE_BACKUP_NAME,
    SE_PRIVILEGE_ENABLED, SE_RESTORE_NAME, SecurityImpersonation, TOKEN_ADJUST_PRIVILEGES, TOKEN_ELEVATION, TOKEN_PRIVILEGES,
    TOKEN_QUERY, TokenElevation,
};
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Registry::{HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::System::RestartManager::{
    CCH_RM_SESSION_KEY, RM_PROCESS_INFO, RmEndSession, RmGetList, RmRegisterResources, RmStartSession,
};
use windows::Win32::System::Threading::{GetCurrentProcess, GetCurrentThread, OpenProcessToken, OpenThreadToken};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, HWND_MESSAGE, SW_SHOWNORMAL, WINDOW_EX_STYLE, WINDOW_STYLE,
};
use windows::core::{GUID, HRESULT, PCWSTR, PWSTR, Ref, implement, w};

const ATTR_DIRECTORY: u32 = 0x10;
const ATTR_REPARSE: u32 = 0x400;
const DRIVE_FIXED: u32 = 3;
const CREATE_NEW_CONSOLE: u32 = 0x10;

pub(crate) fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}

pub(crate) fn from_wide(buf: &[u16]) -> OsString {
    OsString::from_wide(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(buf.len())])
}

pub(crate) fn known_folder(id: &GUID) -> Option<PathBuf> {
    unsafe {
        let raw = SHGetKnownFolderPath(id, KF_FLAG_DONT_VERIFY, None).ok()?;
        let path = OsString::from_wide(raw.as_wide()).into();
        CoTaskMemFree(Some(raw.0 as *const c_void));
        Some(path)
    }
}

/// Win32 silently drops trailing dots and spaces, so such a name would reach a different file.
pub(crate) fn is_exact_name(path: &Path) -> bool {
    path.components().all(|part| match part {
        Component::Normal(name) => !matches!(name.encode_wide().last(), Some(0x20 | 0x2E)),
        Component::ParentDir => false,
        _ => true,
    })
}

/// Lower-case parts with the drive or share first. `None` for anything that is not a full file path.
pub(crate) fn parts(path: &Path) -> Option<Vec<String>> {
    let text = path.to_string_lossy().replace('/', "\\").to_lowercase();
    let is_drive = |s: &str| s.len() >= 2 && s.as_bytes()[0].is_ascii_alphabetic() && s.as_bytes()[1] == b':';
    let (root, rest) = if let Some(unc) = text.strip_prefix(r"\\?\unc\") {
        share(unc)?
    } else if let Some(rest) = text.strip_prefix(r"\\?\").or_else(|| text.strip_prefix(r"\\.\")) {
        if is_drive(rest) {
            drive(rest)?
        } else if rest.starts_with("volume{") {
            let (volume, rest) = rest.split_once('\\').unwrap_or((rest, ""));
            (volume.to_string(), rest.to_string())
        } else {
            return None;
        }
    } else if let Some(unc) = text.strip_prefix(r"\\") {
        share(unc)?
    } else if is_drive(&text) {
        drive(&text)?
    } else {
        return None;
    };
    let mut out = vec![root];
    for part in rest.split('\\') {
        match part {
            "" | "." => {}
            ".." => {
                if out.len() > 1 {
                    out.pop();
                }
            }
            _ => {
                let name = part.trim_end_matches(['.', ' ']);
                // A colon names a stream of another entry.
                if name.is_empty() || name.contains(':') {
                    return None;
                }
                out.push(name.to_string());
            }
        }
    }
    Some(out)
}

fn drive(text: &str) -> Option<(String, String)> {
    let rest = &text[2..];
    (rest.is_empty() || rest.starts_with('\\')).then(|| (text[..2].to_string(), rest.to_string()))
}

fn share(unc: &str) -> Option<(String, String)> {
    let mut pieces = unc.splitn(3, '\\');
    let (server, name) = (pieces.next()?, pieces.next()?);
    if server.is_empty() || name.is_empty() {
        return None;
    }
    Some((format!(r"\\{server}\{name}"), pieces.next().unwrap_or("").to_string()))
}

/// Volume and file number: the same for every path that leads to one entry.
pub(crate) fn file_id(file: &File) -> Option<(u32, u64)> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info).ok()? };
    let index = u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow);
    Some((info.dwVolumeSerialNumber, index))
}

/// Opens only to identify. A link is opened itself unless `follow` is set.
fn peek(path: &Path, follow: bool) -> io::Result<File> {
    let mut flags = FILE_FLAG_BACKUP_SEMANTICS.0;
    if !follow {
        flags |= FILE_FLAG_OPEN_REPARSE_POINT.0;
    }
    OpenOptions::new().access_mode(0).custom_flags(flags).open(path)
}

fn identity(path: &Path, follow: bool) -> Option<(u32, u64)> {
    file_id(&peek(path, follow).ok()?)
}

/// The path with links in its folders, short names and drive aliases resolved. The last part is not followed.
fn resolved(path: &Path) -> Option<PathBuf> {
    if let Ok(file) = peek(path, false) {
        let mut buf = vec![0u16; 32_768];
        let len = unsafe { GetFinalPathNameByHandleW(HANDLE(file.as_raw_handle()), &mut buf, FILE_NAME_NORMALIZED) };
        if len > 0 && (len as usize) < buf.len() {
            return Some(OsString::from_wide(&buf[..len as usize]).into());
        }
    }
    // Locked or missing: resolve the deepest folder that can be, and keep the rest.
    for above in path.ancestors().skip(1) {
        if let Ok(real) = fs::canonicalize(above) {
            return Some(real.join(path.strip_prefix(above).ok()?));
        }
    }
    None
}

/// How much care deleting something takes. A later one is stricter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Guard {
    /// Part of an installed program. It can go like anything else, but never by itself.
    Program,
    /// Windows or many programs need it. It goes only after a clear warning.
    Careful,
    /// A whole drive, or a folder that everything else is in.
    Never,
}

pub type Guarded = (Guard, &'static str);

struct Protected {
    path: PathBuf,
    itself: Guard,
    contents: Option<Guard>,
}

fn protected() -> Vec<Protected> {
    use Guard::{Careful, Never, Program};
    let mut list = Vec::new();
    let mut add = |path: Option<PathBuf>, itself, contents| {
        if let Some(path) = path {
            list.push(Protected { path, itself, contents });
        }
    };
    let below = |id: &GUID, name: &str| known_folder(id).map(|p| p.join(name));
    add(known_folder(&FOLDERID_Windows), Never, Some(Careful));
    add(below(&FOLDERID_Windows, "System32"), Never, None);
    let programs = [
        known_folder(&FOLDERID_ProgramFiles),
        known_folder(&FOLDERID_ProgramFilesX86),
        std::env::var_os("ProgramW6432").map(PathBuf::from),
        std::env::var_os("ProgramFiles(Arm)").map(PathBuf::from),
    ];
    for folder in programs.into_iter().flatten() {
        for name in [
            "WindowsApps",
            "ModifiableWindowsApps",
            "Windows NT",
            "Windows Defender",
            "Windows Defender Advanced Threat Protection",
            "Windows Security",
            r"Common Files\microsoft shared",
        ] {
            add(Some(folder.join(name)), Careful, Some(Careful));
        }
        add(Some(folder), Never, Some(Program));
    }
    for name in ["Microsoft", "Package Cache"] {
        add(below(&FOLDERID_ProgramData, name), Careful, Some(Careful));
    }
    for id in [
        &FOLDERID_ProgramData,
        &FOLDERID_UserProfiles,
        &FOLDERID_Profile,
        &FOLDERID_RoamingAppData,
        &FOLDERID_LocalAppData,
        &FOLDERID_LocalAppDataLow,
    ] {
        add(known_folder(id), Never, None);
    }
    add(known_folder(&FOLDERID_RoamingAppData).and_then(|p| p.parent().map(Path::to_path_buf)), Never, None);
    // What is in these can go, but Windows and its apps do not work without the folders.
    add(below(&FOLDERID_LocalAppData, r"Microsoft\Windows"), Careful, None);
    add(below(&FOLDERID_LocalAppData, "Packages"), Careful, None);
    add(below(&FOLDERID_RoamingAppData, r"Microsoft\Windows"), Careful, None);
    add(below(&FOLDERID_Profile, "NTUSER.DAT"), Careful, None);
    list
}

const SYSTEM_PLACE: &str = "Windows needs this";
const HOLDS_SYSTEM: &str = "This holds folders that Windows needs";
const PROGRAM_PLACE: &str = "This is part of an installed program";

fn reason(guard: Guard) -> &'static str {
    if guard == Guard::Program { PROGRAM_PLACE } else { SYSTEM_PLACE }
}

/// The strictest of two.
fn stricter(a: Option<Guarded>, b: Option<Guarded>) -> Option<Guarded> {
    if b.map(|b| b.0) > a.map(|a| a.0) { b } else { a }
}

fn text_guard(path: &[String], places: &[Protected]) -> Option<Guarded> {
    if path.len() < 2 {
        return Some((Guard::Never, "A whole drive cannot be deleted"));
    }
    let mut worst = None;
    if ["system volume information", "$recycle.bin", "recovery", "boot", "efi"].contains(&path[1].as_str())
        || path.len() == 2 && ["pagefile.sys", "hiberfil.sys", "swapfile.sys", "bootmgr"].contains(&path[1].as_str())
    {
        worst = Some((Guard::Careful, SYSTEM_PLACE));
    }
    for place in places {
        let Some(folder) = parts(&place.path) else { continue };
        let found = if folder.starts_with(path) {
            Some((place.itself, if folder.len() == path.len() { SYSTEM_PLACE } else { HOLDS_SYSTEM }))
        } else if path.starts_with(&folder) {
            place.contents.map(|guard| (guard, reason(guard)))
        } else {
            None
        };
        worst = stricter(worst, found);
    }
    // Other accounts: their profile and AppData folders, but not what is in those.
    let users = known_folder(&FOLDERID_UserProfiles).and_then(|p| parts(&p));
    let below = users.as_ref().and_then(|users| path.strip_prefix(users.as_slice()));
    let of_account = match below {
        Some([_]) => true,
        Some([_, data]) => data == "appdata",
        Some([_, data, kind]) => data == "appdata" && ["local", "locallow", "roaming"].contains(&kind.as_str()),
        _ => false,
    };
    stricter(worst, of_account.then_some((Guard::Careful, "This belongs to an account on this PC")))
}

/// The quick answer from the name alone, to decide what to offer. `guard` has the last word.
/// Looks up the protected folders once, for long lists.
pub fn guard_by_name() -> impl Fn(&Path) -> Option<Guarded> {
    let places = protected();
    move |path| text_guard(&parts(path)?, &places)
}

/// How much care deleting this takes and why, or `None` for ordinary things.
pub fn guard(path: &Path) -> Option<Guarded> {
    const UNCLEAR: Guarded = (Guard::Never, "This is not a full file path");
    let Some(written) = parts(path) else { return Some(UNCLEAR) };
    let places = protected();
    let mut worst = text_guard(&written, &places);
    let real = resolved(path);
    if let Some(real) = &real {
        let Some(real) = parts(real) else { return Some(UNCLEAR) };
        worst = stricter(worst, text_guard(&real, &places));
    }
    // Network and volume paths can spell a protected folder in ways text cannot show.
    let ids: Vec<_> = places.iter().filter_map(|p| Some((identity(&p.path, true)?, p))).collect();
    let own = identity(path, false);
    for (_, place) in ids.iter().filter(|(id, _)| Some(*id) == own) {
        worst = stricter(worst, Some((place.itself, SYSTEM_PLACE)));
    }
    for spelled in [Some(path), real.as_deref()].into_iter().flatten() {
        for above in spelled.ancestors().skip(1) {
            let Some(id) = identity(above, true) else { continue };
            for guard in ids.iter().filter(|(i, _)| *i == id).filter_map(|(_, p)| p.contents) {
                worst = stricter(worst, Some((guard, reason(guard))));
            }
        }
    }
    worst
}

/// What the scan saw.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Expect {
    pub path: PathBuf,
    /// The folder that was scanned. Links above it are fine, new ones below it are not.
    pub root: PathBuf,
    /// The directory attribute, so also set for folder links.
    pub is_dir: bool,
    pub size: u64,
    /// Windows FILETIME.
    pub modified: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Removal {
    Recycle,
    Permanent,
}

/// Where something came from, and where the Recycle Bin keeps it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Binned {
    pub original: OsString,
    pub stored: OsString,
}

#[derive(Debug, Default)]
pub struct Removed {
    pub done: Vec<PathBuf>,
    /// For each of `done` its place in the Recycle Bin, or `None` when it is gone for good.
    pub bin: Vec<Option<Binned>>,
    pub failed: Vec<(PathBuf, String)>,
}

/// Deletes each item that still is what the scan saw. Blocks, so call it from a worker.
/// `warned` says that the user confirmed the warning about things Windows needs. Without it those stay.
pub fn remove(items: &[Expect], how: Removal, warned: bool, owner: isize) -> Result<Removed, String> {
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                match how {
                    Removal::Recycle => unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }
                        .ok()
                        .map_err(|e| format!("Windows file actions are not available: {e}"))?,
                    Removal::Permanent => take_rights(),
                }
                let mut removed = Removed::default();
                let mut taken = 0;
                for item in items {
                    match remove_one(item, how, warned, owner, &mut taken) {
                        Ok(binned) => {
                            removed.done.push(item.path.clone());
                            removed.bin.push(binned);
                        }
                        Err(why) => removed.failed.push((item.path.clone(), why)),
                    }
                }
                if how == Removal::Recycle {
                    unsafe { CoUninitialize() };
                }
                Ok(removed)
            })
            .join()
            .map_err(|_| "Deleting stopped unexpectedly".to_string())?
    })
}

const CHANGED: &str = "It changed since the scan";
const GONE: &str = "It is no longer there";
const IN_USE: &str = "It is in use";
/// The reason when starting as administrator helps.
pub const NEEDS_ADMIN: &str = "This needs administrator rights";
const ODD_NAME: &str = "The Recycle Bin cannot take a name that ends in a dot or a space";
const HOLDS_DRIVE: &str = "A connected drive is inside this folder";
const IS_DRIVE: &str = "This folder is a connected drive";

/// Whether something the Recycle Bin did not take may still go with [`Removal::Permanent`].
pub fn can_force(why: &str) -> bool {
    ![CHANGED, GONE, HOLDS_DRIVE, IS_DRIVE, SYSTEM_PLACE, HOLDS_SYSTEM].contains(&why) && !why.starts_with(IN_USE)
}

fn describe(error: io::Error) -> String {
    match error.raw_os_error() {
        Some(2 | 3) => GONE.to_string(),
        Some(5) if !is_elevated() => NEEDS_ADMIN.to_string(),
        Some(5) => "Windows does not allow it".to_string(),
        Some(32 | 33) => IN_USE.to_string(),
        _ => error.to_string(),
    }
}

/// Whether the entry still has the type, and for files the size and time, that the scan saw.
fn matches(meta: &fs::Metadata, expect: &Expect) -> bool {
    let is_dir = meta.file_attributes() & ATTR_DIRECTORY != 0;
    is_dir == expect.is_dir
        && (is_dir
            || meta.file_type().is_symlink()
            || meta.len() == expect.size && meta.last_write_time() as i64 == expect.modified)
}

/// The checked entry, pinned as far as Windows allows while it is deleted.
struct Target {
    real: PathBuf,
    id: (u32, u64),
    expect: Expect,
    /// Its folder cannot be renamed or swapped for a link while this is open.
    _folder: File,
    /// Keeps writers out of a file.
    _file: Option<File>,
}

impl Target {
    fn open(expect: &Expect, how: Removal, warned: bool) -> Result<Self, String> {
        let path = &expect.path;
        if !is_exact_name(&expect.root) || path.components().any(|part| part == Component::ParentDir) {
            return Err("This is not a full file path".to_string());
        }
        if how == Removal::Recycle && !is_exact_name(path) {
            return Err(ODD_NAME.to_string());
        }
        let allowed = |path: &Path| match guard(path) {
            Some((Guard::Careful, why)) if !warned => Err(why.to_string()),
            Some((Guard::Never, why)) => Err(why.to_string()),
            _ => Ok(()),
        };
        allowed(path)?;
        let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
            return Err("A whole drive cannot be deleted".to_string());
        };
        // Work on the folder's real path, so that what is checked, pinned and deleted is one place.
        let real_root = fs::canonicalize(&expect.root).map_err(describe)?;
        let below = parent.strip_prefix(&expect.root).map_err(|_| "It is not in the scanned folder")?;
        // This form reaches names that end in a dot or a space, and paths of any length.
        let parent = real_root.join(below);
        // The scan never follows links, so one on the way there is new and leads somewhere else.
        if fs::canonicalize(&parent).map_err(describe)? != parent {
            return Err(CHANGED.to_string());
        }
        let folder = OpenOptions::new()
            .access_mode(FILE_LIST_DIRECTORY.0)
            .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
            .open(&parent)
            .map_err(describe)?;
        let real = parent.join(name);
        allowed(&real)?;
        let meta = fs::symlink_metadata(&real).map_err(describe)?;
        if meta.file_attributes() & ATTR_REPARSE != 0 && is_mount_point(&real) {
            return Err(IS_DRIVE.to_string());
        }
        let is_plain_file = !meta.is_dir() && !meta.file_type().is_symlink();
        // Deleting for good checks and deletes through one handle, and needs no second one.
        let file = if is_plain_file && how == Removal::Recycle {
            let held = OpenOptions::new()
                .read(true)
                .share_mode((FILE_SHARE_READ | FILE_SHARE_DELETE).0)
                .custom_flags((FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_OPEN_NO_RECALL).0)
                .open(&real)
                .map_err(describe)?;
            Some(held)
        } else {
            None
        };
        let id = identity(&real, false).ok_or_else(|| "It could not be checked".to_string())?;
        let target = Self { real, id, expect: expect.clone(), _folder: folder, _file: file };
        if target.unchanged() { Ok(target) } else { Err(CHANGED.to_string()) }
    }

    fn unchanged(&self) -> bool {
        identity(&self.real, false) == Some(self.id)
            && fs::symlink_metadata(&self.real).is_ok_and(|meta| matches(&meta, &self.expect))
    }
}

/// Drops the `\\?\` form, which the shell does not read.
fn plain(path: &Path) -> PathBuf {
    let mut parts = path.components();
    let Some(Component::Prefix(prefix)) = parts.next() else { return path.into() };
    let mut start = match prefix.kind() {
        Prefix::VerbatimDisk(letter) => OsString::from(format!("{}:", char::from(letter))),
        Prefix::VerbatimUNC(server, share) => {
            let mut unc = OsString::from(r"\\");
            unc.push(server);
            unc.push("\\");
            unc.push(share);
            unc
        }
        _ => return path.into(),
    };
    start.push(parts.as_path().as_os_str());
    start.into()
}

fn is_mount_point(path: &Path) -> bool {
    let mut with_slash = path.as_os_str().to_owned();
    with_slash.push("\\");
    let mut volume = [0u16; 64];
    unsafe { GetVolumeNameForVolumeMountPointW(PCWSTR(wide(with_slash).as_ptr()), &mut volume).is_ok() }
}

/// Whether another drive hangs anywhere inside. Its folder must not go before the drive is disconnected.
fn holds_drive(folder: &Path) -> bool {
    let Ok(entries) = fs::read_dir(folder) else { return false };
    entries.flatten().any(|entry| {
        let Ok(meta) = entry.metadata() else { return false };
        match (meta.file_attributes() & ATTR_DIRECTORY != 0, meta.file_attributes() & ATTR_REPARSE != 0) {
            (true, true) => is_mount_point(&entry.path()),
            (true, false) => holds_drive(&entry.path()),
            _ => false,
        }
    })
}

fn display_path(item: &IShellItem) -> Option<OsString> {
    unsafe {
        let raw = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = OsString::from_wide(raw.as_wide());
        CoTaskMemFree(Some(raw.0 as *const c_void));
        Some(path)
    }
}

#[derive(Default)]
struct Outcome {
    refused: Option<&'static str>,
    failed: Option<HRESULT>,
    /// The place in the bin.
    stored: Option<OsString>,
}

/// Last look right before the shell deletes, and the only proof that something reached the bin.
#[implement(IFileOperationProgressSink)]
struct Sink {
    target: Arc<Target>,
    name: OsString,
    outcome: Arc<Mutex<Outcome>>,
}

impl Sink {
    fn refuse(&self, why: &'static str) -> windows::core::Result<()> {
        if let Ok(mut outcome) = self.outcome.lock() {
            outcome.refused.get_or_insert(why);
        }
        Err(E_ABORT.into())
    }

    fn is_target(&self, item: &Ref<IShellItem>) -> bool {
        item.as_ref().and_then(display_path).is_some_and(|p| p.eq_ignore_ascii_case(&self.name))
    }
}

#[allow(non_snake_case)]
impl IFileOperationProgressSink_Impl for Sink_Impl {
    fn PreDeleteItem(&self, flags: u32, item: Ref<IShellItem>) -> windows::core::Result<()> {
        // Without this flag the shell is about to delete for good.
        if flags & TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32 == 0 {
            return self.refuse(NO_BIN);
        }
        if self.is_target(&item) && !self.target.unchanged() {
            return self.refuse(CHANGED);
        }
        Ok(())
    }

    fn PostDeleteItem(
        &self,
        _: u32,
        item: Ref<IShellItem>,
        result: HRESULT,
        created: Ref<IShellItem>,
    ) -> windows::core::Result<()> {
        if let Ok(mut outcome) = self.outcome.lock() {
            if result.is_err() {
                outcome.failed.get_or_insert(result);
            } else if self.is_target(&item) {
                outcome.stored = created.as_ref().and_then(display_path);
            }
        }
        Ok(())
    }

    fn StartOperations(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn FinishOperations(&self, _: HRESULT) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreRenameItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> windows::core::Result<()> {
        Err(E_ABORT.into())
    }
    fn PostRenameItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR, _: HRESULT, _: Ref<IShellItem>) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreMoveItem(&self, _: u32, _: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostMoveItem(&self, _: u32, _: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR, _: HRESULT, _: Ref<IShellItem>) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreCopyItem(&self, _: u32, _: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostCopyItem(&self, _: u32, _: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR, _: HRESULT, _: Ref<IShellItem>) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreNewItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostNewItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR, _: &PCWSTR, _: u32, _: HRESULT, _: Ref<IShellItem>) -> windows::core::Result<()> {
        Ok(())
    }
    fn UpdateProgress(&self, _: u32, _: u32) -> windows::core::Result<()> {
        Ok(())
    }
    fn ResetTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn PauseTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn ResumeTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
}

const NO_BIN: &str = "The Recycle Bin cannot take this. Delete it permanently instead";

/// Lets this thread delete what file permissions lock out. Only an administrator has these rights to turn on.
fn take_rights() {
    unsafe {
        let mut token = HANDLE::default();
        if ImpersonateSelf(SecurityImpersonation).is_err()
            || OpenThreadToken(GetCurrentThread(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, true, &mut token).is_err()
        {
            return;
        }
        for name in [SE_BACKUP_NAME, SE_RESTORE_NAME] {
            let mut right = LUID_AND_ATTRIBUTES { Attributes: SE_PRIVILEGE_ENABLED, ..Default::default() };
            if LookupPrivilegeValueW(None, name, &mut right.Luid).is_ok() {
                let wanted = TOKEN_PRIVILEGES { PrivilegeCount: 1, Privileges: [right] };
                // Without the right nothing changes, and deleting then says what it lacks.
                let _ = AdjustTokenPrivileges(token, false, Some(&wanted), 0, None, None);
            }
        }
        let _ = CloseHandle(token);
    }
}

/// The programs that have one of these files open.
fn users_of(files: &[PathBuf]) -> Vec<String> {
    let names: Vec<Vec<u16>> = files.iter().map(|f| wide(plain(f))).collect();
    let names: Vec<PCWSTR> = names.iter().map(|n| PCWSTR(n.as_ptr())).collect();
    if names.is_empty() {
        return Vec::new();
    }
    let mut session = 0;
    let mut key = [0u16; CCH_RM_SESSION_KEY as usize + 1];
    let mut found = vec![RM_PROCESS_INFO::default(); 64];
    let (mut needed, mut count, mut reasons) = (0, found.len() as u32, 0);
    unsafe {
        if RmStartSession(&mut session, None, PWSTR(key.as_mut_ptr())).is_err() {
            return Vec::new();
        }
        let listed = RmRegisterResources(session, Some(&names), None, None).is_ok()
            && RmGetList(session, &mut needed, &mut count, Some(found.as_mut_ptr()), &mut reasons).is_ok();
        let _ = RmEndSession(session);
        found.truncate(if listed { count as usize } else { 0 });
    }
    let mut programs: Vec<String> = found
        .iter()
        .filter(|p| p.Process.dwProcessId != std::process::id())
        .map(|p| from_wide(&p.strAppName).to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .collect();
    programs.sort();
    programs.dedup();
    programs
}

/// "It is in use by A and B. Close them and try again", or `None` when no program is known to hold it.
fn held_by(files: &[PathBuf]) -> Option<String> {
    let programs = users_of(files);
    let (who, them) = match programs.as_slice() {
        [] => return None,
        [one] => (one.clone(), "it"),
        [one, two] => (format!("{one} and {two}"), "them"),
        [one, two, rest @ ..] => (format!("{one}, {two} and {} more", rest.len()), "them"),
    };
    Some(format!("{IN_USE} by {who}. Close {them} and try again"))
}

/// Up to `most` files in a folder, or the file itself. Links are not followed.
fn some_files(path: &Path, most: usize) -> Vec<PathBuf> {
    if !fs::symlink_metadata(path).is_ok_and(|m| m.is_dir()) {
        return vec![path.into()];
    }
    let (mut files, mut folders) = (Vec::new(), vec![path.to_path_buf()]);
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
            if files.len() >= most {
                return files;
            }
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => folders.push(entry.path()),
                Ok(kind) if kind.is_file() => files.push(entry.path()),
                _ => {}
            }
        }
    }
    files
}

/// Whether the open entry really is at `path`, a real path as `canonicalize` gives it. An empty folder can turn into a
/// link while it is held open, and then everything opened through it is somewhere else.
pub(crate) fn is_at(file: &File, path: &Path) -> bool {
    let mut buf = vec![0u16; path.as_os_str().encode_wide().count() + 2];
    let len = unsafe { GetFinalPathNameByHandleW(HANDLE(file.as_raw_handle()), &mut buf, FILE_NAME_NORMALIZED) } as usize;
    // A longer path does not fit, and is another one anyway.
    len > 0 && len < buf.len() && String::from_utf16_lossy(&buf[..len]).to_lowercase() == path.to_string_lossy().to_lowercase()
}

/// Opens an entry itself, never what a link leads to. A folder cannot be renamed or swapped while this is open.
pub(crate) fn open_to_delete(path: &Path, is_dir: bool) -> io::Result<File> {
    let (access, share) = if is_dir {
        (DELETE | FILE_READ_ATTRIBUTES | FILE_LIST_DIRECTORY, FILE_SHARE_READ | FILE_SHARE_WRITE)
    } else {
        (DELETE | FILE_READ_ATTRIBUTES, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
    };
    let file = OpenOptions::new()
        .access_mode(access.0)
        .share_mode(share.0)
        .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_OPEN_NO_RECALL).0)
        .open(path)?;
    if file.metadata()?.is_dir() == is_dir && is_at(&file, path) { Ok(file) } else { Err(io::Error::other(CHANGED)) }
}

/// Deletes the entry that is open, also when it is read-only.
pub(crate) fn delete_open(file: &File, path: &Path) -> io::Result<()> {
    let handle = HANDLE(file.as_raw_handle());
    let how = FILE_DISPOSITION_FLAG_DELETE.0
        | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS.0
        | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE.0;
    let modern = FILE_DISPOSITION_INFO_EX { Flags: FILE_DISPOSITION_INFO_EX_FLAGS(how) };
    let size = size_of::<FILE_DISPOSITION_INFO_EX>() as u32;
    if unsafe { SetFileInformationByHandle(handle, FileDispositionInfoEx, (&raw const modern).cast(), size) }.is_ok() {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    // FAT, exFAT and many network drives only know the older request.
    if !matches!(error.raw_os_error(), Some(1 | 50 | 87)) {
        return Err(error);
    }
    let meta = file.metadata()?;
    let mut permissions = meta.permissions();
    if permissions.readonly() && meta.file_attributes() & ATTR_REPARSE == 0 {
        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
        fs::set_permissions(path, permissions)?;
    }
    let older = FILE_DISPOSITION_INFO { DeleteFile: true };
    let size = size_of::<FILE_DISPOSITION_INFO>() as u32;
    unsafe { SetFileInformationByHandle(handle, FileDispositionInfo, (&raw const older).cast(), size) }
        .map_err(|_| io::Error::last_os_error())
}

/// What stood in the way inside a folder.
#[derive(Default)]
struct Leftover {
    gone: u64,
    kept: u64,
    first: Option<io::Error>,
    /// Some of the files, to find out who uses them.
    files: Vec<PathBuf>,
}

impl Leftover {
    fn add(&mut self, path: PathBuf, error: io::Error) {
        self.kept += 1;
        self.first.get_or_insert(error);
        if self.files.len() < 64 {
            self.files.push(path);
        }
    }

    fn message(self) -> Option<String> {
        let why = held_by(&self.files).unwrap_or_else(|| self.first.map_or_else(String::new, describe));
        match (self.kept, self.gone) {
            (0, _) => None,
            (_, 0) => Some(why),
            (1, _) => Some(format!("1 item in it could not be deleted, the rest is gone. {why}")),
            (n, _) => Some(format!("{n} items in it could not be deleted, the rest is gone. {why}")),
        }
    }
}

/// Deletes for good, and goes on past what cannot go. Each folder is held open until everything in it is gone,
/// and everything in it has to be at its real path when it is opened. A link goes itself and is never followed.
fn erase(target: &Target) -> Result<(), String> {
    struct Level {
        path: PathBuf,
        held: File,
        entries: fs::ReadDir,
        whole: bool,
    }
    let one_file = |path: &Path, e: io::Error| match e.raw_os_error() {
        // Deleting a program that runs is an access error.
        Some(5 | 32 | 33) => held_by(&[path.into()]).unwrap_or_else(|| describe(e)),
        _ => describe(e),
    };
    let is_dir = fs::symlink_metadata(&target.real).map_err(describe)?.is_dir();
    let top = open_to_delete(&target.real, is_dir).map_err(|e| one_file(&target.real, e))?;
    if file_id(&top) != Some(target.id) || !top.metadata().is_ok_and(|m| matches(&m, &target.expect)) {
        return Err(CHANGED.to_string());
    }
    if !is_dir {
        let deleted = delete_open(&top, &target.real);
        // Windows cannot find out who uses a file while this holds it.
        drop(top);
        return deleted.map_err(|e| one_file(&target.real, e));
    }
    let mut left = Leftover::default();
    let entries = fs::read_dir(&target.real).map_err(describe)?;
    // Not recursive, because a folder can be thousands of levels deep.
    let mut open = vec![Level { path: target.real.clone(), held: top, entries, whole: true }];
    while let Some(level) = open.last_mut() {
        let Some(entry) = level.entries.next() else {
            let Some(Level { path, held, entries, whole }) = open.pop() else { break };
            drop(entries);
            let gone = whole
                && match delete_open(&held, &path) {
                    Ok(()) => true,
                    Err(e) => {
                        left.add(path, e);
                        false
                    }
                };
            if gone {
                left.gone += 1;
            } else if let Some(above) = open.last_mut() {
                above.whole = false;
            }
            continue;
        };
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                level.whole = false;
                left.add(level.path.clone(), e);
                continue;
            }
        };
        let path = entry.path();
        let is_dir = entry.file_type().is_ok_and(|t| t.is_dir());
        let step = open_to_delete(&path, is_dir).and_then(|held| {
            if is_dir {
                let entries = fs::read_dir(&path)?;
                return Ok(Some(Level { path: path.clone(), held, entries, whole: true }));
            }
            delete_open(&held, &path).map(|()| None)
        });
        match step {
            Ok(Some(folder)) => open.push(folder),
            Ok(None) => left.gone += 1,
            // Somebody else deleted it first.
            Err(e) if matches!(e.raw_os_error(), Some(2 | 3)) => {}
            Err(e) => {
                level.whole = false;
                left.add(path, e);
            }
        }
    }
    left.message().map_or(Ok(()), Err)
}

fn remove_one(
    expect: &Expect,
    how: Removal,
    warned: bool,
    owner: isize,
    taken: &mut u64,
) -> Result<Option<Binned>, String> {
    let target = Target::open(expect, how, warned)?;
    if how == Removal::Permanent {
        // A link is not walked: `metadata` here describes the link itself.
        if fs::symlink_metadata(&target.real).is_ok_and(|m| m.is_dir()) && holds_drive(&target.real) {
            return Err(HOLDS_DRIVE.to_string());
        }
        return erase(&target).map(|()| None);
    }
    let real = target.real.clone();
    if !can_recycle(&plain(&real), taken) {
        return Err(NO_BIN.to_string());
    }
    recycle(target, owner).map_err(|why| {
        // The shell only says that it failed.
        if can_force(&why) { held_by(&some_files(&real, 1000)).unwrap_or(why) } else { why }
    })
}

/// One shell operation per item, so that one failure does not stop the others.
fn recycle(target: Target, owner: isize) -> Result<Option<Binned>, String> {
    let target = Arc::new(target);
    let shell_path = plain(&target.real);
    let fail = |e: windows::core::Error| match e.code().0 as u32 {
        // Access denied, from Windows itself and from its copy engine.
        0x8007_0005 | 0x8027_0021 | 0x8027_0022 if !is_elevated() => NEEDS_ADMIN.to_string(),
        _ => format!("Windows could not delete it: {}", e.message()),
    };
    let outcome = Arc::new(Mutex::new(Outcome::default()));
    let (performed, aborted, original) = unsafe {
        let operation: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL).map_err(fail)?;
        // Connected elements would take a folder "page_files" along with "page.htm".
        let flags = FOF_NOCONFIRMATION
            | FOF_SILENT
            | FOF_NOERRORUI
            | FOF_NO_CONNECTED_ELEMENTS
            | FOFX_EARLYFAILURE
            | FOF_ALLOWUNDO
            | FOFX_RECYCLEONDELETE;
        operation.SetOperationFlags(flags).map_err(fail)?;
        if owner != 0 {
            operation.SetOwnerWindow(HWND(owner as *mut c_void)).map_err(fail)?;
        }
        let item: IShellItem =
            SHCreateItemFromParsingName(PCWSTR(wide(&shell_path).as_ptr()), None).map_err(fail)?;
        let name = display_path(&item).ok_or("It is not a normal file")?;
        if identity(Path::new(&name), false) != Some(target.id) {
            return Err("Windows reads this name as a different file".to_string());
        }
        let sink: IFileOperationProgressSink =
            Sink { target: target.clone(), name: name.clone(), outcome: outcome.clone() }.into();
        operation.DeleteItem(&item, &sink).map_err(fail)?;
        let performed = operation.PerformOperations();
        (performed, operation.GetAnyOperationsAborted().is_ok_and(|a| a.as_bool()), name)
    };
    let mut outcome = outcome.lock().map_err(|_| "Deleting stopped unexpectedly")?;
    if let Some(why) = outcome.refused {
        return Err(why.to_string());
    }
    if let Some(code) = outcome.failed {
        return Err(fail(code.into()));
    }
    performed.map_err(fail)?;
    if aborted || fs::symlink_metadata(&target.real).is_ok() {
        return Err("Not all of it could be deleted. Something may be in use".to_string());
    }
    let binned = outcome.stored.take().map(|stored| Binned { original, stored });
    if let (Some(binned), Ok(mut own)) = (&binned, OWN.lock()) {
        own.push((binned.clone(), target.id, target.real.clone()));
    }
    Ok(binned)
}

/// What this run of the app moved to the Recycle Bin, and its real path before that. The history is a file that any
/// program can change.
static OWN: Mutex<Vec<(Binned, (u32, u64), PathBuf)>> = Mutex::new(Vec::new());

const NOT_IN_BIN: &str = "It is no longer in the Recycle Bin";

/// The path that a `$I` file of the Recycle Bin gives for its `$R` twin.
fn recorded_path(info: &[u8]) -> Option<OsString> {
    // Version 2, size, time of deletion, then the length of the name and the name.
    if info.get(..8)? != 2u64.to_le_bytes() {
        return None;
    }
    let units = u32::from_le_bytes(info.get(24..28)?.try_into().ok()?) as usize;
    let name = info.get(28..28usize.checked_add(units.checked_mul(2)?)?)?;
    let name: Vec<u16> = name.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    Some(from_wide(&name))
}

/// The `$I` file next to something in the bin, if the bin still holds exactly what was put there.
/// The history is a file anyone can change, so nothing outside a Recycle Bin is ever accepted.
fn bin_record(binned: &Binned) -> Option<PathBuf> {
    let stored = Path::new(&binned.stored);
    let rest = stored.file_name()?.to_str()?.strip_prefix("$R")?;
    let account = stored.parent()?;
    let bin = account.parent()?;
    let is_bin = bin.file_name()?.eq_ignore_ascii_case("$Recycle.Bin")
        && account.file_name()?.to_str()?.starts_with("S-")
        && stored.is_absolute()
        && is_exact_name(stored);
    let same_drive = parts(Path::new(&binned.original))?.starts_with(&parts(bin.parent()?)?);
    if !is_bin || !same_drive {
        return None;
    }
    fs::symlink_metadata(stored).ok()?;
    let info = account.join(format!("$I{rest}"));
    let mut bytes = Vec::new();
    File::open(&info).ok()?.take(64 * 1024 + 28).read_to_end(&mut bytes).ok()?;
    recorded_path(&bytes)?.eq_ignore_ascii_case(&binned.original).then_some(info)
}

pub fn in_bin(binned: &Binned) -> bool {
    bin_record(binned).is_some()
}

/// Moves something from the Recycle Bin back to where it was. Never replaces anything.
/// Only what this run of the app deleted itself goes back into the folders of Windows and programs.
pub fn restore(binned: &Binned) -> Result<(), String> {
    let original = Path::new(&binned.original);
    let info = bin_record(binned).ok_or(NOT_IN_BIN)?;
    if !is_exact_name(original) {
        return Err("Windows cannot safely restore a name that ends in a dot or a space".to_string());
    }
    // Held, so that it cannot be exchanged until it is back.
    let item = OpenOptions::new()
        .access_mode((DELETE | FILE_READ_ATTRIBUTES).0)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
        .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_OPEN_NO_RECALL).0)
        .open(&binned.stored)
        .map_err(describe)?;
    let id = file_id(&item);
    let own = OWN.lock().ok().and_then(|own| own.iter().rfind(|(b, i, _)| b == binned && Some(*i) == id).map(|o| o.2.clone()));
    let allowed = |path: &Path, own: bool| match guard(path) {
        Some((Guard::Never, reason)) => Err(reason.to_string()),
        Some(_) if !own => Err("Open the Recycle Bin of Windows to restore this one".to_string()),
        _ => Ok(()),
    };
    allowed(original, own.is_some())?;
    if fs::symlink_metadata(original).is_ok() {
        return Err("Something with the same name is there already".to_string());
    }
    let folder = original.parent().ok_or(NOT_IN_BIN)?;
    fs::create_dir_all(folder).map_err(|e| format!("Its folder could not be made again: {}", describe(e)))?;
    let folder = fs::canonicalize(folder).map_err(describe)?;
    // A folder that is not empty cannot turn into a link, so until the end there is a file in it that nobody can remove.
    let anchor = folder.join(format!("~loft-{}-{}.tmp", std::process::id(), id.map_or(0, |id| id.1)));
    let held = OpenOptions::new()
        .write(true)
        .create_new(true)
        .access_mode((DELETE | FILE_READ_ATTRIBUTES).0)
        .share_mode(0)
        .custom_flags((FILE_FLAG_DELETE_ON_CLOSE | FILE_FLAG_OPEN_REPARSE_POINT).0)
        .open(&anchor);
    match &held {
        Ok(held) if !is_at(held, &anchor) => return Err(CHANGED.to_string()),
        // Without administrator rights there is nothing to gain from a link, and some folders take folders but no files.
        Err(e) if is_elevated() => return Err(describe(io::Error::new(e.kind(), e.to_string()))),
        _ => {}
    }
    let to = folder.join(original.file_name().ok_or(NOT_IN_BIN)?);
    // Its folder may have turned into a link to another place since.
    allowed(&to, own.is_some_and(|real| real.to_string_lossy().to_lowercase() == to.to_string_lossy().to_lowercase()))?;
    move_open(&item, &to).map_err(describe)?;
    drop(held);
    // Only the note about it is left, which Windows ignores without its twin.
    let _ = fs::remove_file(info);
    Ok(())
}

/// Moves the entry that is open. Neither replaces nor copies, so it happens completely or not at all.
fn move_open(file: &File, to: &Path) -> io::Result<()> {
    let name = wide(to);
    let bytes = std::mem::offset_of!(FILE_RENAME_INFO, FileName) + size_of_val(name.as_slice());
    let mut buf = vec![0u64; bytes.div_ceil(8).max(size_of::<FILE_RENAME_INFO>().div_ceil(8))];
    let info = buf.as_mut_ptr().cast::<FILE_RENAME_INFO>();
    // SAFETY: `buf` is zeroed, aligned, and has room for the name and its closing zero behind the fixed fields.
    unsafe {
        (*info).FileNameLength = (size_of_val(name.as_slice()) - 2) as u32;
        (&raw mut (*info).FileName).cast::<u16>().copy_from_nonoverlapping(name.as_ptr(), name.len());
        SetFileInformationByHandle(HANDLE(file.as_raw_handle()), FileRenameInfo, info.cast(), bytes as u32)
    }
    .map_err(|_| io::Error::last_os_error())
}

/// After how many days Storage Sense clears the Recycle Bin, or `None` when Windows has no schedule for it.
pub fn bin_days() -> Option<u32> {
    const POLICY: &str = r"Software\Policies\Microsoft\Windows\StorageSense";
    const CHOICE: &str = r"Software\Microsoft\Windows\CurrentVersion\StorageSense\Parameters\StoragePolicy";
    let policy = |name| registry_number(HKEY_LOCAL_MACHINE, POLICY, name);
    let choice = |name| registry_number(HKEY_CURRENT_USER, CHOICE, name);
    let days = || choice("256").filter(|_| choice("08") == Some(1));
    bin_schedule(
        policy("AllowStorageSenseGlobal").or_else(|| choice("01")),
        policy("ConfigStorageSenseGlobalCadence").or_else(|| choice("2048")),
        policy("ConfigStorageSenseRecycleBinCleanupThreshold").or_else(days),
    )
}

/// Without a regular run (`cadence` 0 waits for a full drive) nothing can be said about the time.
fn bin_schedule(on: Option<u32>, cadence: Option<u32>, days: Option<u32>) -> Option<u32> {
    days.filter(|&days| days > 0 && on == Some(1) && cadence.is_some_and(|every| every > 0))
}

pub(crate) fn registry_number(root: HKEY, key: &str, value: &str) -> Option<u32> {
    let (mut data, mut len) = (0u32, 4u32);
    let status = unsafe {
        RegGetValueW(
            root,
            PCWSTR(wide(key).as_ptr()),
            PCWSTR(wide(value).as_ptr()),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut data as *mut u32).cast()),
            Some(&mut len),
        )
    };
    status.is_ok().then_some(data)
}

/// Whether the entry fits into the bin: nothing too long, and no more than `room` bytes in total.
fn fits(path: &Path, room: &mut u64) -> bool {
    // The shell deletes for good what has a path of 260 characters or more.
    if path.as_os_str().encode_wide().count() >= 260 {
        return false;
    }
    let Ok(meta) = fs::symlink_metadata(path) else { return false };
    if meta.file_type().is_symlink() {
        return true;
    }
    if !meta.is_dir() {
        let Some(left) = room.checked_sub(meta.len()) else { return false };
        *room = left;
        return true;
    }
    fs::read_dir(path).is_ok_and(|mut entries| entries.all(|e| e.is_ok_and(|e| fits(&e.path(), room))))
}

/// Whether deleting this with [`Removal::Recycle`] can put it in the Recycle Bin.
/// `taken` counts what already goes there at the same time: a full bin drops its oldest things for good.
pub fn can_recycle(path: &Path, taken: &mut u64) -> bool {
    let Ok(real) = fs::canonicalize(path.parent().unwrap_or(path)) else { return false };
    let full = match path.file_name() {
        Some(name) => plain(&real).join(name),
        None => return false,
    };
    let mut root = [0u16; 1024];
    let mut volume = [0u16; 64];
    let ready = unsafe {
        GetVolumePathNameW(PCWSTR(wide(&full).as_ptr()), &mut root).is_ok()
            && GetDriveTypeW(PCWSTR(root.as_ptr())) == DRIVE_FIXED
            && GetVolumeNameForVolumeMountPointW(PCWSTR(root.as_ptr()), &mut volume).is_ok()
    };
    if !ready {
        return false;
    }
    let mut info = SHQUERYRBINFO { cbSize: size_of::<SHQUERYRBINFO>() as u32, ..Default::default() };
    if unsafe { SHQueryRecycleBinW(PCWSTR(root.as_ptr()), &mut info) }.is_err() {
        return false;
    }
    const POLICY: &str = r"Software\Microsoft\Windows\CurrentVersion\Policies\Explorer";
    if [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE]
        .into_iter()
        .any(|hive| registry_number(hive, POLICY, "NoRecycleFiles") == Some(1))
    {
        return false;
    }
    let volume = from_wide(&volume).to_string_lossy().into_owned();
    let Some(guid) = volume.find('{').and_then(|at| volume[at..].split_inclusive('}').next()) else {
        return false;
    };
    let key = format!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\{guid}");
    if registry_number(HKEY_CURRENT_USER, &key, "NukeOnDelete") == Some(1) {
        return false;
    }
    let capacity = match registry_number(HKEY_CURRENT_USER, &key, "MaxCapacity") {
        Some(megabytes) => u64::from(megabytes) << 20,
        None => {
            let mut total = 0;
            if unsafe { GetDiskFreeSpaceExW(PCWSTR(root.as_ptr()), None, Some(&mut total), None) }.is_err() {
                return false;
            }
            // Windows' default is larger than this.
            total / 20
        }
    };
    let mut room = capacity.saturating_sub(*taken);
    let fits = fits(&full, &mut room);
    if fits {
        *taken = capacity.saturating_sub(room);
    }
    fits
}

fn is_elevated() -> bool {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            // Unknown counts as elevated, which only takes the careful route.
            return true;
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut len = 0;
        let read = GetTokenInformation(
            token,
            TokenElevation,
            Some((&mut elevation as *mut TOKEN_ELEVATION).cast()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        );
        let _ = CloseHandle(token);
        read.is_err() || elevation.TokenIsElevated != 0
    }
}

/// Quotes one argument the way Windows programs split their command line.
fn quote(argument: &OsStr) -> OsString {
    let slashes = argument.encode_wide().collect::<Vec<_>>().iter().rev().take_while(|&&c| c == 0x5C).count();
    let mut out = OsString::from("\"");
    out.push(argument);
    out.push("\\".repeat(slashes));
    out.push("\"");
    out
}

/// By its known id: environment variables can be changed by any program.
pub fn system_folder(id: &GUID) -> Result<PathBuf, String> {
    known_folder(id).ok_or_else(|| "A Windows folder could not be found".to_string())
}

fn explorer(prefix: &str, path: &Path) -> Result<(), String> {
    let mut argument = OsString::from(prefix);
    argument.push(quote(path.as_os_str()));
    Command::new(system_folder(&FOLDERID_Windows)?.join("explorer.exe"))
        .raw_arg(argument)
        .spawn()
        .map(drop)
        .map_err(|e| format!("Explorer did not start: {e}"))
}

/// A web page or a place in Windows. Explorer opens it as the signed-in user, also from an elevated window:
/// any program may decide what such an address starts, and that must not run as administrator.
pub fn open_address(address: &str) -> Result<(), String> {
    Command::new(system_folder(&FOLDERID_Windows)?.join("explorer.exe"))
        .arg(address)
        .spawn()
        .map(drop)
        .map_err(|e| format!("Explorer did not start: {e}"))
}

fn shell_execute(verb: Option<PCWSTR>, file: &OsStr, arguments: Option<&OsStr>, mask: u32) -> windows::core::Result<()> {
    let file = wide(file);
    let arguments = arguments.map(wide);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI | mask,
        lpVerb: verb.unwrap_or(PCWSTR::null()),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: arguments.as_ref().map_or(PCWSTR::null(), |a| PCWSTR(a.as_ptr())),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut info) }
}

fn existing(path: &Path) -> Result<fs::Metadata, String> {
    if !is_exact_name(path) {
        return Err("Windows cannot open a name that ends in a dot or a space".to_string());
    }
    fs::symlink_metadata(path).map_err(describe)
}

pub fn open(path: &Path) -> Result<(), String> {
    let is_dir = existing(path)?.file_attributes() & ATTR_DIRECTORY != 0;
    if is_elevated() {
        return explorer("", path);
    }
    let mut target = path.as_os_str().to_owned();
    // Without these, Windows may run "name.exe" next to a folder or file called "name".
    if is_dir {
        target.push("\\");
    }
    let verb = (!is_dir && path.extension().is_none()).then_some(w!("openas"));
    shell_execute(verb, &target, None, 0).map_err(|e| format!("Could not open it: {}", e.message()))
}

/// Shows the entry selected in Explorer.
pub fn reveal(path: &Path) -> Result<(), String> {
    existing(path)?;
    explorer("/select,", path)
}

pub fn open_terminal(path: &Path) -> Result<(), String> {
    let is_dir = existing(path)?.file_attributes() & ATTR_DIRECTORY != 0;
    if is_elevated() {
        return Err("Close the administrator window to open a terminal".to_string());
    }
    let folder = if is_dir { path } else { path.parent().ok_or("It has no folder")? };
    let terminal = system_folder(&FOLDERID_LocalAppData)?.join(r"Microsoft\WindowsApps\wt.exe");
    let mut command = if fs::symlink_metadata(&terminal).is_ok() {
        // "." keeps the folder name out of the command line, where ";" starts another command.
        let mut command = Command::new(terminal);
        command.args(["-d", "."]);
        command
    } else {
        let mut command = Command::new(system_folder(&FOLDERID_System)?.join("cmd.exe"));
        command.creation_flags(CREATE_NEW_CONSOLE);
        command
    };
    command.current_dir(folder).spawn().map(drop).map_err(|e| format!("The terminal did not start: {e}"))
}

/// Call from the window's thread: the dialog lives as long as its message loop.
pub fn show_properties(path: &Path) -> Result<(), String> {
    existing(path)?;
    // Programs can add to this dialog, and would run as administrator.
    if is_elevated() {
        return Err("Close the administrator window to see properties".to_string());
    }
    shell_execute(Some(w!("properties")), path.as_os_str(), None, SEE_MASK_INVOKEIDLIST)
        .map_err(|e| format!("Could not show properties: {}", e.message()))
}

/// Puts the path on the clipboard as text.
pub fn copy_text(path: &Path) -> Result<(), String> {
    const UNICODE_TEXT: u32 = 13;
    let text = wide(path);
    let fail = |e: windows::core::Error| format!("Could not copy: {}", e.message());
    unsafe {
        // The clipboard needs a window as owner. This one is never shown.
        let window = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            None,
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            None,
            None,
        )
        .map_err(fail)?;
        let result = OpenClipboard(Some(window)).map_err(fail).and_then(|()| {
            let put = || -> windows::core::Result<()> {
                EmptyClipboard()?;
                let memory = GlobalAlloc(GMEM_MOVEABLE, size_of_val(text.as_slice()))?;
                let target = GlobalLock(memory).cast::<u16>();
                if target.is_null() {
                    return Err(windows::core::Error::from_thread());
                }
                target.copy_from_nonoverlapping(text.as_ptr(), text.len());
                let _ = GlobalUnlock(memory);
                SetClipboardData(UNICODE_TEXT, Some(HANDLE(memory.0))).map(drop)
            };
            let result = put().map_err(fail);
            let _ = CloseClipboard();
            result
        });
        let _ = DestroyWindow(window);
        result
    }
}

/// Starts this app again as administrator. `Ok(false)` means the user said no.
pub fn restart_elevated(scan: &Path) -> Result<bool, String> {
    let exe = std::env::current_exe().map_err(|e| format!("Could not find this app: {e}"))?;
    let mut arguments = OsString::from("--scan ");
    arguments.push(quote(scan.as_os_str()));
    match shell_execute(Some(w!("runas")), exe.as_os_str(), Some(&arguments), 0) {
        Ok(()) => Ok(true),
        Err(e) if e.code() == ERROR_CANCELLED.to_hresult() => Ok(false),
        Err(e) => Err(format!("Could not restart as administrator: {}", e.message())),
    }
}

#[cfg(test)]
pub(crate) mod testdir {
    use std::fs;
    use std::os::windows::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU32, Ordering};

    /// A folder only this test made; everything a test deletes lives in one.
    pub struct TestDir(pub PathBuf);

    impl TestDir {
        pub fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let nanos = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
            let name = format!("loft_test_{}_{}_{nanos}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
            let path = std::env::temp_dir().join(name);
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        pub fn path(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }

        pub fn file(&self, name: &str, content: &[u8]) -> PathBuf {
            let path = self.path(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, content).unwrap();
            path
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            // std removes junctions themselves and never follows them.
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    pub fn junction(link: &Path, target: &Path) {
        let done = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([link, target])
            .creation_flags(0x0800_0000)
            .output()
            .unwrap();
        assert!(done.status.success(), "mklink failed: {done:?}");
    }
}

#[cfg(test)]
mod tests {
    use super::testdir::{TestDir, junction};
    use super::*;
    use std::ffi::OsString;
    use std::fs;
    use std::os::windows::fs::MetadataExt;
    use std::path::{Path, PathBuf};

    fn seen(path: &Path) -> Expect {
        let meta = fs::symlink_metadata(path).unwrap();
        Expect {
            path: path.into(),
            root: path.parent().unwrap().into(),
            is_dir: meta.file_attributes() & 0x10 != 0,
            size: meta.len(),
            modified: meta.last_write_time() as i64,
        }
    }

    fn gone(path: &Path) -> bool {
        fs::symlink_metadata(path).is_err()
    }

    #[test]
    fn blocked_paths() {
        let env = |name: &str| std::env::var(name).unwrap();
        let drive = env("SystemDrive");
        let win = env("SystemRoot");
        let files = env("ProgramFiles");
        let files86 = env("ProgramFiles(x86)");
        let data = env("ProgramData");
        let profile = env("USERPROFILE");
        let local = env("LOCALAPPDATA");
        let roaming = env("APPDATA");
        let users = Path::new(&profile).parent().unwrap().display().to_string();
        let blocked = [
            format!("{drive}\\"),
            "D:\\".into(),
            r"d:".into(),
            r"\\server\share".into(),
            r"\\server\share\".into(),
            r"\\?\E:\".into(),
            win.clone(),
            win.to_uppercase(),
            format!(r"\\?\{win}\System32\kernel32.dll"),
            format!(r"{win}.\System32"),
            format!(r"{win} \notepad.exe"),
            format!(r"{drive}\Users\..\Windows"),
            format!(r"{drive}/Windows/System32"),
            format!(r"{drive}\PROGRA~1\x"),
            format!(r"{win}::$INDEX_ALLOCATION"),
            files.clone(),
            format!(r"{files}\Some App\app.exe"),
            format!(r"{drive}\PROGRA~1"),
            format!(r"{files86}\x"),
            data.clone(),
            users.clone(),
            profile.clone(),
            format!(r"{users}\Public"),
            format!(r"{users}\SomeoneElse\AppData\Local"),
            format!(r"{profile}\AppData"),
            local.clone(),
            roaming.clone(),
            r"D:\System Volume Information".into(),
            r"D:\system volume information\x".into(),
            r"D:\$Recycle.Bin\S-1-5".into(),
            r"D:\Recovery".into(),
            r"D:\Boot\BCD".into(),
            r"D:\EFI".into(),
            format!(r"{drive}\pagefile.sys"),
            format!(r"{drive}\hiberfil.sys"),
            format!(r"{drive}\swapfile.sys"),
            format!(r"{drive}\bootmgr"),
            r"\\server\share\$RECYCLE.BIN".into(),
            r"relative\file".into(),
            r"C:file".into(),
            r"\Windows".into(),
            r"\\.\PhysicalDrive0".into(),
            r"\\?\GLOBALROOT\Device\x".into(),
            r"D:\a\...".into(),
        ];
        for path in &blocked {
            assert!(guard(Path::new(path)).is_some(), "not guarded: {path}");
        }
        let allowed = [
            r"D:\Games".into(),
            r"D:\Games\Windows".into(),
            r"D:\Program Files\x".into(),
            r"D:\stuff\pagefile.sys".into(),
            r"D:\stuff\Boot".into(),
            r"D:\WindowsOld".into(),
            format!(r"{drive}\Windows.old"),
            format!(r"{data}\Vendor\cache"),
            format!(r"{profile}\Downloads"),
            format!(r"{profile}\Downloads\setup.exe"),
            format!(r"{local}\Temp\x.tmp"),
            format!(r"{roaming}\SomeApp"),
            r"\\server\share\folder".into(),
        ];
        for path in &allowed {
            assert_eq!(guard(Path::new(path)), None, "guarded: {path}");
        }
        let level = |path: String| guard(Path::new(&path)).unwrap().0;
        for path in [&format!("{drive}\\"), &win, &files, &data, &users, &profile, &local, &roaming] {
            assert_eq!(level(path.clone()), Guard::Never, "{path}");
        }
        assert_eq!(level(format!(r"{win}\System32")), Guard::Never);
        for path in [
            format!(r"{win}\notepad.exe"),
            format!(r"\\?\{win}\System32\kernel32.dll"),
            format!(r"{files}\WindowsApps\x"),
            format!(r"{files}\Common Files"),
            format!(r"{data}\Microsoft\x"),
            format!(r"{local}\Microsoft"),
            format!(r"{users}\SomeoneElse"),
            r"D:\Boot\BCD".into(),
        ] {
            assert_eq!(level(path.clone()), Guard::Careful, "{path}");
        }
        assert_eq!(level(format!(r"{files}\Some App\app.exe")), Guard::Program);
        assert_eq!(level(format!(r"{drive}\PROGRA~1\Some App")), Guard::Program);
    }

    #[test]
    fn links_into_protected_folders() {
        let dir = TestDir::new();
        let link = dir.path("win");
        junction(&link, Path::new(&std::env::var("SystemRoot").unwrap()));
        // The link may go, but nothing reached through it may.
        assert_eq!(guard(&link), None);
        assert!(guard(&link.join("System32")).is_some());
        assert!(guard(&link.join("notepad.exe")).is_some());
    }

    #[test]
    fn deletes_permanently_and_recycles() {
        let dir = TestDir::new();
        for how in [Removal::Permanent, Removal::Recycle] {
            let file = dir.file("loft_test_file.txt", b"hello");
            dir.file(r"loft_test_folder\inner\a.txt", b"a");
            let folder = dir.path("loft_test_folder");
            assert!(can_recycle(&file, &mut 0));
            let removed = remove(&[seen(&file), seen(&folder)], how, false, 0).unwrap();
            assert_eq!(removed.failed, []);
            assert_eq!(removed.done, [file.clone(), folder.clone()]);
            assert!(gone(&file) && gone(&folder));
        }
    }

    #[test]
    fn restores_from_the_bin() {
        let dir = TestDir::new();
        let file = dir.file(r"loft_test_sub\note.txt", b"hello");
        dir.file(r"loft_test_tree\inner\a.txt", b"a");
        let tree = dir.path("loft_test_tree");
        let removed = remove(&[seen(&file), seen(&tree)], Removal::Recycle, false, 0).unwrap();
        assert_eq!(removed.failed, []);
        let bin: Vec<Binned> = removed.bin.into_iter().map(|b| b.expect("a place in the bin")).collect();
        assert!(bin.iter().all(in_bin));

        // Its place is taken: nothing is replaced, and it stays in the bin.
        fs::write(&file, "newer").unwrap();
        assert!(restore(&bin[0]).unwrap_err().contains("already"));
        assert!(in_bin(&bin[0]) && fs::read(&file).unwrap() == b"newer");
        // The folder it was in is gone as well.
        fs::remove_dir_all(file.parent().unwrap()).unwrap();
        for binned in &bin {
            restore(binned).unwrap();
            assert!(!in_bin(binned));
            assert_eq!(restore(binned), Err(NOT_IN_BIN.to_string()));
        }
        assert_eq!(fs::read(&file).unwrap(), b"hello");
        assert_eq!(fs::read(tree.join(r"inner\a.txt")).unwrap(), b"a");
        assert_eq!(fs::read_dir(file.parent().unwrap()).unwrap().count(), 1, "no helper file stays");

        let removed = remove(&[seen(&file)], Removal::Permanent, false, 0).unwrap();
        assert_eq!(removed.bin, [None]);
    }

    #[test]
    fn restores_only_what_the_bin_recorded() {
        let dir = TestDir::new();
        let file = dir.file("loft_test_real.txt", b"1");
        let binned = remove(&[seen(&file)], Removal::Recycle, false, 0).unwrap().bin.remove(0).unwrap();
        let elsewhere = Binned { original: dir.path("other.txt").into(), ..binned.clone() };
        let outside = dir.file(r"$Recycle.Bin\S-1\$Rabc.txt", b"1");
        let forged = Binned { stored: outside.clone().into(), ..binned.clone() };
        let plain = Binned { stored: dir.file("plain.txt", b"1").into(), ..binned.clone() };
        for bad in [&elsewhere, &forged, &plain] {
            assert_eq!(restore(bad), Err(NOT_IN_BIN.to_string()));
        }
        assert!(outside.exists() && gone(&dir.path("other.txt")));
        restore(&binned).unwrap();
        for info in [&b""[..], &[2, 0, 0, 0, 0, 0, 0, 0], &[0xFF; 40]] {
            assert_eq!(recorded_path(info), None);
        }
    }

    #[test]
    fn only_a_running_schedule_counts() {
        assert_eq!(bin_schedule(Some(1), Some(7), Some(30)), Some(30));
        for (on, cadence, days) in [
            (Some(0), Some(7), Some(30)),
            (None, Some(7), Some(30)),
            (Some(1), Some(0), Some(30)),
            (Some(1), None, Some(30)),
            (Some(1), Some(7), Some(0)),
            (Some(1), Some(7), None),
        ] {
            assert_eq!(bin_schedule(on, cadence, days), None);
        }
    }

    #[test]
    fn takes_only_the_item_asked_for() {
        let dir = TestDir::new();
        for how in [Removal::Permanent, Removal::Recycle] {
            let page = dir.file("loft_test_page.htm", b"<p>");
            let beside = dir.file(r"loft_test_page_files\image.txt", b"keep me");
            assert_eq!(remove(&[seen(&page)], how, false, 0).unwrap().failed, []);
            assert!(gone(&page) && beside.exists());
        }
    }

    #[test]
    fn keeps_exact_names() {
        use std::os::windows::ffi::OsStringExt;
        let dir = TestDir::new();
        let name = OsString::from_wide(&[0x6B, 0xD800, 0x6C]);
        let odd = dir.0.join(&name);
        fs::write(&odd, "x").unwrap();
        let removed = remove(&[seen(&odd)], Removal::Permanent, false, 0).unwrap();
        assert_eq!(removed.failed, []);
        assert!(gone(&odd));
        // A name ending in a dot would reach its neighbour without the dot.
        let neighbour = dir.file("keep", b"important");
        let mut dotted = PathBuf::from(format!(r"\\?\{}", neighbour.display()));
        dotted.set_file_name("keep.");
        fs::write(&dotted, "important").unwrap();
        let mut expect = seen(&neighbour);
        expect.path = dir.path("keep.");
        let removed = remove(std::slice::from_ref(&expect), Removal::Recycle, false, 0).unwrap();
        assert!(removed.done.is_empty() && can_force(&removed.failed[0].1));
        assert!(neighbour.exists() && dotted.exists());
        let meta = fs::symlink_metadata(&dotted).unwrap();
        (expect.size, expect.modified) = (meta.len(), meta.last_write_time() as i64);
        assert_eq!(remove(&[expect], Removal::Permanent, false, 0).unwrap().failed, []);
        assert!(neighbour.exists() && gone(&dotted));
    }

    #[test]
    fn deletes_what_windows_makes_hard() {
        let dir = TestDir::new();
        let locked = dir.file(r"tree\read only", b"1");
        let mut permissions = fs::metadata(&locked).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&locked, permissions).unwrap();
        // Much longer than 260 characters.
        let mut deep = PathBuf::from(format!(r"\\?\{}", dir.path("tree").display()));
        for _ in 0..40 {
            deep.push("a long folder name");
        }
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join("ends in a dot."), "1").unwrap();
        // Open in another program that does not mind.
        let shared = dir.file(r"tree\shared", b"1");
        let holder = fs::File::open(&shared).unwrap();
        let removed = remove(&[seen(&dir.path("tree"))], Removal::Permanent, false, 0).unwrap();
        drop(holder);
        assert_eq!(removed.failed, []);
        assert!(gone(&dir.path("tree")));
    }

    #[test]
    #[ignore = "needs an administrator"]
    fn deletes_what_permissions_lock_out() {
        assert!(is_elevated());
        let dir = TestDir::new();
        dir.file(r"tree\sub\locked", b"1");
        // What Windows does with its own files: another owner, and rights for nobody else.
        for arguments in [["/setowner", "*S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464", "/T"], ["/inheritance:r", "/deny", "*S-1-1-0:(OI)(CI)F"]] {
            let done = Command::new("icacls").arg(dir.path("tree")).args(arguments).output().unwrap();
            assert!(done.status.success(), "{done:?}");
        }
        assert!(fs::remove_dir_all(dir.path("tree")).is_err());
        let removed = remove(&[seen(&dir.path("tree"))], Removal::Permanent, false, 0).unwrap();
        assert_eq!(removed.failed, []);
        assert!(gone(&dir.path("tree")));
    }

    #[test]
    fn deletes_around_a_locked_file_and_says_so() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = TestDir::new();
        let locked = dir.file(r"tree\sub\locked", b"1");
        let free = dir.file(r"tree\sub\free", b"1");
        dir.file(r"tree\other\free", b"1");
        let holder = fs::OpenOptions::new().read(true).share_mode(1).open(&locked).unwrap();
        let removed = remove(&[seen(&dir.path("tree"))], Removal::Permanent, false, 0).unwrap();
        drop(holder);
        assert!(removed.done.is_empty());
        assert_eq!(removed.failed[0].1, "1 item in it could not be deleted, the rest is gone. It is in use");
        assert!(locked.exists() && gone(&free) && gone(&dir.path(r"tree\other")));
    }

    #[test]
    fn names_the_program_that_uses_a_file() {
        let dir = TestDir::new();
        let busy = dir.path("loft_test_busy.exe");
        let system = PathBuf::from(std::env::var("SystemRoot").unwrap()).join("System32");
        fs::copy(system.join("ping.exe"), &busy).unwrap();
        let mut child = Command::new(&busy)
            .args(["-n", "60", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .creation_flags(0x0800_0000)
            .spawn()
            .unwrap();
        // Windows cannot say anything about a program that is still starting.
        std::thread::sleep(std::time::Duration::from_millis(500));
        let results = [Removal::Permanent, Removal::Recycle].map(|how| remove(&[seen(&busy)], how, false, 0).unwrap());
        child.kill().unwrap();
        child.wait().unwrap();
        // Windows lets a running program move to the bin, but never deletes it for good.
        assert!(results[0].failed[0].1.starts_with("It is in use by "), "{:?}", results[0].failed);
        assert!(!can_force(&results[0].failed[0].1));
    }

    #[test]
    fn restores_into_programs_only_what_it_deleted_itself() {
        let dir = TestDir::new();
        let file = dir.file("loft_test_forged.txt", b"1");
        let binned = remove(&[seen(&file)], Removal::Recycle, false, 0).unwrap().bin.remove(0).unwrap();
        // A forged note in the bin and in the history, that would put a file into a program.
        let target = PathBuf::from(std::env::var("ProgramFiles").unwrap()).join(r"Loft test\forged.dll");
        let name: Vec<u16> = wide(&target);
        let mut info = [2u64.to_le_bytes(), 1u64.to_le_bytes(), 0u64.to_le_bytes()].concat();
        info.extend((name.len() as u32).to_le_bytes());
        info.extend(name.iter().flat_map(|c| c.to_le_bytes()));
        let note = bin_record(&binned).unwrap();
        let before = fs::read(&note).unwrap();
        fs::write(&note, info).unwrap();
        let forged = Binned { original: target.clone().into(), ..binned.clone() };
        if in_bin(&forged) {
            assert!(restore(&forged).unwrap_err().contains("Recycle Bin of Windows"));
            assert!(gone(&target));
        }
        fs::write(&note, before).unwrap();
        restore(&binned).unwrap();
    }

    #[test]
    fn refuses_what_changed_since_the_scan() {
        let dir = TestDir::new();
        let grown = dir.file("grown", b"1");
        let expect_grown = seen(&grown);
        fs::write(&grown, b"12345").unwrap();
        let folder = dir.file("became_folder", b"1");
        let expect_folder = seen(&folder);
        fs::remove_file(&folder).unwrap();
        fs::create_dir(&folder).unwrap();
        let touched = dir.file("touched", b"1");
        let mut expect_touched = seen(&touched);
        expect_touched.modified -= 1;
        let missing = dir.file("missing", b"1");
        let expect_missing = seen(&missing);
        fs::remove_file(&missing).unwrap();
        let good = dir.file("good", b"1");
        let items = [expect_grown, expect_folder, expect_touched, expect_missing, seen(&good)];
        let removed = remove(&items, Removal::Permanent, false, 0).unwrap();
        assert_eq!(removed.done, std::slice::from_ref(&good));
        assert_eq!(removed.failed.len(), 4);
        assert!(grown.exists() && folder.is_dir() && touched.exists() && gone(&good));
    }

    #[test]
    fn a_folder_swapped_for_a_link_is_left_alone() {
        let dir = TestDir::new();
        let kept = dir.file(r"current\build\kept.txt", b"keep me");
        dir.file(r"scanned\old\build\a.txt", b"a");
        let mut expect = seen(&dir.path(r"scanned\old\build"));
        expect.root = dir.path("scanned");
        fs::remove_dir_all(dir.path(r"scanned\old")).unwrap();
        junction(&dir.path(r"scanned\old"), &dir.path("current"));
        for how in [Removal::Permanent, Removal::Recycle] {
            let removed = remove(std::slice::from_ref(&expect), how, false, 0).unwrap();
            assert_eq!(removed.failed, [(expect.path.clone(), CHANGED.to_string())]);
            assert!(kept.exists());
        }
        // A link above the scanned folder is how the user got there.
        let mut above = seen(&dir.path(r"scanned\old\build\kept.txt"));
        above.root = dir.path(r"scanned\old");
        assert_eq!(remove(&[above], Removal::Permanent, false, 0).unwrap().failed, []);
        assert!(!kept.exists());
    }

    #[test]
    fn what_is_opened_through_a_link_is_not_deleted() {
        let dir = TestDir::new();
        let kept = dir.file(r"target\kept.txt", b"keep me");
        // As when a folder turns into a link after its names were read.
        junction(&dir.path("turned"), &dir.path("target"));
        let real = fs::canonicalize(&dir.0).unwrap();
        assert!(open_to_delete(&real.join(r"turned\kept.txt"), false).is_err());
        assert!(open_to_delete(&real.join(r"target\kept.txt"), false).is_ok() && kept.exists());
    }

    #[test]
    fn blocked_items_are_reported_and_left() {
        let notepad = PathBuf::from(std::env::var("SystemRoot").unwrap()).join("notepad.exe");
        // Deliberately wrong expectations: even a broken guard could not get past the size check.
        let expect = Expect { path: notepad.clone(), root: notepad.parent().unwrap().into(), is_dir: true, size: 0, modified: 0 };
        let removed = remove(&[expect], Removal::Permanent, false, 0).unwrap();
        assert_eq!(removed.failed, [(notepad.clone(), guard(&notepad).unwrap().1.to_string())]);
    }

    #[test]
    fn removing_a_junction_leaves_its_target() {
        let dir = TestDir::new();
        let kept = dir.file(r"target\kept.txt", b"keep me");
        for how in [Removal::Permanent, Removal::Recycle] {
            let link = dir.path("loft_test_link");
            junction(&link, &dir.path("target"));
            let removed = remove(&[seen(&link)], how, false, 0).unwrap();
            assert_eq!(removed.failed, []);
            assert!(gone(&link) && kept.exists());
            // Also when the link sits inside the folder that goes.
            fs::create_dir(dir.path("loft_test_outer")).unwrap();
            junction(&dir.path(r"loft_test_outer\inner"), &dir.path("target"));
            let removed = remove(&[seen(&dir.path("loft_test_outer"))], how, false, 0).unwrap();
            assert_eq!(removed.failed, []);
            assert_eq!(fs::read(&kept).unwrap(), b"keep me");
        }
    }

    #[test]
    fn sees_a_drive_inside_a_folder() {
        let dir = TestDir::new();
        let drive = std::env::var("SystemDrive").unwrap() + "\\";
        let mut volume = [0u16; 64];
        unsafe { GetVolumeNameForVolumeMountPointW(PCWSTR(wide(&drive).as_ptr()), &mut volume).unwrap() };
        fs::create_dir(dir.path("outer")).unwrap();
        let link = dir.path(r"outer\drive");
        junction(&link, Path::new(&from_wide(&volume)));
        // Only looks: nothing here may ever try to delete through this link.
        let (found, itself) = (holds_drive(&dir.path("outer")), is_mount_point(&link));
        fs::remove_dir(&link).unwrap();
        assert!(found && itself);
        assert!(!holds_drive(&dir.0));
    }

    #[test]
    fn a_locked_file_does_not_stop_the_others() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = TestDir::new();
        let locked = dir.file("locked", b"1");
        let free = dir.file("free", b"1");
        let items = [seen(&locked), seen(&free)];
        let holder = fs::OpenOptions::new().read(true).share_mode(0).open(&locked).unwrap();
        let removed = remove(&items, Removal::Permanent, false, 0).unwrap();
        drop(holder);
        assert_eq!(removed.done, std::slice::from_ref(&free));
        assert_eq!(removed.failed.len(), 1);
        assert!(locked.exists());
    }

    #[test]
    fn only_what_fits_goes_to_the_bin() {
        let dir = TestDir::new();
        dir.file(r"folder\a", b"123");
        dir.file(r"folder\b", b"456");
        let folder = dir.path("folder");
        assert!(fits(&folder, &mut 6));
        assert!(!fits(&folder, &mut 5));
        let deep = folder.join("x".repeat(200)).join("y".repeat(100));
        fs::create_dir_all(&deep).unwrap();
        assert!(!fits(&folder, &mut 1000), "a path too long for the bin");
        assert!(!can_recycle(Path::new(r"\\localhost\no-such-share\file"), &mut 0));
        let mut taken = 0;
        let small = dir.path(r"folder\a");
        assert!(can_recycle(&small, &mut taken) && taken == 3);
        assert!(!can_recycle(&small, &mut u64::MAX.clone()), "the bin is full of what went before");
    }

    #[test]
    fn quotes_arguments() {
        assert_eq!(quote(r"C:\".as_ref()), r#""C:\\""#);
        assert_eq!(quote(r"D:\a b".as_ref()), r#""D:\a b""#);
    }
}
