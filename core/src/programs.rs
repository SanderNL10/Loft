//! Which programs and games are installed, and where, to say what a folder belongs to.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RegCloseKey, RegEnumKeyExW,
    RegGetValueW, RegOpenKeyExW,
};
use windows::core::{PCWSTR, PWSTR};

use crate::ops::{self, Guard, from_wide, parts, wide};
use crate::text;

/// Far more than any PC has. The lists come from files and keys that every program can write.
const MOST: usize = 10_000;
const LONGEST_NAME: usize = 80;

/// What installed it, and so what removes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Store {
    Windows,
    Steam,
    Epic,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Program {
    pub name: String,
    /// Empty when unknown.
    pub publisher: String,
    pub store: Store,
    /// Its folder, as `ops::parts` gives it. Empty when unknown.
    place: Vec<String>,
    /// Empty when unknown, just like the day it was installed.
    pub version: String,
    pub installed: String,
    /// When Steam last started it, in seconds since 1970. 0 when unknown.
    pub played: i64,
}

impl Program {
    /// Whether this is its own folder, and not something in it.
    pub(crate) fn is_at(&self, path: &[String]) -> bool {
        self.place == path
    }
}

#[derive(Debug, Default)]
pub struct Programs {
    list: Vec<Program>,
    /// Steam names many folders after the number of a game.
    steam: HashMap<u32, String>,
}

/// One line of ordinary text, or nothing.
fn clean(text: &str) -> Option<String> {
    text::clean(text, LONGEST_NAME)
}

/// Only letters and digits, without a version or "(x64)" at the end: "Blender 4.2" is "blender".
fn plain(name: &str) -> String {
    let name = name.split('(').next().unwrap_or(name).to_lowercase();
    let is_version = |w: &str| w.trim_start_matches('v').starts_with(|c: char| c.is_ascii_digit());
    // The first word is never a version: "7-Zip", "2048".
    let words = name.split_whitespace().enumerate().take_while(|(i, w)| *i == 0 || !is_version(w));
    words.flat_map(|(_, w)| w.chars()).filter(|c| c.is_alphanumeric()).collect()
}

impl Programs {
    /// Reads the registry and the lists of Steam and Epic. Touches the disk, so it belongs on a worker.
    pub fn load() -> Self {
        let mut all = Self::default();
        let guard = ops::guard_by_name();
        all.read_registry(&guard);
        all.read_steam();
        all.read_epic(&guard);
        all
    }

    fn add(&mut self, name: &str, publisher: &str, store: Store, folder: Option<&Path>) -> Option<&mut Program> {
        let name = clean(name).filter(|_| self.list.len() < MOST)?;
        let place = folder.and_then(parts).filter(|p| p.len() > 1).unwrap_or_default();
        let publisher = clean(publisher).unwrap_or_default();
        self.list.push(Program { name, publisher, store, place, version: String::new(), installed: String::new(), played: 0 });
        self.list.last_mut()
    }

