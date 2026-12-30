//! What one file says about itself: the name and maker inside a program, or the kind its first bytes give away.

use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::io::Read;
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;

use windows::Win32::Storage::FileSystem::{
    FILE_FLAG_OPEN_NO_RECALL, FILE_FLAG_OPEN_REPARSE_POINT, GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
};
use windows::core::PCWSTR;

use crate::known::Fact;
use crate::ops::{from_wide, wide};
use crate::{media, text};

const MOST_BYTES: u32 = 1 << 20;

/// A sentence about a file, and details. Reads from it, so call it from a worker, and not for files that are only in the cloud.
pub fn look_inside(path: &Path) -> (Option<String>, Vec<Fact>) {
    let mut facts = open(path).map_or_else(Vec::new, |mut file| media::facts(&mut file));
    let (text, version) = program(path);
    facts.extend(version.map(|v| Fact::new("Version", v)));
    facts.extend(downloaded_from(path).map(|site| Fact::new("Downloaded from", site)));
    (text.or_else(|| hidden_kind(path)), facts)
}

fn open(path: &Path) -> Option<File> {
    let flags = (FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_OPEN_NO_RECALL).0;
    OpenOptions::new().read(true).custom_flags(flags).open(path).ok()
}

/// The site a file came from, which browsers note next to it.
fn downloaded_from(path: &Path) -> Option<String> {
    let mut stream = path.as_os_str().to_owned();
    stream.push(":Zone.Identifier");
    let mut bytes = Vec::new();
    open(Path::new(&stream))?.take(16 << 10).read_to_end(&mut bytes).ok()?;
    let note = String::from_utf8_lossy(&bytes);
    // The page says more than the server that only stores the file.
    ["ReferrerUrl=", "HostUrl="].iter().find_map(|key| site(note.lines().find_map(|l| l.strip_prefix(key))?))
}

/// "github.com" from an address. Only the site, because the rest can hold a name or a key.
fn site(address: &str) -> Option<String> {
    let rest = address.trim().strip_prefix("https://").or_else(|| address.trim().strip_prefix("http://"))?;
    let host = rest.split(['/', '?', '#', '\\']).next()?.rsplit('@').next()?.split(':').next()?;
    let fine = host.contains('.') && host.chars().all(|c| c.is_alphanumeric() || c == '.' || c == '-');
    text::clean(host.strip_prefix("www.").unwrap_or(host), 60).filter(|_| fine)
}

fn hidden_kind(path: &Path) -> Option<String> {
    let ext = path.extension().unwrap_or_default().to_string_lossy().to_lowercase();
    // A familiar extension already says it.
    if crate::kinds::kind_of(&ext) != crate::kinds::Kind::Other && !["dat", "bin", "data", "bak", "old"].contains(&ext.as_str()) {
        return None;
    }
    let mut start = Vec::new();
    open(path)?.take(64).read_to_end(&mut start).ok()?;
    kind_of_bytes(&start).map(|kind| format!("Inside, this is {kind}."))
}

fn kind_of_bytes(start: &[u8]) -> Option<&'static str> {
    const STARTS: &[(&[u8], &str)] = &[
        (b"SQLite format 3\0", "a database that a program keeps"),
        (b"PK\x03\x04", "a ZIP archive, or a file made like one"),
        (b"7z\xBC\xAF\x27\x1C", "a 7-Zip archive"),
        (b"Rar!\x1A\x07", "a RAR archive"),
        (b"\x1F\x8B", "a compressed file"),
        (b"\x28\xB5\x2F\xFD", "a compressed file"),
        (b"MSCF", "a Windows cabinet archive"),
        (b"%PDF-", "a PDF document"),
        (b"\x89PNG\r\n\x1A\n", "a PNG picture"),
        (b"\xFF\xD8\xFF", "a JPEG picture"),
        (b"GIF8", "a GIF picture"),
        (b"\x1A\x45\xDF\xA3", "a video in the MKV or WebM format"),
        (b"OggS", "sound in the Ogg format"),
        (b"fLaC", "sound in the FLAC format"),
        (b"ID3", "sound in the MP3 format"),
        (b"regf", "a part of the Windows registry"),
        (b"GGUF", "an AI model"),
        (b"vhdxfile", "a virtual disk"),
        (b"KDMV", "a virtual disk"),
        (b"PAGEDU", "a memory dump of a crash"),
        (b"MDMP", "a memory dump of a crash"),
        (b"UnityFS", "game data made with Unity"),
        (b"MZ", "a program or a part of one"),
    ];
    if let Some((_, kind)) = STARTS.iter().find(|(bytes, _)| start.starts_with(bytes)) {
        return Some(kind);
    }
    match (start.get(..4), start.get(4..8), start.get(8..12)) {
        (_, Some(b"ftyp"), _) => Some("a video, or a picture made like one"),
        (Some(b"RIFF"), _, Some(b"WAVE")) => Some("sound in the WAV format"),
        (Some(b"RIFF"), _, Some(b"AVI ")) => Some("a video in the AVI format"),
        (Some(b"RIFF"), _, Some(b"WEBP")) => Some("a WebP picture"),
        _ => None,
    }
}

