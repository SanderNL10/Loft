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

use crate::ops::{from_wide, wide};

const MOST_BYTES: u32 = 1 << 20;

/// One sentence about a file. Reads from it, so call it from a worker, and not for files that are only in the cloud.
pub fn look_inside(path: &Path) -> Option<String> {
    let ext = path.extension().unwrap_or_default().to_string_lossy().to_lowercase();
    if ["exe", "dll", "sys", "ocx", "scr", "cpl", "msix"].contains(&ext.as_str()) {
        return version(path);
    }
    // A familiar extension already says it.
    if crate::kinds::kind_of(&ext) != crate::kinds::Kind::Other && !["dat", "bin", "data", "bak", "old"].contains(&ext.as_str()) {
        return None;
    }
    let mut start = Vec::new();
    let file: File = OpenOptions::new()
        .read(true)
        .custom_flags((FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_OPEN_NO_RECALL).0)
        .open(path)
        .ok()?;
    file.take(64).read_to_end(&mut start).ok()?;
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

/// "Blender by Blender Foundation", from the details that Explorer shows too.
fn version(path: &Path) -> Option<String> {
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
            let text: String = from_wide(units).to_string_lossy().chars().filter(|c| !c.is_control()).take(100).collect();
            Some(text.trim().to_string()).filter(|t| !t.is_empty())
        };
        let (what, product, maker) = (text("FileDescription"), text("ProductName"), text("CompanyName"));
        let Some(what) = what.or_else(|| product.clone()) else { continue };
        let of = product.filter(|p| !what.contains(p.as_str())).map_or(String::new(), |p| format!(", part of {p}"));
        let by = maker.map_or(String::new(), |m| format!(", by {}", m.trim_end_matches('.')));
        return Some(format!("“{what}”{of}{by}."));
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
        let text = look_inside(&notepad).unwrap();
        assert!(text.starts_with('“') && text.contains("Microsoft"), "{text}");
    }

    #[test]
    fn looks_past_the_name() {
        let dir = TestDir::new();
        let file = dir.file("cache.dat", b"SQLite format 3\0and more");
        assert_eq!(look_inside(&file).unwrap(), "Inside, this is a database that a program keeps.");
        assert_eq!(kind_of_bytes(b"\0\0\0\x18ftypmp42"), Some("a video, or a picture made like one"));
        for bytes in [&b""[..], b"R", b"RIFF", b"RIFF1234", b"hello world"] {
            assert_eq!(kind_of_bytes(bytes), None);
        }
        assert_eq!(look_inside(&dir.file("fake.exe", b"MZ nothing")), None);
        assert_eq!(look_inside(&dir.file("a.mp4", b"PK\x03\x04")), None);
        assert_eq!(look_inside(&dir.path("missing.dat")), None);
    }
}
