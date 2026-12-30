//! What a folder is, judged by what is in it, and what a file is, judged by its name and what is next to it.
//! Uses only the scan, so it is quick and touches no disk.

use std::collections::{HashMap, HashSet};

use crate::index::{Index, NodeId, flags};
use crate::kinds::{KINDS, Kind};
use crate::known::{Answer, Fact, Verdict};

/// Enough to recognize anything, and quick for a folder with a million files.
const MOST_CHILDREN: usize = 5_000;
const MOST_ENTRIES: usize = 20_000;

/// The names in a folder, in lower case.
struct Inside<'a> {
    index: &'a Index,
    all: HashMap<String, NodeId>,
}

impl<'a> Inside<'a> {
    fn new(index: &'a Index, folder: NodeId) -> Self {
        let children = index.children(folder).iter().take(MOST_CHILDREN);
        Self { index, all: children.map(|&id| (index.name(id).to_lowercase(), id)).collect() }
    }

    fn has(&self, name: &str) -> bool {
        self.all.contains_key(name)
    }

    fn any(&self, names: &[&str]) -> bool {
        names.iter().any(|n| self.has(n))
    }

    fn ends(&self, end: &str) -> bool {
        self.all.keys().any(|n| n.ends_with(end))
    }

    fn folder(&self, name: &str) -> Option<Inside<'a>> {
        let id = *self.all.get(name)?;
        self.index.is_folder(id).then(|| Inside::new(self.index, id))
    }

    fn folders(&self) -> impl Iterator<Item = NodeId> + '_ {
        // The largest say the most, and a game has only a few at the top.
        let mut ids: Vec<NodeId> = self.all.values().copied().filter(|&id| self.index.is_folder(id)).collect();
        ids.sort_by_key(|&id| (std::cmp::Reverse(self.index.weight(id)), id));
        ids.into_iter().take(12)
    }
}

/// What a game or app was made with. Looks a little deeper, because many keep that one or two folders down.
pub fn made_with(index: &Index, folder: NodeId) -> Option<&'static str> {
    fn look(inside: &Inside, deeper: u8) -> Option<&'static str> {
        let has = |names: &[&str]| inside.any(names);
        if has(&["unityplayer.dll", "globalgamemanagers", "gameassembly.dll"]) {
            return Some("Unity");
        }
        if inside.folder("content").is_some_and(|c| c.has("paks")) || has(&["ue4prereqsetup_x64.exe", "ueprereqsetup_x64.exe"]) {
            return Some("Unreal Engine");
        }
        if has(&["gameinfo.gi"]) {
            return Some("Source 2");
        }
        if has(&["gameinfo.txt"]) {
            return Some("Source");
        }
        if has(&["data.win"]) {
            return Some("GameMaker");
        }
        if has(&["renpy"]) {
            return Some("Ren'Py");
        }
        if has(&["rgss301.dll", "rgss300.dll", "rgss202e.dll", "rgss104e.dll"]) || inside.folder("js").is_some_and(|j| j.any(&["rpg_core.js", "rmmz_core.js"])) {
            return Some("RPG Maker");
        }
        if inside.ends(".pck") && inside.ends(".exe") {
            return Some("Godot");
        }
        if inside.folder("resources").is_some_and(|r| r.any(&["app.asar", "electron.asar"])) {
            return Some("Electron");
        }
        if has(&["qt6core.dll", "qt5core.dll"]) {
            return Some("Qt");
        }
        if deeper == 0 {
            return None;
        }
        inside.folders().find_map(|id| look(&Inside::new(inside.index, id), deeper - 1))
    }
    look(&Inside::new(index, folder), 2)
}

/// The languages and tools of a project, most telling first.
fn project(inside: &Inside) -> Option<&'static str> {
    let has = |names: &[&str]| inside.any(names);
    if inside.ends(".uproject") {
        return Some("an Unreal Engine project");
    }
    if has(&["projectsettings"]) && has(&["assets"]) {
        return Some("a Unity project");
    }
    if has(&["project.godot"]) {
        return Some("a Godot project");
    }
    if has(&["cargo.toml"]) {
        return Some("a Rust project");
    }
    if has(&["pubspec.yaml"]) {
        return Some("a Flutter project");
    }
    if has(&["settings.gradle", "settings.gradle.kts"]) && has(&["app"]) {
        return Some("an Android project");
    }
    if has(&["pom.xml", "build.gradle", "build.gradle.kts"]) {
        return Some("a Java project");
    }
    if inside.ends(".sln") || inside.ends(".slnx") || inside.ends(".csproj") || inside.ends(".vcxproj") {
        return Some("a Visual Studio project");
    }
    if has(&["go.mod"]) {
        return Some("a Go project");
    }
    if has(&["package.json"]) {
        return Some("a JavaScript project");
    }
    if has(&["pyproject.toml", "requirements.txt", "setup.py"]) {
        return Some("a Python project");
    }
    if has(&["composer.json"]) {
        return Some("a PHP project");
    }
    if has(&["cmakelists.txt"]) {
        return Some("a C++ project");
    }
    // Many keep the code one folder down.
    has(&[".git"]).then(|| {
        let below = inside.folders().find_map(|id| project(&Inside::new(inside.index, id)));
        below.unwrap_or("a project with Git")
    })
}

