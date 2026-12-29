//! Makes the portable exe a normal Windows app: found in Start and search, and listed under Installed apps.

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use loft_core::updater::CURRENT_VERSION;
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, WIN32_ERROR};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile};
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_DWORD, REG_SZ, REG_VALUE_TYPE, RRF_RT_REG_SZ, RegDeleteTreeW, RegGetValueW, RegSetKeyValueW,
};
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
use windows::Win32::UI::WindowsAndMessaging::{MB_ICONINFORMATION, MB_ICONWARNING, MessageBoxW};
use windows::core::{Interface, PCWSTR, w};

use crate::win;

const APPS: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Loft";
/// Lets Win+R and the shell find it by name.
const PATHS: &str = r"Software\Microsoft\Windows\CurrentVersion\App Paths\Loft.exe";

fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}

fn shortcut() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("APPDATA")?).join(r"Microsoft\Windows\Start Menu\Programs\Loft.lnk"))
}

/// Builds and tests must not take the place of the real app.
fn is_build(exe: &Path) -> bool {
    let path = exe.to_string_lossy().to_lowercase();
    path.contains(r"\target\") || path.contains(r"\target-arm64\")
}

/// Runs at every start on a thread of its own, because the exe may have moved or been updated.
pub fn register() {
    let Ok(exe) = std::env::current_exe() else { return };
    if is_build(&exe) {
        return;
    }
    std::thread::spawn(move || {
        if let Err(why) = win::with_com(|| write_all(&exe)) {
            crate::state::ui(move |s| s.toast(&format!("Loft could not be added to the Start menu: {why}")));
        }
    });
}

fn write_all(exe: &Path) -> Result<(), String> {
    let link = shortcut().ok_or("the folder was not found")?;
    let folder = exe.parent().ok_or("the folder was not found")?;
    let icon = format!("\"{}\",0", exe.display());
    if link.exists() && text(APPS, "DisplayIcon").as_ref() == Some(&icon) && text(APPS, "DisplayVersion").as_deref() == Some(CURRENT_VERSION) {
        return Ok(());
    }
    write_shortcut(&link, exe, folder).map_err(|e| e.message())?;
    let size = fs::metadata(exe).map_or(0, |m| (m.len() / 1024) as u32);
    let set = |name, value: &OsStr| set_text(APPS, name, value);
    set_text(PATHS, "", exe.as_os_str())
        .and_then(|()| set_text(PATHS, "Path", folder.as_os_str()))
        .and_then(|()| set("DisplayName", "Loft".as_ref()))
        .and_then(|()| set("DisplayIcon", icon.as_ref()))
        .and_then(|()| set("Publisher", "Kite Software".as_ref()))
        .and_then(|()| set("InstallLocation", folder.as_os_str()))
        .and_then(|()| set("UninstallString", format!("\"{}\" --uninstall", exe.display()).as_ref()))
        .and_then(|()| set("URLInfoAbout", "https://github.com/SanderNL10/Loft".as_ref()))
        .and_then(|()| set_value(APPS, "EstimatedSize", REG_DWORD, &size.to_le_bytes()))
        .and_then(|()| set_value(APPS, "NoModify", REG_DWORD, &1u32.to_le_bytes()))
        .and_then(|()| set_value(APPS, "NoRepair", REG_DWORD, &1u32.to_le_bytes()))
        // Last, because it marks the rest as done.
        .and_then(|()| set("DisplayVersion", CURRENT_VERSION.as_ref()))
        .map_err(|e| e.to_string())
}

fn write_shortcut(link: &Path, exe: &Path, folder: &Path) -> windows::core::Result<()> {
    let (exe, folder, link) = (wide(exe), wide(folder), wide(link));
    unsafe {
        let shell: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        shell.SetPath(PCWSTR(exe.as_ptr()))?;
        shell.SetWorkingDirectory(PCWSTR(folder.as_ptr()))?;
        shell.SetDescription(w!("See what takes up space on your drives"))?;
        shell.SetIconLocation(PCWSTR(exe.as_ptr()), 0)?;
        shell.cast::<IPersistFile>()?.Save(PCWSTR(link.as_ptr()), true)
    }
}

fn result(code: WIN32_ERROR) -> io::Result<()> {
    if code.is_ok() { Ok(()) } else { Err(io::Error::from_raw_os_error(code.0 as i32)) }
}

fn set_value(key: &str, name: &str, kind: REG_VALUE_TYPE, data: &[u8]) -> io::Result<()> {
    let (key, name) = (wide(key), wide(name));
    result(unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            PCWSTR(key.as_ptr()),
            PCWSTR(name.as_ptr()),
            kind.0,
            Some(data.as_ptr().cast()),
            data.len() as u32,
        )
    })
}

fn set_text(key: &str, name: &str, value: &OsStr) -> io::Result<()> {
    let bytes: Vec<u8> = wide(value).into_iter().flat_map(u16::to_le_bytes).collect();
    set_value(key, name, REG_SZ, &bytes)
}

fn text(key: &str, name: &str) -> Option<String> {
    let (key, name) = (wide(key), wide(name));
    let mut buffer = [0u16; 1024];
    let mut size = size_of_val(&buffer) as u32;
    let read = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(key.as_ptr()),
            PCWSTR(name.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buffer.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    let used = (size as usize / 2).saturating_sub(1).min(buffer.len());
    read.is_ok().then(|| String::from_utf16_lossy(&buffer[..used]))
}

fn remove_all() -> io::Result<()> {
    if let Some(link) = shortcut()
        && let Err(e) = fs::remove_file(link)
        && e.kind() != io::ErrorKind::NotFound
    {
        return Err(e);
    }
    for key in [PATHS, APPS] {
        let key = wide(key);
        let code = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(key.as_ptr())) };
        if code != ERROR_FILE_NOT_FOUND {
            result(code)?;
        }
    }
    Ok(())
}

/// What Uninstall under Installed apps runs. The exe is the user's own file, so it stays.
pub fn uninstall() {
    let exe = std::env::current_exe().unwrap_or_default();
    let (text, icon) = match remove_all() {
        Ok(()) => (
            format!("Loft is gone from the Start menu and Installed apps.\n\nTo remove it completely, delete this file:\n{}", exe.display()),
            MB_ICONINFORMATION,
        ),
        Err(e) => (format!("Loft could not be removed completely: {e}"), MB_ICONWARNING),
    };
    let text = wide(text);
    unsafe { MessageBoxW(None, PCWSTR(text.as_ptr()), w!("Loft"), icon) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_are_not_registered() {
        assert!(is_build(Path::new(r"C:\repo\Target\release\Loft.exe")));
        assert!(is_build(Path::new(r"C:\repo\target-arm64\x\dist\Loft.exe")));
        assert!(!is_build(Path::new(r"C:\Users\me\Downloads\Loft.exe")));
    }

    #[test]
    fn writes_a_shortcut() {
        let folder = std::env::temp_dir();
        let link = folder.join(format!("loft_link_{}.lnk", std::process::id()));
        let exe = std::env::current_exe().unwrap();
        win::with_com(|| write_shortcut(&link, &exe, &folder)).unwrap();
        let written = fs::read(&link).unwrap();
        fs::remove_file(&link).unwrap();
        assert_eq!(written[..4], [0x4C, 0, 0, 0]);
    }
}
