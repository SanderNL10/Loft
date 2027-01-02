//! The few things Windows has to be asked for directly.

use std::ffi::{OsString, c_void};
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;

use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromRect};
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
use windows::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, SetDefaultDllDirectories};
use windows::Win32::System::SystemServices::{
    PROCESS_MITIGATION_REDIRECTION_TRUST_POLICY, PROCESS_MITIGATION_REDIRECTION_TRUST_POLICY_0,
};
use windows::Win32::System::Threading::{GetCurrentThreadId, ProcessRedirectionTrustPolicy, SetProcessMitigationPolicy};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FileOpenDialog, FileSaveDialog, IFileDialog, ITaskbarList3, SIGDN_FILESYSPATH,
    TBPF_INDETERMINATE, TBPF_NOPROGRESS, TaskbarList,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumThreadWindows, GetWindowTextW, SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    SystemParametersInfoW,
};
use windows::core::{BOOL, PCWSTR, w};

/// Windows loads its own parts only from its own folder. Otherwise a planted DLL next to this exe, as in Downloads, would run.
/// The linker flag in `.cargo/config.toml` does the same for what is loaded before `main`.
pub fn only_system_dlls() {
    let _ = unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) };
}

/// As administrator, folder links made by programs without those rights are not followed. They could otherwise send
/// what Loft deletes, restores or saves to another place. Older Windows 10 does not know this, so `ops` checks too.
pub fn only_trusted_links() {
    let policy = PROCESS_MITIGATION_REDIRECTION_TRUST_POLICY {
        Anonymous: PROCESS_MITIGATION_REDIRECTION_TRUST_POLICY_0 { Flags: 1 },
    };
    let _ = unsafe { SetProcessMitigationPolicy(ProcessRedirectionTrustPolicy, (&raw const policy).cast(), size_of_val(&policy)) };
}

/// Runs `f` with COM ready, as the shell expects. Only for worker threads.
pub fn with_com<R>(f: impl FnOnce() -> R) -> R {
    let ready = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
    let result = f();
    if ready {
        unsafe { CoUninitialize() };
    }
    result
}

/// The app's window, or 0 before it exists. Call on the interface thread.
pub fn hwnd() -> isize {
    unsafe extern "system" fn find(window: HWND, out: LPARAM) -> BOOL {
        let mut title = [0u16; 16];
        let len = unsafe { GetWindowTextW(window, &mut title) };
        if String::from_utf16_lossy(&title[..len.max(0) as usize]) != "Loft" {
            return true.into();
        }
        unsafe { *(out.0 as *mut isize) = window.0 as isize };
        false.into()
    }
    let mut found = 0isize;
    unsafe {
        let _ = EnumThreadWindows(GetCurrentThreadId(), Some(find), LPARAM(&raw mut found as isize));
    }
    found
}

/// Shadow, round corners and a quiet border for a window that draws its own title bar.
/// Windows 10 does not know the corners and the border color, which is fine.
pub fn round_frame(window: isize) {
    let window = HWND(window as *mut c_void);
    let dark = BOOL(1);
    let corners = DWMWCP_ROUND;
    // #46464a written the Windows way, blue first.
    let border: u32 = 0x004a_4646;
    let shadow = MARGINS { cyBottomHeight: 1, ..Default::default() };
    unsafe {
        let _ = DwmSetWindowAttribute(window, DWMWA_USE_IMMERSIVE_DARK_MODE, (&raw const dark).cast(), 4);
        let _ = DwmSetWindowAttribute(window, DWMWA_WINDOW_CORNER_PREFERENCE, (&raw const corners).cast(), 4);
        let _ = DwmSetWindowAttribute(window, DWMWA_BORDER_COLOR, (&raw const border).cast(), 4);
        let _ = DwmExtendFrameIntoClientArea(window, &shadow);
    }
}