/// "the show" and how many episodes, when several names have "S01E02" in them.
fn series(inside: &Inside) -> Option<(String, usize)> {
    let mut shows: HashMap<String, usize> = HashMap::new();
    for name in inside.all.keys() {
        if let Some(show) = episode(name) {
            *shows.entry(show).or_default() += 1;
        }
    }
    shows.into_iter().filter(|(_, n)| *n > 1).max_by_key(|(show, n)| (*n, std::cmp::Reverse(show.clone())))
}

/// The part before "s01e02", or `None` when there is no such mark.
fn episode(name: &str) -> Option<String> {
    let bytes = name.as_bytes();
    let digits = |from: usize| bytes[from.min(bytes.len())..].iter().take_while(|b| b.is_ascii_digit()).count();
    for at in 0..bytes.len() {
        if bytes[at] != b's' || at > 0 && bytes[at - 1].is_ascii_alphanumeric() {
            continue;
        }
        let season = digits(at + 1);
        let e = at + 1 + season;
        if (1..=2).contains(&season) && bytes.get(e) == Some(&b'e') && (1..=3).contains(&digits(e + 1)) {
            let show: String = name[..at].chars().map(|c| if matches!(c, '.' | '_') { ' ' } else { c }).collect();
            return Some(show.trim_matches([' ', '-', '[', '(']).to_string());
        }
    }
    None
}

/// The first letter of every word as a capital.
pub(crate) fn title(text: &str) -> String {
    let word = |w: &str| {
        let mut letters = w.chars();
        letters.next().map_or_else(String::new, |c| c.to_uppercase().chain(letters).collect())
    };
    text.split_whitespace().map(word).collect::<Vec<_>>().join(" ")
}

/// Names that phones, cameras and Windows give by themselves.
fn is_camera_name(name: &str) -> bool {
    ["img_", "img-", "vid_", "vid-", "pxl_", "dsc_", "dscn", "dscf", "mvimg_", "gopr", "dji_", "whatsapp image", "whatsapp video"]
        .iter()
        .any(|start| name.starts_with(start))
}

fn is_screenshot_name(name: &str) -> bool {
    ["screenshot", "schermafbeelding", "schermopname", "screen recording", "bildschirmfoto", "capture d'écran", "captura de pantalla"]
        .iter()
        .any(|start| name.starts_with(start))
}

