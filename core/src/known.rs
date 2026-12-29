//! Plain answers to "what is this, and can I delete it?" for well-known large files and folders.

use std::cmp::Reverse;
use std::path::Path;

use crate::index::{Index, NodeId, ROOT, flags};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Deleting it does no lasting harm.
    Safe,
    /// Another program or a Windows setting removes it properly.
    Setting,
    /// Deleting it breaks something.
    Leave,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Known {
    /// Lower case. `?:\` means the top of a drive and also covers everything inside.
    /// Anything else matches the end of a path, or what is inside with `\*`.
    place: &'static str,
    pub verdict: Verdict,
    pub text: &'static str,
    /// Worth pointing out to someone who needs space.
    spare: bool,
}

const fn known(place: &'static str, verdict: Verdict, text: &'static str) -> Known {
    Known { place, verdict, text, spare: matches!(verdict, Verdict::Safe) }
}

/// Not simply deleted, but often not needed either.
const fn spare(place: &'static str, text: &'static str) -> Known {
    Known { place, verdict: Verdict::Setting, text, spare: true }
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
    known(r"?:\windows", Verdict::Leave, "Part of Windows."),
    known(r"\steamapps\common\*", Verdict::Setting, "Part of a Steam game. Uninstall the game in Steam."),
    known(r"\steamapps\common", Verdict::Setting, "Your Steam games. Uninstall the ones you do not play in Steam."),
    known(
        r"?:\program files",
        Verdict::Setting,
        "Installed programs. Uninstall the ones you do not use in Settings, Apps.",
    ),
    known(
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

/// Finds the explanation for a path. Files inside a folder that must stay get that folder's answer.
pub fn about(path: &Path) -> Option<&'static Known> {
    let text = path.to_string_lossy().to_lowercase();
    let text = text.strip_prefix(r"\\?\").unwrap_or(&text);
    let text = text.trim_end_matches('\\');
    ALL.iter().filter(|k| k.place != MODULES || !belongs_to_a_program(text)).find(|k| match k.place.strip_prefix("?:") {
        Some(place) => {
            let Some(rest) = text.get(2..).filter(|_| text.as_bytes()[1] == b':') else { return false };
            rest.strip_prefix(place).is_some_and(|more| more.is_empty() || more.starts_with('\\'))
        }
        None => match k.place.strip_suffix('*') {
            Some(folder) => text.contains(folder),
            None => text.ends_with(k.place),
        },
    })
}

/// Places of at least `least` bytes that can usually go, largest first.
pub fn find(index: &Index, least: u64) -> Vec<(NodeId, &'static Known)> {
    let mut found = Vec::new();
    let mut stack = vec![ROOT];
    while let Some(folder) = stack.pop() {
        // Largest first, so the rest of the folder is smaller still.
        for &id in index.children(folder).iter().take_while(|&&id| index.weight(id) >= least) {
            if index.has(id, flags::LINK | flags::SYNTHETIC) {
                continue;
            }
            match index.path(id).and_then(|path| about(&path)).filter(|k| k.spare) {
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
        let names: Vec<_> = find(&index, 100).iter().map(|&(id, _)| (index.name(id), index.weight(id))).collect();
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
}