/// Progress on the taskbar button: a share, busy without one, or nothing.
pub fn taskbar(progress: Option<Option<f32>>) {
    thread_local!(static BUTTON: Option<ITaskbarList3> =
        unsafe { CoCreateInstance(&TaskbarList, None, CLSCTX_ALL) }.ok());
    let window = HWND(hwnd() as *mut c_void);
    BUTTON.with(|button| {
        let Some(button) = button.as_ref().filter(|_| !window.is_invalid()) else { return };
        // Cosmetic, so a failure changes nothing.
        unsafe {
            let _ = match progress {
                Some(Some(share)) => button.SetProgressValue(window, (share.clamp(0.0, 1.0) * 1000.0) as u64, 1000),
                Some(None) => button.SetProgressState(window, TBPF_INDETERMINATE),
                None => button.SetProgressState(window, TBPF_NOPROGRESS),
            };
        }
    });
}

/// The "Animation effects" switch of Windows.
pub fn animations_on() -> bool {
    let mut on = BOOL(1);
    let asked = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some((&raw mut on).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    asked.is_err() || on.as_bool()
}

/// The place of last time, as far as the screens of today allow. `None` when it is on no screen at all.
pub fn place([x, y, width, height]: [i32; 4]) -> Option<[i32; 4]> {
    if width < 200 || height < 200 {
        return None;
    }
    let right = x.saturating_add(width);
    let bottom = y.saturating_add(30);
    let bar = RECT { left: x.saturating_add(60), top: y, right: right.saturating_sub(60), bottom };
    let close = RECT { left: right.saturating_sub(50), top: y, right, bottom };
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    let reachable = unsafe {
        let screen = MonitorFromRect(&bar, MONITOR_DEFAULTTONULL);
        if screen.is_invalid() || !GetMonitorInfoW(screen, &mut info).as_bool() {
            return None;
        }
        !MonitorFromRect(&close, MONITOR_DEFAULTTONULL).is_invalid()
    };
    let work = info.rcWork;
    if reachable && height <= work.bottom - work.top {
        return Some([x, y, width, height]);
    }
    Some(fitted([x, y, width, height], [work.left, work.top, work.right, work.bottom]))
}

/// Shrinks and moves a window so that all of it is inside `left, top, right, bottom`.
fn fitted([x, y, width, height]: [i32; 4], [left, top, right, bottom]: [i32; 4]) -> [i32; 4] {
    let width = width.min(right - left);
    let height = height.min(bottom - top);
    [x.min(right - width).max(left), y.min(bottom - height).max(top), width, height]
}

/// So that messages of `--shot` can be read in the terminal that started the app.
pub fn attach_console() {
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

fn chosen(dialog: &IFileDialog, owner: isize) -> Option<PathBuf> {
    let owner = (owner != 0).then_some(HWND(owner as *mut c_void));
    unsafe {
        dialog.Show(owner).ok()?;
        let name = dialog.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = PathBuf::from(OsString::from_wide(name.as_wide()));
        CoTaskMemFree(Some(name.0 as *const c_void));
        Some(path)
    }
}

/// Call on a thread of its own: it blocks until the user is done.
pub fn pick_folder(owner: isize) -> Option<PathBuf> {
    with_com(|| unsafe {
        let dialog: IFileDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL).ok()?;
        let options = dialog.GetOptions().ok()?;
        dialog.SetOptions(options | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM).ok()?;
        chosen(&dialog, owner)
    })
}

/// Call on a thread of its own: it blocks until the user is done.
pub fn pick_csv(owner: isize, name: &str) -> Option<PathBuf> {
    let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
    with_com(|| unsafe {
        let dialog: IFileDialog = CoCreateInstance(&FileSaveDialog, None, CLSCTX_ALL).ok()?;
        dialog.SetFileTypes(&[COMDLG_FILTERSPEC { pszName: w!("CSV files"), pszSpec: w!("*.csv") }]).ok()?;
        dialog.SetDefaultExtension(w!("csv")).ok()?;
        dialog.SetFileName(PCWSTR(name.as_ptr())).ok()?;
        chosen(&dialog, owner)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_from_a_bigger_screen_fits() {
        let work = [0, 0, 1920, 1040];
        assert_eq!(fitted([0, 0, 3840, 2160], work), [0, 0, 1920, 1040]);
        assert_eq!(fitted([1500, 900, 1180, 760], work), [740, 280, 1180, 760]);
        assert_eq!(fitted([-2000, 100, 800, 600], [-1920, 0, 0, 1040]), [-1920, 100, 800, 600]);
    }
}