/// A folder that what is in it gives away. `None` when it could be anything.
pub fn folder(index: &Index, id: NodeId) -> Option<Answer> {
    use Verdict::{About, Leave, Setting};
    let inside = Inside::new(index, id);
    let has = |names: &[&str]| inside.any(names);
    let answer = |verdict, text: &str| Some(Answer::new(verdict, text).from("what is inside"));

    if index.files(id) == 0 && !index.has(id, flags::DENIED | flags::LINK) {
        return answer(About, if index.folders(id) == 0 { "An empty folder." } else { "Only empty folders are in here." });
    }
    if has(&["ntuser.dat"]) {
        return answer(Leave, "Everything of one Windows account: its files, settings and programs' data.");
    }
    // Things of all kinds end up in these, so one of them says nothing about the rest.
    if ["downloads", "desktop", "documents", "users"].contains(&index.name(id).to_lowercase().as_str()) {
        return None;
    }
    let whole = |a: Option<Answer>| a.map(Answer::whole);
    if has(&["level.dat"]) && has(&["region", "db", "data", "playerdata"]) {
        return whole(answer(Leave, "A Minecraft world. Deleting it loses everything built in it."));
    }
    if has(&["manifest.db"]) && has(&["info.plist", "status.plist"]) {
        return whole(answer(Setting, "A backup of an iPhone or iPad. Remove it in iTunes or Apple Devices."));
    }
    if has(&["places.sqlite"]) || has(&["login data"]) && has(&["history", "bookmarks", "preferences"]) {
        return whole(answer(Leave, "The profile of a browser, with its bookmarks, history and saved passwords."));
    }
    if inside.ends(".vmx") || inside.ends(".vbox") || has(&["virtual hard disks"]) {
        return whole(answer(Leave, "A virtual machine. Deleting it deletes everything in that machine."));
    }
    if has(&["sources"]) && has(&["bootmgr", "boot"]) && has(&["setup.exe"]) {
        return answer(About, "The files to install Windows with. You can download them again from Microsoft.");
    }
    if has(&["windows"]) && has(&["users"]) && has(&["program files"]) {
        return answer(About, "A whole Windows drive, such as a backup or an older PC. Look in its Users folder for files of yours first.");
    }
    if has(&["dcim"]) {
        return answer(About, "The memory of a phone or camera. These photos may be the only copies.");
    }
    if has(&["steamapps"]) {
        return answer(Setting, "A Steam library. Remove it in Steam, Settings, Storage.");
    }
    if let Some(what) = project(&inside) {
        let git = if has(&[".git"]) { "" } else { " It has no Git history, so this may be the only copy." };
        return Some(Answer::new(About, format!("The source of {what}.{git}")).from("what is inside").whole());
    }
    if has(&["setup.exe", "install.exe"]) && (inside.ends(".cab") || inside.ends(".msi") || has(&["autorun.inf"])) {
        return answer(About, "The files of an installer. After installing, you usually do not need them anymore.");
    }
    if let Some((show, n)) = series(&inside) {
        let show = if show.is_empty() { "a series".to_string() } else { title(&show) };
        return Some(Answer::new(About, format!("{n} episodes of {show}.")).from("the names of the files"));
    }
    let engine = made_with(index, id);
    if inside.ends(".exe") && (inside.ends(".dll") || engine.is_some()) {
        let what = match engine {
            Some("Unity" | "Unreal Engine" | "Source" | "Source 2" | "GameMaker" | "Ren'Py" | "RPG Maker" | "Godot") => "game",
            _ => "program",
        };
        let text = format!("A {what} that is not in the list of installed programs. It may work without installing, and then deleting the folder removes it.");
        let mut found = Answer::new(About, text).from("what is inside").whole();
        found.facts.extend(engine.map(|e| Fact::new("Made with", e)));
        return Some(found);
    }
    let projects: Vec<String> = inside.folders().filter(|&f| project(&Inside::new(index, f)).is_some()).map(|f| format!("“{}”", index.name(f))).collect();
    if let [first, second, rest @ ..] = projects.as_slice() {
        let text = match rest.first() {
            Some(third) => format!("Projects, such as {first}, {second} and {third}."),
            None => format!("The projects {first} and {second}."),
        };
        return Some(Answer::new(About, text).from("what is inside"));
    }
    let names = inside.all.keys();
    let (mut camera, mut screens, mut files) = (0, 0, 0);
    for name in names {
        files += 1;
        camera += usize::from(is_camera_name(name));
        screens += usize::from(is_screenshot_name(name));
    }
    if files >= 4 && camera * 2 > files {
        return answer(About, "Photos and videos of a phone or camera. These may be the only copies.");
    }
    if files >= 4 && screens * 2 > files {
        return answer(About, "Screenshots and recordings of a screen.");
    }
    None
}

/// "Mostly videos, 92% of the space." For a folder that nothing else explains.
pub fn mostly(index: &Index, id: NodeId) -> Option<Answer> {
    let mix = index.mix(id);
    let total: u64 = mix.iter().fold(0, |sum, &n| sum.saturating_add(n));
    let mut kinds: Vec<(Kind, u64)> = KINDS.into_iter().map(|k| (k, mix[k as usize])).filter(|k| k.1 > 0).collect();
    kinds.sort_by_key(|k| std::cmp::Reverse(k.1));
    let name = |kind: Kind| match kind {
        Kind::Video => "videos",
        Kind::Image => "pictures",
        Kind::Audio => "music and sound",
        Kind::Archive => "archives and disc images",
        Kind::App => "programs and installers",
        Kind::System => "parts of programs",
        Kind::Document => "documents",
        Kind::Code => "code and data",
        Kind::Game => "game files and 3D models",
        Kind::Other => "other files",
    };
    let share = |n: u64| (n as f64 * 100.0 / total.max(1) as f64).round() as u64;
    let text = match kinds.as_slice() {
        [] => return None,
        [(one, _)] => format!("Only {}.", name(*one)),
        [(one, n), ..] if share(*n) >= 99 => format!("Almost only {}.", name(*one)),
        [(one, n), ..] if share(*n) >= 70 => format!("Mostly {}, {}% of the space.", name(*one), share(*n)),
        [(one, a), (two, b), ..] => format!("A mix of {} ({}%) and {} ({}%).", name(*one), share(*a), name(*two), share(*b)),
    };
    Some(Answer::new(Verdict::About, text).from("what is inside"))
}