/// "Blender by Blender Foundation" and its version, from the details that Explorer shows too.
fn program(path: &Path) -> (Option<String>, Option<String>) {
    let ext = path.extension().unwrap_or_default().to_string_lossy().to_lowercase();
    let is_program = ["exe", "dll", "sys", "ocx", "scr", "cpl"].contains(&ext.as_str());
    is_program.then(|| described(path)).flatten().map_or((None, None), |(text, version)| (Some(text), version))
}

fn described(path: &Path) -> Option<(String, Option<String>)> {
    let name = wide(path);
    let name = PCWSTR(name.as_ptr());
    let size = unsafe { GetFileVersionInfoSizeW(name, None) };
    if size == 0 || size > MOST_BYTES {
        return None;
    }
    // Windows reads numbers from it, so it must be aligned.
    let mut block = vec![0u64; size as usize / 8 + 1];
    unsafe { GetFileVersionInfoW(name, None, size, block.as_mut_ptr().cast()) }.ok()?;
    let read = |key: &str| -> Option<&[u16]> {
        let (mut value, mut units) = (std::ptr::null_mut::<c_void>(), 0u32);
        let found = unsafe { VerQueryValueW(block.as_ptr().cast(), PCWSTR(wide(key).as_ptr()), &mut value, &mut units) };
        let (from, to) = (block.as_ptr() as usize, block.as_ptr() as usize + size_of_val(block.as_slice()));
        let at = value as usize;
        // For text the length counts characters, for the languages bytes. The smaller count is safe for both.
        let room = to.checked_sub(at)? / 2;
        (found.as_bool() && at >= from && at % 2 == 0)
            .then(|| unsafe { std::slice::from_raw_parts(value as *const u16, room.min(units as usize)) })
    };
    let languages = read(r"\VarFileInfo\Translation").filter(|l| l.len() >= 2).map(|l| (l[0], l[1]));
    let languages = languages.into_iter().chain([(0x0409, 0x04B0), (0x0409, 0x04E4), (0, 0x04B0)]);
    for (language, page) in languages {
        let text = |field: &str| {
            let units = read(&format!(r"\StringFileInfo\{language:04x}{page:04x}\{field}"))?;
            text::clean(&from_wide(units).to_string_lossy(), 100)
        };
        let (what, product, maker) = (text("FileDescription"), text("ProductName"), text("CompanyName"));
        let Some(what) = what.or_else(|| product.clone()) else { continue };
        let of = product.filter(|p| !what.contains(p.as_str())).map_or(String::new(), |p| format!(", part of {p}"));
        let by = maker.map_or(String::new(), |m| format!(", by {}", m.trim_end_matches('.')));
        // Windows adds the name of the build after a space.
        let version = text("ProductVersion").and_then(|v| v.split(' ').next().map(String::from));
        return Some((format!("“{what}”{of}{by}."), version));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::testdir::TestDir;

    #[test]
    fn reads_who_made_a_program() {
        let notepad = Path::new(&std::env::var("SystemRoot").unwrap()).join(r"System32\kernel32.dll");
        let (text, facts) = look_inside(&notepad);
        let text = text.unwrap();
        assert!(facts.iter().any(|f| f.label == "Version" && f.value.starts_with("10.")), "{facts:?}");
        assert!(text.starts_with('“') && text.contains("Microsoft"), "{text}");
    }

    #[test]
    fn looks_past_the_name() {
        let dir = TestDir::new();
        let file = dir.file("cache.dat", b"SQLite format 3\0and more");
        assert_eq!(look_inside(&file).0.unwrap(), "Inside, this is a database that a program keeps.");
        assert_eq!(kind_of_bytes(b"\0\0\0\x18ftypmp42"), Some("a video, or a picture made like one"));
        for bytes in [&b""[..], b"R", b"RIFF", b"RIFF1234", b"hello world"] {
            assert_eq!(kind_of_bytes(bytes), None);
        }
        assert_eq!(look_inside(&dir.file("fake.exe", b"MZ nothing")), (None, vec![]));
        assert_eq!(look_inside(&dir.file("a.mp4", b"PK\x03\x04")), (None, vec![]));
        assert_eq!(look_inside(&dir.path("missing.dat")), (None, vec![]));
    }

    #[test]
    fn knows_where_a_file_came_from() {
        let dir = TestDir::new();
        let file = dir.file("a.bin", b"x");
        let note = "[ZoneTransfer]\r\nZoneId=3\r\nReferrerUrl=https://www.github.com/a?key=secret\r\nHostUrl=https://cdn.example.com/x\r\n";
        std::fs::write(format!("{}:Zone.Identifier", file.display()), note).unwrap();
        assert_eq!(look_inside(&file).1, [Fact::new("Downloaded from", "github.com")]);
        assert_eq!(site("https://user:pass@example.com:80/x"), Some("example.com".into()));
        for bad in ["", "about:internet", "https://", "https://localhost/x", "file:///C:/a.b", "https://a b.c/"] {
            assert_eq!(site(bad), None, "{bad}");
        }
    }
}
