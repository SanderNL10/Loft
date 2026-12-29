//! The tree as a CSV file that spreadsheets open safely.

use std::fs::{self, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::Path;

use crate::index::{Index, NodeId, flags};

/// Writes `root` and everything below it, largest first.
pub fn csv(index: &Index, root: NodeId, out: &Path) -> io::Result<()> {
    let mut part = out.as_os_str().to_owned();
    part.push(format!(".{}.part", std::process::id()));
    let part = Path::new(&part);
    let file = OpenOptions::new().write(true).create_new(true).open(part)?;
    let written = rows(index, root, BufWriter::new(file)).and_then(|()| fs::rename(part, out));
    if written.is_err() {
        let _ = fs::remove_file(part);
    }
    written
}

fn rows(index: &Index, root: NodeId, mut out: impl Write) -> io::Result<()> {
    out.write_all("\u{feff}Path,Type,Size,Size on disk,Files,Modified\r\n".as_bytes())?;
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        stack.extend(index.children(id).iter().rev());
        let path = index.path(id).map_or_else(|| index.name(id), |p| p.to_string_lossy().into_owned());
        let kind = if index.has(id, flags::SYNTHETIC) {
            "Other"
        } else if index.has(id, flags::LINK) {
            "Link"
        } else if index.is_folder(id) {
            "Folder"
        } else {
            "File"
        };
        write!(
            out,
            "{},{kind},{},{},{},{}\r\n",
            cell(&path),
            index.size(id),
            index.on_disk(id),
            index.files(id),
            iso(index.modified(id))
        )?;
    }
    out.flush()
}

fn cell(text: &str) -> String {
    // Spreadsheets run cells that start like this as formulas.
    let guard = if text.starts_with(['=', '+', '-', '@', '\t', '\r']) { "'" } else { "" };
    if text.contains([',', '"', '\r', '\n']) {
        format!("\"{guard}{}\"", text.replace('"', "\"\""))
    } else {
        format!("{guard}{text}")
    }
}

/// A Windows FILETIME as ISO 8601 UTC, or nothing when unknown.
fn iso(filetime: i64) -> String {
    if filetime <= 0 {
        return String::new();
    }
    let seconds = filetime / 10_000_000 - 11_644_473_600;
    let (days, time) = (seconds.div_euclid(86_400), seconds.rem_euclid(86_400));
    // Days to calendar date, after Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z", time / 3600, time / 60 % 60, time % 60)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::{IndexBuilder, Meta, ROOT, flags};
    use crate::ops::testdir::TestDir;
    use std::ffi::OsString;
    use std::fs;
    use std::os::windows::ffi::OsStringExt;
    use std::path::PathBuf;

    #[test]
    fn writes_quoted_safe_utf8() {
        let mut b = IndexBuilder::new(PathBuf::from(r"C:\"));
        let folder = b.add(ROOT, "a,b".as_ref(), Meta { flags: flags::FOLDER, ..Meta::default() });
        // 2026-01-02T03:04:05Z
        let modified = 134_117_966_450_000_000;
        b.add(folder, "say \"hi\"".as_ref(), Meta { size: 3, on_disk: 4096, modified, flags: 0 });
        b.add(ROOT, &OsString::from_wide(&[0x61, 0xD800]), Meta::default());
        b.add(ROOT, "=cmd".as_ref(), Meta { flags: flags::SYNTHETIC, on_disk: 1, ..Meta::default() });
        let index = b.finish();
        let dir = TestDir::new();
        let out = dir.file("out.csv", b"old");
        csv(&index, ROOT, &out).unwrap();
        let text = fs::read_to_string(&out).unwrap();
        let lines: Vec<_> = text.strip_prefix('\u{feff}').unwrap().split("\r\n").collect();
        assert_eq!(lines[0], "Path,Type,Size,Size on disk,Files,Modified");
        assert_eq!(lines[1], r"C:\,Folder,3,4097,2,");
        assert!(lines.contains(&r#""C:\a,b",Folder,3,4096,1,"#), "{text}");
        assert!(lines.contains(&r#""C:\a,b\say ""hi""",File,3,4096,1,2026-01-02T03:04:05Z"#), "{text}");
        assert!(lines.contains(&"C:\\a\u{fffd},File,0,0,1,"), "{text}");
        assert!(lines.contains(&"'=cmd,Other,0,1,0,"), "{text}");
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1, "temporary file left behind");
    }

    #[test]
    fn cells_cannot_start_a_formula() {
        for start in ["=", "+", "-", "@"] {
            assert_eq!(cell(&format!("{start}1")), format!("'{start}1"));
        }
        assert_eq!(cell("=a,b"), "\"'=a,b\"");
        assert_eq!(cell("plain"), "plain");
    }
}