const ARCHIVES: &[&str] = &["zip", "7z", "rar", "tar", "gz", "tgz", "xz"];

/// A file whose name, or what is next to it, says more than its type.
pub fn file(index: &Index, id: NodeId) -> Option<Answer> {
    let name = index.name(id).to_lowercase();
    let (stem, ext) = name.rsplit_once('.')?;
    if ARCHIVES.contains(&ext) {
        let stem = stem.strip_suffix(".tar").unwrap_or(stem);
        let folder = index.children(index.parent(id)).iter().take(MOST_CHILDREN).copied().find(|&other| {
            // What came out of it is at least about as large.
            index.is_folder(other) && index.size(other) >= index.size(id) / 10 * 9 && index.files(other) > 0 && index.os_name(other).to_string_lossy().eq_ignore_ascii_case(stem)
        })?;
        let text = format!("It looks unpacked already: the folder “{}” is next to it. Then you do not need both.", index.name(folder));
        return Some(Answer::new(Verdict::Likely, text).from("the folder next to it"));
    }
    if is_screenshot_name(&name) {
        return Some(Answer::new(Verdict::About, "A screenshot or a recording of a screen.").from("its name"));
    }
    if is_camera_name(&name) {
        return Some(Answer::new(Verdict::About, "A photo or video of a phone or camera. This may be the only copy.").from("its name"));
    }
    None
}

/// When something inside last changed, as a FILETIME. `None` for a folder with too much in it to tell quickly.
pub fn newest(index: &Index, folder: NodeId) -> Option<i64> {
    let (mut newest, mut seen) = (index.modified(folder), 0usize);
    let mut stack = vec![folder];
    while let Some(folder) = stack.pop() {
        for &id in index.children(folder) {
            seen += 1;
            if seen > MOST_ENTRIES {
                return None;
            }
            newest = newest.max(index.modified(id));
            if index.is_folder(id) {
                stack.push(id);
            }
        }
    }
    Some(newest)
}

/// Words that installers put in their names, and that are not part of the program's.
const INSTALLER_WORDS: &[&str] = &[
    "setup", "install", "installer", "x64", "x86", "win", "win64", "win32", "windows", "amd64", "arm64", "64bit", "32bit", "64", "bit",
    "latest", "stable", "release", "portable", "full", "offline", "online", "user", "en", "us", "web",
];