    fn read_registry(&mut self, guard: &impl Fn(&Path) -> Option<ops::Guarded>) {
        const KEYS: [(HKEY, &str); 3] = [
            (HKEY_LOCAL_MACHINE, r"Software\Microsoft\Windows\CurrentVersion\Uninstall"),
            (HKEY_LOCAL_MACHINE, r"Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall"),
            (HKEY_CURRENT_USER, r"Software\Microsoft\Windows\CurrentVersion\Uninstall"),
        ];
        // A program that claims all of Windows or Program Files would explain everything wrongly.
        let own = |folder: &Path| parts(folder).is_some_and(|p| p.len() > 1) && guard(folder).is_none_or(|g| g.0 == Guard::Program);
        for (root, key) in KEYS {
            for name in subkeys(root, key) {
                let key = format!(r"{key}\{name}");
                let text = |value| registry_text(root, &key, value);
                let Some(name) = text("DisplayName") else { continue };
                let folder = text("InstallLocation").map(|t| PathBuf::from(t.trim().trim_matches('"'))).filter(|f| own(f));
                let folder = folder.or_else(|| {
                    // Many installers leave out the folder, but point at an icon in it.
                    let icon = text("DisplayIcon")?;
                    let icon = icon.trim().trim_matches('"').split(",").next()?.trim_matches('"').to_string();
                    let folder = Path::new(&icon).parent()?.to_path_buf();
                    // Not the shared icons of Steam and of Windows' own installer.
                    (own(&folder) && icon.to_lowercase().ends_with(".exe") && !icon.contains("Package Cache")).then_some(folder)
                });
                let is_steam = folder.as_ref().is_some_and(|f| f.to_string_lossy().to_lowercase().contains(r"\steamapps\"));
                let store = if is_steam { Store::Steam } else { Store::Windows };
                let Some(program) = self.add(&name, &text("Publisher").unwrap_or_default(), store, folder.as_deref()) else { continue };
                program.version = text("DisplayVersion").and_then(|v| clean(&v)).unwrap_or_default();
                // "20240703"
                let date = text("InstallDate").filter(|d| d.len() == 8).and_then(|d| d.parse::<u32>().ok());
                program.installed = date.and_then(|d| text::day(d / 10_000, d / 100 % 100, d % 100)).unwrap_or_default();
            }
        }
    }

    fn read_steam(&mut self) {
        let Some(steam) = registry_text(HKEY_LOCAL_MACHINE, r"Software\WOW6432Node\Valve\Steam", "InstallPath") else { return };
        let main = PathBuf::from(steam).join("steamapps");
        let listed = read_text(&main.join("libraryfolders.vdf")).unwrap_or_default();
        let mut libraries: Vec<PathBuf> = pairs(&listed)
            .filter(|(key, _)| key == "path")
            .map(|(_, path)| PathBuf::from(path).join("steamapps"))
            .collect();
        libraries.push(main);
        libraries.sort();
        libraries.dedup();
        for library in libraries {
            for entry in fs::read_dir(&library).into_iter().flatten().flatten().take(MOST) {
                let name = entry.file_name().to_string_lossy().to_lowercase();
                if name.starts_with("appmanifest_") && name.ends_with(".acf") {
                    if let Some(text) = read_text(&entry.path()) {
                        self.add_steam_game(&library, &text);
                    }
                }
            }
        }
    }

    fn add_steam_game(&mut self, library: &Path, manifest: &str) {
        let field = |wanted: &str| pairs(manifest).find(|(key, _)| key == wanted).map(|(_, value)| value);
        let Some(name) = field("name").and_then(|n| clean(&n)) else { return };
        if let Some(id) = field("appid").and_then(|id| id.parse().ok()) {
            self.steam.insert(id, name.clone());
        }
        let folder = field("installdir").map(|dir| library.join("common").join(dir));
        let played = field("lastplayed").and_then(|t| t.parse().ok()).unwrap_or(0);
        if let Some(game) = self.add(&name, "", Store::Steam, folder.as_deref()) {
            game.played = played;
        }
    }

    fn read_epic(&mut self, guard: &impl Fn(&Path) -> Option<ops::Guarded>) {
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct Manifest {
            display_name: String,
            install_location: PathBuf,
        }
        let Some(data) = std::env::var_os("ProgramData") else { return };
        let folder = PathBuf::from(data).join(r"Epic\EpicGamesLauncher\Data\Manifests");
        for entry in fs::read_dir(folder).into_iter().flatten().flatten().take(MOST) {
            let Some(text) = read_text(&entry.path()) else { continue };
            let Ok(game) = serde_json::from_str::<Manifest>(&text) else { continue };
            if guard(&game.install_location).is_none_or(|g| g.0 == Guard::Program) {
                let _ = self.add(&game.display_name, "", Store::Epic, Some(&game.install_location));
            }
        }
    }

    /// The program that this lower-case path is part of.
    pub(crate) fn owner(&self, path: &[String]) -> Option<&Program> {
        let ours = self.list.iter().filter(|p| !p.place.is_empty() && path.starts_with(&p.place));
        // Steam games are in the registry too, but only Steam knows when they were played.
        ours.max_by_key(|p| (p.place.len(), p.played))
    }

    /// Whether nothing is known, such as before the lists are read.
    pub(crate) fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    /// The program that a file like "ChromeSetup.exe" installs, when it is on this PC.
    pub(crate) fn installed_by(&self, installer: &str) -> Option<&Program> {
        let wanted = plain(installer);
        // "chrome" of Google is "Google Chrome".
        let maker = |p: &Program| plain(p.publisher.split_whitespace().next().unwrap_or_default());
        self.list.iter().filter(|_| wanted.len() >= 3).find(|p| {
            let name = plain(&p.name);
            name == wanted || name.strip_prefix(&maker(p)).is_some_and(|rest| rest == wanted)
        })
    }

    /// The program or publisher that a folder is named after, for the settings programs keep.
    pub(crate) fn named(&self, folder: &str) -> Option<&str> {
        let wanted = plain(folder);
        if wanted.len() < 3 {
            return None;
        }
        let by_name = self.list.iter().find(|p| plain(&p.name) == wanted).map(|p| p.name.as_str());
        by_name.or_else(|| self.list.iter().find(|p| plain(&p.publisher) == wanted).map(|p| p.publisher.as_str()))
    }

    /// Like `named`, and "Firefox" of Mozilla is "Mozilla Firefox".
    pub(crate) fn product(&self, folder: &str) -> Option<&str> {
        self.installed_by(folder).map(|p| p.name.as_str()).or_else(|| self.named(folder))
    }

    pub(crate) fn has_steam_games(&self) -> bool {
        !self.steam.is_empty()
    }

    pub(crate) fn steam_game(&self, id: &str) -> Option<&str> {
        self.steam.get(&id.parse().ok()?).map(String::as_str)
    }

    #[cfg(test)]
    pub(crate) fn sample() -> Self {
        let mut all = Self::default();
        all.add("Blender 4.2", "Blender Foundation", Store::Windows, Some(Path::new(r"C:\Program Files\Blender Foundation\Blender 4.2")));
        all.add("Discord", "Discord Inc.", Store::Windows, None);
        all.add("Rocket League", "", Store::Epic, Some(Path::new(r"D:\Epic\rocketleague")));
        let manifest = "\"AppState\"\n{\n\t\"appid\"\t\t\"730\"\n\t\"name\"\t\t\"Counter-Strike 2\"\n\t\"installdir\"\t\t\"Counter-Strike Global Offensive\"\n\t\"LastPlayed\"\t\t\"1000000000\"\n}";
        all.add_steam_game(Path::new(r"D:\SteamLibrary\steamapps"), manifest);
        all
    }
}

/// The `"key" "value"` lines of a file of Steam.
fn pairs(text: &str) -> impl Iterator<Item = (String, String)> + '_ {
    text.lines().filter_map(|line| {
        let mut quoted = line.split('"');
        let (key, value) = (quoted.nth(1)?, quoted.nth(1)?);
        Some((key.to_lowercase(), value.replace(r"\\", r"\")))
    })
}

fn read_text(path: &Path) -> Option<String> {
    let mut bytes = Vec::new();
    File::open(path).ok()?.take(1 << 20).read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn subkeys(root: HKEY, key: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut open = HKEY::default();
    unsafe {
        if RegOpenKeyExW(root, PCWSTR(wide(key).as_ptr()), None, KEY_READ, &mut open) != ERROR_SUCCESS {
            return names;
        }
        for at in 0..MOST as u32 {
            // The longest name a key can have, and the zero.
            let mut name = [0u16; 256];
            let mut len = name.len() as u32;
            if RegEnumKeyExW(open, at, Some(PWSTR(name.as_mut_ptr())), &mut len, None, None, None, None) != ERROR_SUCCESS {
                break;
            }
            names.push(from_wide(&name).to_string_lossy().into_owned());
        }
        let _ = RegCloseKey(open);
    }
    names
}

fn registry_text(root: HKEY, key: &str, value: &str) -> Option<String> {
    let mut data = [0u16; 2048];
    let mut len = size_of_val(&data) as u32;
    let status = unsafe {
        RegGetValueW(
            root,
            PCWSTR(wide(key).as_ptr()),
            PCWSTR(wide(value).as_ptr()),
            RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ,
            None,
            Some(data.as_mut_ptr().cast()),
            Some(&mut len),
        )
    };
    status.is_ok().then(|| from_wide(&data).to_string_lossy().into_owned()).filter(|t| !t.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_owner_of_a_path() {
        let all = Programs::sample();
        let owner = |path: &str| all.owner(&parts(Path::new(path)).unwrap()).map(|p| (p.name.as_str(), p.store));
        assert_eq!(
            owner(r"C:\Program Files\Blender Foundation\Blender 4.2\blender.exe"),
            Some(("Blender 4.2", Store::Windows))
        );
        assert_eq!(
            owner(r"d:\steamlibrary\steamapps\common\Counter-Strike Global Offensive\game\csgo"),
            Some(("Counter-Strike 2", Store::Steam))
        );
        assert_eq!(owner(r"D:\Epic"), None);
        assert_eq!(all.steam_game("730"), Some("Counter-Strike 2"));
    }

    #[test]
    fn matches_folder_names() {
        let all = Programs::sample();
        assert_eq!(all.named("discord"), Some("Discord"));
        assert_eq!(all.named("Blender"), Some("Blender 4.2"));
        assert_eq!(all.named("Blender Foundation"), Some("Blender Foundation"));
        let by = |name: &str| all.installed_by(name).map(|p| p.name.as_str());
        assert_eq!((by("discord"), by("blender"), by("4.2"), by("foundation")), (Some("Discord"), Some("Blender 4.2"), None, None));
        assert_eq!((all.named("disc"), all.named("a")), (None, None));
        assert_eq!((plain("7-Zip 26.06 (x64)"), plain("2048")), ("7zip".to_string(), "2048".to_string()));
    }

    #[test]
    fn survives_broken_lists() {
        let mut all = Programs::default();
        for text in ["", "\"", "\"name\" \"", "\"name\"\t\"\u{7}\"", "\"appid\" \"x\"\n\"name\" \"y\""] {
            all.add_steam_game(Path::new(r"D:\s"), text);
        }
        assert_eq!((all.list.len(), all.steam.len()), (1, 0));
        // Reads this PC, whatever it has.
        Programs::load();
    }
}
