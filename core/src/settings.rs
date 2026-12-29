//! What the app remembers between runs.

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub on_disk: bool,
    /// On by default since 1.0.1. The new name leaves behind the old default that 1.0.0 wrote to every file.
    #[serde(rename = "fast_scan")]
    pub always_fast: bool,
    pub check_updates: bool,
    /// Hours that something stays in Recently Deleted.
    pub keep_deleted: u32,
    /// Animations, on top of the Windows setting for them.
    pub effects: bool,
    pub sounds: bool,
    /// Position and size: x, y, width, height.
    pub window: Option<[i32; 4]>,
    pub maximized: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            on_disk: true,
            always_fast: true,
            check_updates: true,
            keep_deleted: 24,
            effects: true,
            sounds: true,
            window: None,
            maximized: false,
        }
    }
}

fn file() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("APPDATA")?).join(r"Loft\settings.json"))
}

pub fn load() -> Settings {
    file().map_or_else(Settings::default, |path| load_from(&path))
}

pub fn save(settings: &Settings) -> io::Result<()> {
    let path = file().ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
    save_to(&path, settings)
}

fn load_from(path: &Path) -> Settings {
    let mut text = Vec::new();
    // A real file is tiny, so anything past this is broken and fails to parse.
    let read = fs::File::open(path).and_then(|f| f.take(64 * 1024).read_to_end(&mut text));
    read.ok().and_then(|_| serde_json::from_slice(&text).ok()).unwrap_or_default()
}

fn save_to(path: &Path, settings: &Settings) -> io::Result<()> {
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    let part = path.with_extension(format!("json.{}", std::process::id()));
    let written = fs::write(&part, serde_json::to_vec_pretty(settings)?).and_then(|()| fs::rename(&part, path));
    if written.is_err() {
        let _ = fs::remove_file(&part);
    }
    written
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::testdir::TestDir;

    #[test]
    fn broken_files_give_defaults() {
        let dir = TestDir::new();
        assert_eq!(load_from(&dir.path("none.json")), Settings::default());
        for bad in ["", "{", "[1]", "{\"on_disk\": 3}", "\0\0\0"] {
            assert_eq!(load_from(&dir.file("bad.json", bad.as_bytes())), Settings::default(), "{bad:?}");
        }
    }

    #[test]
    fn files_of_the_first_version_get_the_fast_scan() {
        let dir = TestDir::new();
        let old = load_from(&dir.file("old.json", br#"{"always_fast": false, "sounds": false}"#));
        assert_eq!((old.always_fast, old.keep_deleted, old.sounds), (true, 24, false));
    }

    #[test]
    fn round_trip() {
        let dir = TestDir::new();
        let path = dir.path(r"new folder\settings.json");
        let settings = Settings {
            on_disk: false,
            always_fast: false,
            check_updates: false,
            keep_deleted: 168,
            effects: false,
            sounds: false,
            window: Some([-5, 0, 800, 600]),
            maximized: true,
        };
        save_to(&path, &settings).unwrap();
        save_to(&path, &settings).unwrap();
        assert_eq!(load_from(&path), settings);
        assert_eq!(std::fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
    }
}
