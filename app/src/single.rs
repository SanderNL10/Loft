//! One window: a second start brings up the running one and leaves.

use std::cell::Cell;
use std::ffi::c_void;
use std::time::Duration;

use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, LPARAM, LRESULT, WAIT_ABANDONED, WAIT_OBJECT_0, WPARAM,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, ChangeWindowMessageFilterEx, CreateWindowExW, DefWindowProcW, DestroyWindow, FindWindowExW,
    GetLastActivePopup, GetWindowThreadProcessId, HWND_MESSAGE, IsIconic, MSGFLT_ALLOW, RegisterClassW, SMTO_ABORTIFHUNG,
    SW_RESTORE, SendMessageTimeoutW, SetForegroundWindow, ShowWindow, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WNDCLASSW,
};
use windows::core::{PCWSTR, w};

use crate::win;

const MUTEX: PCWSTR = w!("Local\\Loft-one-window");
const CLASS: PCWSTR = w!("LoftOneWindow");
/// Carries no data: any program may send it, and all it can do is show the window.
const SHOW: u32 = WM_APP + 1;

thread_local!(static HELD: Cell<Option<(HANDLE, HWND)>> = const { Cell::new(None) });

/// False when the running copy came to the front, so this one can go. On any trouble it opens anyway.
pub fn claim() -> bool {
    let mut mutex = take(MUTEX, 0);
    // The other one may still be starting or closing, as after an update, so give it a moment.
    for _ in 0..50 {
        if mutex.is_some() || show_running() {
            break;
        }
        mutex = take(MUTEX, 100);
    }
    match mutex {
        Some(mutex) => hold(mutex),
        None if show_running() => return false,
        None => {}
    }
    true
}

/// Takes the place back after `release`, if it is still free.
pub fn retake() {
    if HELD.get().is_none()
        && let Some(mutex) = take(MUTEX, 0)
    {
        hold(mutex);
    }
}

/// Lets the next start open its own window. Call on the thread that claimed.
pub fn release() {
    let Some((mutex, window)) = HELD.take() else { return };
    unsafe {
        let _ = DestroyWindow(window);
        let _ = ReleaseMutex(mutex);
        let _ = CloseHandle(mutex);
    }
}

/// The mutex when it is now ours, which includes one left behind by a crash.
fn take(name: PCWSTR, wait: u32) -> Option<HANDLE> {
    // Fails with "access denied" when the running copy is an administrator: that counts as taken.
    let Ok(mutex) = (unsafe { CreateMutexW(None, true, name) }) else {
        std::thread::sleep(Duration::from_millis(wait.into()));
        return None;
    };
    if unsafe { GetLastError() } != ERROR_ALREADY_EXISTS {
        return Some(mutex);
    }
    if matches!(unsafe { WaitForSingleObject(mutex, wait) }, WAIT_OBJECT_0 | WAIT_ABANDONED) {
        return Some(mutex);
    }
    unsafe {
        let _ = CloseHandle(mutex);
    }
    None
}

/// Keeps the mutex and opens the hidden window that later starts talk to.
fn hold(mutex: HANDLE) {
    let window = unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default().into();
        let class = WNDCLASSW { lpfnWndProc: Some(listen), hInstance: instance, lpszClassName: CLASS, ..Default::default() };
        // Fails the second time, when the class is already there.
        RegisterClassW(&class);
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            CLASS,
            None,
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(instance),
            None,
        )
    }
    .unwrap_or_default();
    // Windows would otherwise drop the message of a normal copy when this one is an administrator.
    unsafe {
        let _ = ChangeWindowMessageFilterEx(window, SHOW, MSGFLT_ALLOW, None);
    }
    HELD.set(Some((mutex, window)));
}

/// Asks the running copy to show itself. It has to do that itself, as it may have more rights than this one.
fn show_running() -> bool {
    unsafe {
        let Ok(window) = FindWindowExW(Some(HWND_MESSAGE), None, CLASS, None) else { return false };
        let mut process = 0;
        GetWindowThreadProcessId(window, Some(&mut process));
        // Only the program the user just started may hand over the foreground.
        let _ = AllowSetForegroundWindow(process);
        let mut shown = 0usize;
        let sent = SendMessageTimeoutW(window, SHOW, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, 1000, Some(&mut shown));
        sent.0 != 0 && shown == 1
    }
}

unsafe extern "system" fn listen(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if message != SHOW {
        return unsafe { DefWindowProcW(window, message, wparam, lparam) };
    }
    let main = HWND(win::hwnd() as *mut c_void);
    if main.is_invalid() {
        return LRESULT(0);
    }
    unsafe {
        if IsIconic(main).as_bool() {
            let _ = ShowWindow(main, SW_RESTORE);
        }
        // An open dialog of Windows is what has to get the focus, not the window behind it.
        let _ = SetForegroundWindow(GetLastActivePopup(main));
    }
    LRESULT(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_one_holder_until_it_lets_go_or_dies() {
        const NAME: PCWSTR = w!("Local\\Loft-test-one-window");
        let mine = take(NAME, 0).expect("free at first");
        // A mutex can be taken twice by its own thread, so the second start is another thread.
        let other = || std::thread::spawn(|| take(NAME, 0).is_some()).join().unwrap();
        assert!(!other());
        unsafe {
            ReleaseMutex(mine).unwrap();
            CloseHandle(mine).unwrap();
        }
        // This thread ends still owning it, as a crash would.
        assert!(other());
        assert!(take(NAME, 0).is_some());
    }
}
