//! Plain answers to "what is this, and can I delete it?" for well-known large files and folders.

use std::cmp::Reverse;
use std::path::Path;

use crate::index::{Index, NodeId, ROOT, flags};
use crate::ops::parts;
use crate::programs::{Programs, Store};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Deleting it does no lasting harm.
    Safe,
    /// Another program or a Windows setting removes it properly.
    Setting,
    /// Deleting it breaks something.
    Leave,
    /// Only says what it is. Whether it can go is up to the user.
    About,
}

/// What is known about one file or folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Answer {
    pub verdict: Verdict,
    pub text: String,
    /// Worth pointing out to someone who needs space.
    pub spare: bool,
}

impl Answer {
    fn new(verdict: Verdict, text: impl Into<String>) -> Self {
        Self { verdict, text: text.into(), spare: verdict == Verdict::Safe }
    }
}

/// A name that many things have only counts with this in or next to the folder. Lower case.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Near {
    Inside(&'static str),
    Beside(&'static str),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Known {
    /// Lower case. `?:\` means the top of a drive and also covers everything inside.
    /// Anything else matches the end of a path, or what is inside with `\*`.
    place: &'static str,
    pub verdict: Verdict,
    pub text: &'static str,
    spare: bool,
    /// Gives way to the name of the program or game.
    general: bool,
    near: Option<Near>,
}

const fn known(place: &'static str, verdict: Verdict, text: &'static str) -> Known {
    Known { place, verdict, text, spare: matches!(verdict, Verdict::Safe), general: false, near: None }
}

const fn general(place: &'static str, verdict: Verdict, text: &'static str) -> Known {
    Known { general: true, ..known(place, verdict, text) }
}

/// Made again by a tool, and recognized by what is in or next to it.
const fn made(place: &'static str, near: Near, text: &'static str) -> Known {
    Known { near: Some(near), ..known(place, Verdict::Safe, text) }
}

/// Not simply deleted, but often not needed either.
const fn spare(place: &'static str, text: &'static str) -> Known {
    Known { spare: true, ..known(place, Verdict::Setting, text) }
}

const MODULES: &str = r"\node_modules";

/// Installed programs, extensions and tools come with such a folder too, and do not work without it.
fn belongs_to_a_program(path: &str) -> bool {
    path.split('\\').any(|part| {
        part.starts_with('.')
            || ["appdata", "programdata", "program files", "program files (x86)", "windows", "resources", "steamapps", "nodejs"]
                .contains(&part)
    })
}

const ALL: &[Known] = &[
    spare(
        r"?:\hiberfil.sys",
        "Windows saves memory here for hibernation. To remove it, run \"powercfg /hibernate off\" as administrator. You then lose hibernation.",
    ),
    known(
        r"?:\pagefile.sys",
        Verdict::Setting,
        "Windows uses this as extra memory. Its size is a Windows setting, and is best left to Windows.",
    ),
    known(
        r"?:\windows\winsxs",
        Verdict::Leave,
        "Windows keeps its own parts here. It looks larger than it is, because many files are shared with other Windows folders.",
    ),
    known(r"?:\windows\installer", Verdict::Leave, "Programs need these files to update and uninstall."),
    known(
        r"?:\windows\system32\driverstore",
        Verdict::Leave,
        "Windows keeps the drivers for your hardware here.",
    ),
    spare(
        r"?:\windows.old",
        "Your previous Windows, kept so you can go back. Remove it in Settings, System, Storage, Temporary files.",
    ),
    known(
        r"?:\system volume information",
        Verdict::Setting,
        "Windows keeps restore points here. Change how much space they use under System Protection.",
    ),
    known(
        r"\ext4.vhdx",
        Verdict::Leave,
        "The disk of a Linux system in WSL. Deleting it deletes everything in that Linux system.",
    ),
    known(
        r"\docker_data.vhdx",
        Verdict::Leave,
        "All images and data of Docker. Clean up inside Docker instead.",
    ),
    known(
        r"\steamapps\shadercache",
        Verdict::Safe,
        "Prepared graphics for your Steam games. Steam makes it again, and games may stutter until then.",
    ),
    known(
        MODULES,
        Verdict::Safe,
        "Downloaded parts of a JavaScript project. Running \"npm install\" in the project gets them back.",
    ),
    known(
        r"?:\swapfile.sys",
        Verdict::Setting,
        "Windows uses this as extra memory for apps. Its size is best left to Windows.",
    ),
    known(r"?:\$recycle.bin", Verdict::Setting, "Files you deleted. Empty the Recycle Bin on the Cleanup page."),
    spare(
        r"?:\windows\softwaredistribution",
        "Downloaded Windows updates. Remove them in Settings, System, Storage, Temporary files.",
    ),
    spare(
        r"?:\windows\memory.dmp",
        "Windows wrote this when it last crashed. Remove it in Settings, System, Storage, Temporary files.",
    ),
    known(
        r"?:\windows\system32",
        Verdict::Leave,
        "The heart of Windows. Without the files in here, Windows does not start.",
    ),
    known(
        r"?:\windows\syswow64",
        Verdict::Leave,
        "Windows needs these files to run 32-bit programs.",
    ),
    known(r"?:\windows\fonts", Verdict::Leave, "The fonts of Windows. Remove one in Settings, Personalization, Fonts."),
    spare(
        r"?:\windows\temp",
        "Temporary files of Windows and installers. Remove them in Settings, System, Storage, Temporary files.",
    ),
    spare(
        r"?:\windows\livekernelreports",
        "Reports about drivers that stopped working. Only useful for finding out why.",
    ),
    known(r"?:\windows", Verdict::Leave, "Part of Windows."),
    known(r"?:\bootmgr", Verdict::Leave, "Your PC needs this to start Windows."),
    known(r"?:\boot", Verdict::Leave, "Your PC needs this to start Windows."),
    known(r"?:\efi", Verdict::Leave, "Your PC needs this to start Windows."),
    known(r"?:\recovery", Verdict::Leave, "Windows repairs itself with this when it does not start."),
    spare(
        r"?:\$windows.~bt",
        "Files of a Windows upgrade. Remove them in Settings, System, Storage, Temporary files.",
    ),
    spare(
        r"?:\$windows.~ws",
        "Files of a Windows upgrade. Remove them in Settings, System, Storage, Temporary files.",
    ),
    known(r"?:\$getcurrent", Verdict::Safe, "Left over from a Windows upgrade."),
    known(r"?:\perflogs", Verdict::Safe, "Windows writes performance reports here. It is usually empty."),
    known(r"?:\msocache", Verdict::Setting, "Microsoft Office repairs itself with these files."),
    known(r"?:\amd", Verdict::Safe, "Unpacked installers of AMD drivers. The installed drivers do not need them."),
    known(r"?:\nvidia", Verdict::Safe, "Unpacked installers of NVIDIA drivers. The installed drivers do not need them."),
    known(
        r"\nvidia corporation\downloader",
        Verdict::Safe,
        "Downloaded installers of NVIDIA drivers. The installed drivers do not need them.",
    ),
    known(r"\steamapps\downloading", Verdict::Setting, "Games and updates that Steam is still downloading."),
    known(r"\steamapps\workshop", Verdict::Setting, "Workshop items for your Steam games. Unsubscribe from them in Steam."),
    general(r"\steamapps\common\*", Verdict::Setting, "Part of a Steam game. Uninstall the game in Steam."),
    known(r"\steamapps\common", Verdict::Setting, "Your Steam games. Uninstall the ones you do not play in Steam."),
    general(
        r"?:\program files",
        Verdict::Setting,
        "Installed programs. Uninstall the ones you do not use in Settings, Apps.",
    ),
    general(
        r"?:\program files (x86)",
        Verdict::Setting,
        "Installed programs. Uninstall the ones you do not use in Settings, Apps.",
    ),
    known(
        r"?:\programdata\package cache",
        Verdict::Leave,
        "Programs need these files to repair, update and uninstall.",
    ),
    known(
        r"\appdata\local\temp",
        Verdict::Setting,
        "Temporary files of your programs. The Cleanup page removes the old ones.",
    ),
    known(
        r"\appdata\local\packages",
        Verdict::Setting,
        "Data of apps from the Microsoft Store. Uninstalling an app removes its data.",
    ),
    known(
        r"\appdata\local\crashdumps",
        Verdict::Safe,
        "Written when programs crashed. Only useful for finding out why.",
    ),
    spare(
        r"\mobilesync\backup",
        "Backups of your iPhone or iPad. Remove old ones in iTunes or Apple Devices.",
    ),
    spare(
        r"\google\chrome\user data\default\cache",
        "Copies of websites you visited. Clear them in the settings of Chrome.",
    ),
    spare(
        r"\microsoft\edge\user data\default\cache",
        "Copies of websites you visited. Clear them in the settings of Edge.",
    ),
    known(
        r"\nvidia\dxcache",
        Verdict::Safe,
        "Prepared graphics for your games. The driver makes it again, and games may stutter until then.",
    ),
    known(
        r"\appdata\local\d3dscache",
        Verdict::Safe,
        "Prepared graphics for games and apps. Windows makes it again when needed.",
    ),
    known(r"\.ssh", Verdict::Leave, "Your keys for signing in to servers. Without a copy you cannot sign in anymore."),
    known(r"\wallet.dat", Verdict::Leave, "This may be a crypto wallet. Deleting it can lose the money in it for good."),
    known(r"\ntuser.dat", Verdict::Leave, "The Windows settings of an account."),
    known(r"\.android\avd", Verdict::Setting, "Virtual Android phones. Remove them in the Device Manager of Android Studio."),
    known(r"\android\sdk", Verdict::Setting, "Tools for making Android apps. Remove parts in the SDK Manager of Android Studio."),
    known(r"\virtualbox vms", Verdict::Setting, "Virtual machines. Remove the ones you do not need in VirtualBox."),
    known(r"\.vscode\extensions", Verdict::Setting, "Extensions of Visual Studio Code. Uninstall them in the editor."),
    known(r"\.rustup\toolchains", Verdict::Setting, "Versions of Rust. Remove one with \"rustup toolchain uninstall\"."),
    made(
        r"\target",
        Near::Inside("cachedir.tag"),
        "Files that Rust made while building a project. Building again makes them again.",
    ),
    made(
        r"\library",
        Near::Beside("projectsettings"),
        "Files that Unity prepared for a project. Unity makes them again, which can take a while.",
    ),
    made(
        r"\venv",
        Near::Inside("pyvenv.cfg"),
        "Downloaded packages of a Python project. You can install them again from its list of packages.",
    ),
    made(
        r"\.venv",
        Near::Inside("pyvenv.cfg"),
        "Downloaded packages of a Python project. You can install them again from its list of packages.",
    ),
    made(r"\.next", Near::Beside("package.json"), "Files that Next.js made while building a site. Building again makes them again."),
    made(r"\.nuxt", Near::Beside("package.json"), "Files that Nuxt made while building a site. Building again makes them again."),
    made(r"\.gradle", Near::Beside("gradlew"), "Files that Gradle made while building a project. Building again makes them again."),
    known(r"\__pycache__", Verdict::Safe, "Python prepared these files to start faster. It makes them again."),
    known(r"\deriveddatacache", Verdict::Safe, "Files that Unreal Engine prepared. It makes them again, which can take a while."),
    known(r"\.m2\repository", Verdict::Safe, "Downloaded parts of Java projects. Maven gets them again."),
    known(r"\go\pkg\mod", Verdict::Safe, "Downloaded Go packages. Go gets them again when needed."),
    known(r"\go-build", Verdict::Safe, "Files that Go made while building. It makes them again."),
    known(r"\yarn\cache", Verdict::Safe, "Downloaded JavaScript packages. Yarn gets them again when needed."),
    known(r"\.bun\install\cache", Verdict::Safe, "Downloaded JavaScript packages. Bun gets them again when needed."),
    known(r"\uv\cache", Verdict::Safe, "Downloaded Python packages. uv gets them again when needed."),
    known(r"\.cache\torch", Verdict::Safe, "Downloaded AI models. Programs download the ones they need again."),
    known(r"\scoop\cache", Verdict::Safe, "Downloaded installers. Scoop gets them again when needed."),
    known(
        r"\squirreltemp",
        Verdict::Safe,
        "Left over from updates of programs. They download it again when needed.",
    ),
    known(r"\.git", Verdict::Leave, "The history of a project. Deleting it loses every earlier version."),
    known(r"\.cargo\registry", Verdict::Safe, "Downloaded Rust packages. Cargo gets them again when needed."),
    known(r"\.gradle\caches", Verdict::Safe, "Downloaded parts of Java and Android projects. Gradle gets them again."),
    known(r"\.nuget\packages", Verdict::Safe, "Downloaded .NET packages. They are downloaded again when needed."),
    known(r"\npm-cache", Verdict::Safe, "Downloaded JavaScript packages. npm gets them again when needed."),
    known(r"\pip\cache", Verdict::Safe, "Downloaded Python packages. pip gets them again when needed."),
    known(
        r"\.cache\huggingface",
        Verdict::Safe,
        "Downloaded AI models. Programs download the ones they need again.",
    ),
    spare(r"\.ollama\models", "AI models of Ollama. Remove one with \"ollama rm\"."),
];

/// Finds the entry of the list for a path. Files inside a folder that must stay get that folder's answer.
fn listed(path: &Path, near: impl Fn(Near) -> bool) -> Option<&'static Known> {
    let text = path.to_string_lossy().to_lowercase();
    let text = text.strip_prefix(r"\\?\").unwrap_or(&text);
    let text = text.trim_end_matches('\\');
    let fits = |k: &&Known| match k.place.strip_prefix("?:") {
        Some(place) => {
            let Some(rest) = text.get(2..).filter(|_| text.as_bytes()[1] == b':') else { return false };
            rest.strip_prefix(place).is_some_and(|more| more.is_empty() || more.starts_with('\\'))
        }
        None => match k.place.strip_suffix('*') {
            Some(folder) => text.contains(folder),
            None => text.ends_with(k.place),
        },
    };
    ALL.iter()
        .filter(|k| k.place != MODULES || !belongs_to_a_program(text))
        .filter(fits)
        .find(|k| k.near.is_none_or(&near))
}

/// Folder names that programs use for what they can make or download again.
const CACHES: &[&str] = &[
    "cache", "caches", "cache2", "cache_data", "code cache", "gpucache", "shadercache", "grshadercache", "dawncache",
    "dawngraphitecache", "dawnwebgpucache", "graphitedawncache", "cacheddata", "cachedextensionvsixs", "cachestorage",
    "webcache", "browsercache", "htmlcache", "crashpad", "crashdumps", "crash reports",
];

/// Folders that stores put their games in, how to call one, and where to uninstall it.
const GAMES: &[(&str, &str, &str)] = &[
    ("epic games", "an Epic game", "the Epic Games Launcher"),
    ("xboxgames", "an Xbox game", "the Xbox app"),
    ("gog games", "a GOG game", "GOG Galaxy"),
    ("riot games", "a Riot game", "Settings, Apps"),
    ("ea games", "an EA game", "the EA app"),
    ("ubisoft game launcher", "a Ubisoft game", "Ubisoft Connect"),
];

/// Works out what a path is from the folders it is in and the programs on this PC.
/// `shown` has the path as the user knows it, `low` the same in lower case.
fn by_place(shown: &[String], low: &[String], programs: &Programs) -> Option<Answer> {
    use Verdict::{About, Leave, Safe, Setting};
    let at = |name: &str| low.iter().position(|p| p == name);
    let after = |i: usize| low.get(i + 1).map(|l| (l.as_str(), shown[i + 1].as_str()));
    let last = low.last()?.as_str();

    if let Some((i, kind)) = at("steamapps").and_then(|i| Some((i, after(i)?.0))) {
        let game = |id: usize| low.get(id).and_then(|id| programs.steam_game(id));
        match kind {
            "common" => {
                let (_, folder) = after(i + 1)?;
                let name = programs.owner(low).map_or(folder, |p| &p.name);
                return Some(Answer::new(Setting, format!("Part of {name}, a Steam game. Uninstall it in Steam.")));
            }
            "workshop" => {
                let name = game(i + 3)?;
                return Some(Answer::new(Setting, format!("Workshop items for {name}. Unsubscribe from them in Steam.")));
            }
            "shadercache" => {
                let name = game(i + 2)?;
                let text = format!("Prepared graphics for {name}. Steam makes it again, and the game may stutter until then.");
                return Some(Answer::new(Safe, text));
            }
            "downloading" => {
                let name = game(i + 2)?;
                return Some(Answer::new(Setting, format!("Steam is still downloading this for {name}.")));
            }
            _ => {}
        }
    }
    if let Some(program) = programs.owner(low) {
        let by = if program.publisher.is_empty() || program.name.contains(&program.publisher) {
            String::new()
        } else {
            format!(" by {}", program.publisher.trim_end_matches('.'))
        };
        let place = match program.store {
            Store::Windows => "Settings, Apps",
            Store::Steam => "Steam",
            Store::Epic => "the Epic Games Launcher",
        };
        return Some(Answer::new(Setting, format!("Part of {}{by}. Uninstall it in {place}.", program.name)));
    }
    for (folder, what, place) in GAMES {
        let Some(i) = at(folder) else { continue };
        let i = if *folder == "ubisoft game launcher" && after(i).is_some_and(|a| a.0 == "games") { i + 1 } else { i };
        if let Some((low_name, name)) = after(i).filter(|a| !["launcher", "riot client"].contains(&a.0)) {
            // A single file next to the games is not one.
            if low.len() > i + 2 || !low_name.contains('.') {
                return Some(Answer::new(Setting, format!("Part of {name}, {what}. Uninstall it in {place}.")));
            }
        }
    }
    // "Microsoft.WindowsCalculator_11.2_x64__8wekyb3d8bbwe" is WindowsCalculator.
    let store_app = |i: usize| {
        let name = after(i)?.1.split('_').next()?;
        let name = name.rsplit('.').next().filter(|n| n.len() > 2).unwrap_or(name);
        Some(name.to_string())
    };
    if let Some(app) = at("windowsapps").and_then(store_app) {
        return Some(Answer::new(Setting, format!("Part of the app {app}. Uninstall it in Settings, Apps.")));
    }
    if low.get(1).is_some_and(|p| p.starts_with("program files")) {
        let (folder, name) = after(1)?;
        if folder == "common files" {
            return Some(Answer::new(Setting, "Parts that several installed programs share. Uninstalling the programs removes them."));
        }
        let name = programs.named(folder).unwrap_or(name);
        return Some(Answer::new(Setting, format!("Part of {name}. Uninstall it in Settings, Apps.")));
    }

    let data = at("appdata").filter(|&i| low.get(i + 1).is_some_and(|k| ["local", "locallow", "roaming"].contains(&k.as_str())));
    let data = data.map(|i| i + 1).or_else(|| (low.get(1)? == "programdata").then_some(1));
    if let Some(i) = data {
        let (folder, name) = after(i)?;
        if folder == "temp" {
            return Some(Answer::new(About, "A temporary file of a program. If that program is closed, it can usually go."));
        }
        if folder == "packages" {
            let app = store_app(i + 1)?;
            return Some(Answer::new(Setting, format!("Data of the app {app}. Uninstalling the app removes it.")));
        }
        if folder == "programs" {
            let (_, name) = after(i + 1)?;
            return Some(Answer::new(Setting, format!("The program {name} is installed here. Uninstall it in Settings, Apps.")));
        }
        if folder == "package cache" || folder == "microsoft" && low[i] == "programdata" {
            return Some(Answer::new(Leave, "Windows and Microsoft programs keep their data here."));
        }
        // "Google\Chrome" is Chrome, while "Discord\Cache" is Discord.
        let deeper = after(i + 1).filter(|_| low.len() > i + 2);
        let product = deeper.and_then(|(_, sub)| programs.named(sub)).filter(|_| programs.named(folder).is_none_or(|n| n != name));
        let who = product.or_else(|| programs.named(folder)).unwrap_or(name);
        if low.len() > i + 2 && CACHES.contains(&last) {
            let text = format!("Copies that {who} keeps to be faster. Close it first, then delete them. It makes them again.");
            return Some(Answer::new(Safe, text));
        }
        let text = format!("Settings and data of {who}. Deleting them resets it, and can lose what you saved in it.");
        return Some(Answer::new(About, text));
    }

    for (name, cloud) in [("onedrive", "OneDrive"), ("dropbox", "Dropbox"), ("google drive", "Google Drive"), ("icloud drive", "iCloud Drive"), ("iclouddrive", "iCloud Drive")] {
        // "OneDrive - Company" is one too.
        if low.iter().skip(1).any(|p| p == name || p.strip_prefix(name).is_some_and(|rest| rest.starts_with(" - "))) {
            let text = format!("This is in your {cloud}. Deleting it here also deletes it there and on your other devices.");
            return Some(Answer::new(About, text));
        }
    }
    None
}

/// Extensions with a text. The first that fits counts.
const FILES: &[(&str, Verdict, &str)] = &[
    ("crdownload part partial opdownload !ut !qb", Verdict::About, "An unfinished download. If nothing is downloading it anymore, it can go."),
    ("dmp mdmp hdmp", Verdict::Safe, "Written when something crashed. Only useful for finding out why."),
    ("tmp temp", Verdict::About, "A temporary file. If the program that made it is closed, it can usually go."),
    ("etl", Verdict::About, "A recording that Windows or a driver made for finding problems."),
    ("vdi vmdk vhd vhdx avhdx qcow2", Verdict::Leave, "The disk of a virtual machine or a backup. Deleting it deletes everything on that disk."),
    ("kdbx", Verdict::Leave, "A password database. Without a copy you lose the passwords in it."),
    ("pst", Verdict::Leave, "Mail, contacts and calendar of Outlook. This can be the only copy."),
    ("ost", Verdict::Setting, "A copy of a mailbox. Outlook makes it again from the mail server."),
    ("gguf safetensors ckpt ggml", Verdict::About, "An AI model. The program that uses it can usually download it again."),
    ("iso img", Verdict::About, "A copy of a disc, often to install something. After that you do not need it anymore."),
    ("bak old bkf", Verdict::About, "A backup copy. It can go if you do not need the older version."),
    ("log", Verdict::About, "Notes that a program keeps about what it did. They can usually go."),
];

fn by_file(low: &[String]) -> Option<Answer> {
    let (name, folders) = low.split_last()?;
    let ext = name.rsplit_once('.')?.1;
    if ["exe", "msi", "msix", "msixbundle", "appx", "appxbundle"].contains(&ext) && folders.iter().any(|f| f == "downloads") {
        return Some(Answer::new(Verdict::About, "A downloaded program or installer. Once it is installed, you usually do not need this anymore."));
    }
    let (_, verdict, text) = FILES.iter().find(|(all, ..)| all.split(' ').any(|e| e == ext))?;
    Some(Answer::new(*verdict, *text))
}

fn explain_path(path: &Path, is_file: bool, near: impl Fn(Near) -> bool, programs: &Programs) -> Option<Answer> {
    let known = listed(path, near);
    let from_list = |k: &Known| Answer { verdict: k.verdict, text: k.text.into(), spare: k.spare };
    if let Some(known) = known.filter(|k| !k.general) {
        return Some(from_list(known));
    }
    let low = parts(path)?;
    let text = path.to_string_lossy();
    let mut shown: Vec<String> = text.rsplit('\\').filter(|p| !p.is_empty()).take(low.len() - 1).map(String::from).collect();
    shown.push(low[0].clone());
    shown.reverse();
    if shown.len() != low.len() {
        shown.clone_from(&low);
    }
    let file = is_file.then(|| by_file(&low)).flatten();
    // What must not be lost counts for more than where it is.
    if file.as_ref().is_some_and(|f| f.verdict == Verdict::Leave) {
        return file;
    }
    by_place(&shown, &low, programs)
        .filter(|place| place.verdict != Verdict::About || file.is_none())
        .or(file)
        .or_else(|| known.map(from_list))
}

/// What an entry of a scan is, and whether it can go.
pub fn explain(index: &Index, id: NodeId, programs: &Programs) -> Option<Answer> {
    let has = |folder: NodeId, name: &str| index.children(folder).iter().any(|&c| index.os_name(c).eq_ignore_ascii_case(name));
    let near = |near: Near| match near {
        Near::Inside(name) => has(id, name),
        Near::Beside(name) => id != ROOT && has(index.parent(id), name),
    };
    if index.has(id, flags::SYNTHETIC) {
        return None;
    }
    explain_path(&index.path(id)?, !index.is_folder(id), near, programs)
}

/// Places of at least `least` bytes that can usually go, largest first.
pub fn find(index: &Index, programs: &Programs, least: u64) -> Vec<(NodeId, Answer)> {
    let mut found = Vec::new();
    let mut stack = vec![ROOT];
    while let Some(folder) = stack.pop() {
        // Largest first, so the rest of the folder is smaller still.
        for &id in index.children(folder).iter().take_while(|&&id| index.weight(id) >= least) {
            if index.has(id, flags::LINK | flags::SYNTHETIC) {
                continue;
            }
            match explain(index, id, programs).filter(|k| k.spare) {
                Some(known) => found.push((id, known)),
                None if index.is_folder(id) => stack.push(id),
                None => {}
            }
        }
    }
    found.sort_by_key(|&(id, _)| (Reverse(index.weight(id)), id));
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::{IndexBuilder, Meta};

    fn about(path: &Path) -> Option<&'static Known> {
        listed(path, |_| false)
    }

    #[test]
    fn programs_keep_their_modules() {
        assert_eq!(about(Path::new(r"D:\code\shop\node_modules")).map(|k| k.verdict), Some(Verdict::Safe));
        for path in [
            r"C:\Users\a\AppData\Local\Programs\Editor\resources\app\node_modules",
            r"C:\Users\a\AppData\Roaming\npm\node_modules",
            r"C:\Users\a\.vscode\extensions\x\node_modules",
            r"C:\Program Files\nodejs\node_modules",
        ] {
            assert_ne!(about(Path::new(path)).map(|k| k.verdict), Some(Verdict::Safe), "{path}");
        }
    }

    #[test]
    fn finds_what_can_go() {
        let mut b = IndexBuilder::new(r"C:\".into());
        let folder = Meta { flags: flags::FOLDER, ..Meta::default() };
        let file = |on_disk| Meta { size: on_disk, on_disk, ..Meta::default() };
        b.add(ROOT, "hiberfil.sys".as_ref(), file(900));
        b.add(ROOT, "pagefile.sys".as_ref(), file(800));
        let code = b.add(ROOT, "code".as_ref(), folder);
        for (project, bytes) in [("shop", 500), ("tiny", 5)] {
            let project = b.add(code, project.as_ref(), folder);
            let modules = b.add(project, "node_modules".as_ref(), folder);
            // Only the outer one counts.
            let inner = b.add(modules, "node_modules".as_ref(), folder);
            b.add(inner, "x.js".as_ref(), file(bytes));
        }
        let index = b.finish();
        let names: Vec<_> = find(&index, &Programs::default(), 100).iter().map(|&(id, _)| (index.name(id), index.weight(id))).collect();
        assert_eq!(names, [("hiberfil.sys".to_string(), 900), ("node_modules".to_string(), 500)]);
    }

    fn verdict(path: &str) -> Option<Verdict> {
        about(Path::new(path)).map(|k| k.verdict)
    }

    #[test]
    fn finds_known_places() {
        assert_eq!(verdict(r"C:\hiberfil.sys"), Some(Verdict::Setting));
        assert_eq!(verdict(r"\\?\C:\Windows\WinSxS\"), Some(Verdict::Leave));
        assert_eq!(verdict(r"C:\Windows\Installer\1a2b.msi"), Some(Verdict::Leave));
        assert_eq!(verdict(r"D:\code\app\node_modules"), Some(Verdict::Safe));
        let game = about(Path::new(r"C:\Program Files (x86)\Steam\steamapps\common\Game\data.pak")).unwrap();
        assert!(game.text.contains("Uninstall the game in Steam"));
        // The first match wins, so a special place inside Windows keeps its own text.
        assert_ne!(about(Path::new(r"C:\Windows\WinSxS\x")), about(Path::new(r"C:\Windows\System32")));
    }

    #[test]
    fn leaves_lookalikes_alone() {
        for path in [
            r"D:\backup\hiberfil.sys",
            r"C:\Windows2\Installer",
            r"C:\Windows.older",
            r"D:\my_node_modules",
            // One file out of a safe folder is not safe by itself.
            r"D:\code\app\node_modules\left-pad",
            r"\\server\share\Windows\WinSxS",
            "",
            "é",
            r"C:",
        ] {
            assert_eq!(verdict(path), None, "{path}");
        }
    }

    #[test]
    fn places_are_lower_case() {
        assert!(ALL.iter().all(|k| k.place == k.place.to_lowercase()));
    }

    fn say(path: &str, is_file: bool) -> (Verdict, String) {
        let answer = explain_path(Path::new(path), is_file, |_| false, &Programs::sample());
        answer.map_or((Verdict::About, String::new()), |a| (a.verdict, a.text))
    }

    #[test]
    fn names_the_program_or_game() {
        for (path, verdict, start) in [
            (r"D:\SteamLibrary\steamapps\common\Counter-Strike Global Offensive\game\x.vpk", Verdict::Setting, "Part of Counter-Strike 2, a Steam game."),
            // From another PC, so only the folder has a name.
            (r"E:\steamapps\common\Hollow Knight", Verdict::Setting, "Part of Hollow Knight, a Steam game."),
            (r"E:\steamapps\common", Verdict::Setting, "Your Steam games."),
            (r"D:\SteamLibrary\steamapps\shadercache\730", Verdict::Safe, "Prepared graphics for Counter-Strike 2."),
            (r"D:\SteamLibrary\steamapps\workshop\content\730\1", Verdict::Setting, "Workshop items for Counter-Strike 2."),
            (r"C:\Program Files\Blender Foundation\Blender 4.2\blender.exe", Verdict::Setting, "Part of Blender 4.2 by Blender Foundation. Uninstall it in Settings"),
            (r"D:\Epic\rocketleague\x.upk", Verdict::Setting, "Part of Rocket League. Uninstall it in the Epic"),
            (r"D:\XboxGames\Forza Horizon 5\Content", Verdict::Setting, "Part of Forza Horizon 5, an Xbox game."),
            (r"C:\Program Files\Unheard Of\x.dll", Verdict::Setting, "Part of Unheard Of. Uninstall it in Settings"),
            (r"C:\Program Files", Verdict::Setting, "Installed programs."),
            (r"C:\Program Files\WindowsApps\Microsoft.WindowsCalculator_11.2_x64__8we", Verdict::Setting, "Part of the app WindowsCalculator."),
            (r"C:\Users\a\AppData\Local\Packages\SpotifyAB.SpotifyMusic_zpd\LocalState", Verdict::Setting, "Data of the app SpotifyMusic."),
        ] {
            let (found, text) = say(path, false);
            assert!(found == verdict && text.starts_with(start), "{path}: {found:?} {text}");
        }
    }

    #[test]
    fn knows_what_programs_keep() {
        let (verdict, text) = say(r"C:\Users\a\AppData\Roaming\discord\Code Cache", false);
        assert!(verdict == Verdict::Safe && text.contains("Copies that Discord keeps"), "{text}");
        let (verdict, text) = say(r"C:\Users\a\AppData\Roaming\Blender Foundation\Blender\4.2", false);
        assert!(verdict == Verdict::About && text.starts_with("Settings and data of Blender"), "{text}");
        let (verdict, text) = say(r"C:\Users\a\AppData\Roaming\Unheard Of", false);
        assert!(verdict == Verdict::About && text.starts_with("Settings and data of Unheard Of."), "{text}");
        // A folder of the user that only has such a name is not a cache.
        assert_eq!(say(r"D:\work\cache", false).1, "");
        assert_eq!(say(r"C:\Users\a\AppData\Local", false).1, "");
        assert!(say(r"C:\Users\a\OneDrive - Firm\x.docx", true).1.contains("your OneDrive"));
    }

    #[test]
    fn knows_files_by_their_ending() {
        assert!(say(r"C:\Users\a\Downloads\setup.exe", true).1.starts_with("A downloaded program"));
        assert!(say(r"C:\Users\a\Downloads\film.mkv.crdownload", true).1.starts_with("An unfinished download"));
        assert_eq!(say(r"C:\Users\a\AppData\Local\Vm\disk.vhdx", true).0, Verdict::Leave);
        assert_eq!(say(r"C:\Users\a\AppData\Roaming\App\passwords.kdbx", true).0, Verdict::Leave);
        for (path, is_file) in [(r"D:\a\backup.old", false), (r"D:\film.mkv", true), (r"D:\noext", true), (r"\\?\x", true), ("", true)] {
            assert_eq!(say(path, is_file).1, "", "{path}");
        }
    }

    #[test]
    fn common_names_need_proof() {
        let mut b = IndexBuilder::new(r"D:\code".into());
        let folder = Meta { flags: flags::FOLDER, ..Meta::default() };
        let file = Meta { size: 900, on_disk: 900, ..Meta::default() };
        let rust = b.add(ROOT, "target".as_ref(), folder);
        b.add(rust, "CACHEDIR.TAG".as_ref(), file);
        let game = b.add(ROOT, "game".as_ref(), folder);
        let library = b.add(game, "Library".as_ref(), folder);
        b.add(library, "x".as_ref(), file);
        b.add(game, "ProjectSettings".as_ref(), folder);
        let books = b.add(ROOT, "books".as_ref(), folder);
        for name in ["Library", "target"] {
            let mine = b.add(books, name.as_ref(), folder);
            b.add(mine, "x".as_ref(), file);
        }
        let index = b.finish();
        let mut paths: Vec<_> = find(&index, &Programs::default(), 100).iter().filter_map(|(id, _)| index.path(*id)).collect();
        paths.sort();
        assert_eq!(paths, [r"D:\code\game\Library", r"D:\code\target"].map(std::path::PathBuf::from));
    }
}