/// "discord" from "DiscordSetup.exe", "obs studio" from "OBS-Studio-30.1-Windows-Installer.exe".
pub fn installer_of(name: &str) -> Option<String> {
    let (stem, ext) = name.rsplit_once('.')?;
    if !["exe", "msi", "msix", "msixbundle"].contains(&ext.to_lowercase().as_str()) {
        return None;
    }
    // "DiscordSetup" is two words.
    let mut spaced = String::new();
    let mut before = ' ';
    for c in stem.chars() {
        if c.is_uppercase() && before.is_lowercase() {
            spaced.push(' ');
        }
        spaced.push(if c.is_alphanumeric() { c } else { ' ' });
        before = c;
    }
    let ignored: HashSet<&str> = INSTALLER_WORDS.iter().copied().collect();
    let spaced = spaced.to_lowercase();
    let words: Vec<&str> = spaced
        .split_whitespace()
        .take_while(|w| !w.trim_start_matches('v').starts_with(|c: char| c.is_ascii_digit()))
        .map(|w| w.strip_suffix("setup").filter(|rest| !rest.is_empty()).unwrap_or(w))
        .filter(|w| !ignored.contains(w))
        .collect();
    let found = words.join(" ");
    (found.len() >= 3).then_some(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::{IndexBuilder, Meta, ROOT};

    /// Paths that end in `\` are folders.
    fn scan(paths: &[&str]) -> Index {
        let mut b = IndexBuilder::new(r"D:\".into());
        let mut made: HashMap<String, NodeId> = HashMap::new();
        for path in paths {
            let (mut at, mut so_far) = (ROOT, String::new());
            let parts: Vec<&str> = path.split('\\').collect();
            for (i, part) in parts.iter().enumerate().filter(|(_, p)| !p.is_empty()) {
                so_far += &format!(r"\{part}");
                let is_folder = i + 1 < parts.len();
                let meta = if is_folder {
                    Meta { flags: flags::FOLDER, ..Meta::default() }
                } else {
                    Meta { size: 100, on_disk: 100, modified: 5, ..Meta::default() }
                };
                at = *made.entry(so_far.clone()).or_insert_with(|| b.add(at, part.as_ref(), meta));
            }
        }
        b.finish()
    }

    fn find(index: &Index, path: &str) -> NodeId {
        path.split('\\').fold(ROOT, |at, name| *index.children(at).iter().find(|&&c| index.name(c) == name).unwrap())
    }

    #[test]
    fn folders_are_known_by_what_is_inside() {
        let index = scan(&[
            r"game\Thing_Data\globalgamemanagers", r"game\Thing.exe", r"game\UnityPlayer.dll",
            r"deep\Win\Game\Content\Paks\a.pak", r"deep\Win\Game.exe",
            r"src\Cargo.toml", r"src\.git\HEAD", r"web\package.json",
            r"all\one\go.mod", r"all\two\.git\HEAD", r"all\two\app\Cargo.toml",
            r"world\level.dat", r"world\region\r.0.0.mca",
            r"show\The.Show.S01E01.mkv", r"show\The.Show.S01E02.mkv", r"show\the.show.s01e03.srt",
            r"cam\IMG_1.jpg", r"cam\IMG_2.jpg", r"cam\VID_3.mp4", r"cam\PXL_4.jpg", r"cam\note.txt",
            r"empty\sub\", r"films\a.mkv", r"films\b.txt",
            r"tool\tool.exe", r"tool\qt6core.dll",
        ]);
        let say = |name: &str| folder(&index, find(&index, name)).map_or(String::new(), |a| a.text);
        assert!(say("game").starts_with("A game that is not in the list"));
        assert_eq!(made_with(&index, find(&index, "game")), Some("Unity"));
        assert_eq!(made_with(&index, find(&index, "deep")), Some("Unreal Engine"));
        assert_eq!(say("src"), "The source of a Rust project.");
        assert!(say("web").contains("JavaScript project") && say("web").contains("only copy"));
        assert_eq!(say("all"), "The projects “two” and “one”.");
        assert_eq!(say(r"all\two"), "The source of a Rust project.");
        assert_eq!(folder(&index, find(&index, "world")).unwrap().verdict, Verdict::Leave);
        assert_eq!(say("show"), "3 episodes of The Show.");
        assert!(say("cam").starts_with("Photos and videos"));
        assert_eq!(say("empty"), "Only empty folders are in here.");
        assert!(say("tool").starts_with("A program"));
        assert_eq!(say("films"), "");
        assert_eq!(mostly(&index, find(&index, "films")).unwrap().text, "A mix of videos (50%) and documents (50%).");
        assert_eq!(newest(&index, find(&index, "game")), Some(5));
    }

    #[test]
    fn archives_next_to_their_folder() {
        let index = scan(&[r"Mod Pack.zip", r"mod pack\a.txt", "alone.zip", "Void.7z", r"void\", "Screenshot 2026.png", "IMG_2.jpg"]);
        let say = |name: &str| file(&index, find(&index, name)).map(|a| a.verdict);
        assert_eq!(say("Mod Pack.zip"), Some(Verdict::Likely));
        assert_eq!((say("alone.zip"), say("Void.7z")), (None, None), "an empty folder is no copy");
        assert_eq!((say("Screenshot 2026.png"), say("IMG_2.jpg")), (Some(Verdict::About), Some(Verdict::About)));
    }

    #[test]
    fn installer_names() {
        let of = |name: &str| installer_of(name).unwrap_or_default();
        assert_eq!(of("DiscordSetup.exe"), "discord");
        assert_eq!(of("OBS-Studio-30.1.2-Windows-Installer.exe"), "obs studio");
        assert_eq!(of("steamsetup.exe"), "steam");
        assert_eq!((of("setup.exe"), of("a.txt"), of("7z2409-x64.exe")), (String::new(), String::new(), String::new()));
    }

    #[test]
    fn episode_marks() {
        assert_eq!(episode("the.show.s01e02.mkv"), Some("the show".into()));
        assert_eq!(episode("s1e1.mkv"), Some(String::new()));
        for name in ["", "s", "s01", "s01e", "yes01e02", "ünï s1", "s001e02"] {
            assert_eq!(episode(name), None, "{name}");
        }
    }
}
