//! Developer option: `--shot` saves a picture of one page and quits.

use std::cell::Cell;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use slint::{ComponentHandle, Rgba8Pixel, SharedPixelBuffer, Timer, TimerMode};

use crate::state::{State, with};
use crate::{Action, MainWindow, Page};

const SETTLE: Duration = Duration::from_millis(1200);
const GIVE_UP: Duration = Duration::from_secs(90);

/// Brings up the wanted page. The extra names reach states that otherwise need a mouse.
fn visit(s: &mut State, page: &str) {
    match page {
        "start" => s.show(Page::Start),
        "map" => s.show(Page::Map),
        "largest" => s.show(Page::Largest),
        "duplicates" => {
            s.show(Page::Duplicates);
            s.find_dupes();
        }
        "cleanup" => s.show(Page::Cleanup),
        "settings" => s.show(Page::Settings),
        "deleted" => {
            s.sample_recent();
            s.show(Page::Deleted);
        }
        "toast" => s.toast_undo("Moved 4.20 GB to the Recycle Bin", 0, true),
        "toast-off" => s.toast_undo("Deleted 4.20 GB. This cannot be undone.", 0, false),
        "open" => {
            s.toggle(0);
            s.select_row(1, false, false);
        }
        "zoom" => {
            s.show(Page::Map);
            let first = s.index.as_ref().and_then(|i| i.children(0).iter().copied().find(|&c| i.is_folder(c)));
            if let Some(folder) = first {
                s.selection_edit(|x| x.only(folder));
                s.act(Action::Zoom);
            }
        }
        "kind" => {
            s.show(Page::Map);
            s.pick_type(0);
        }
        "box" => {
            let first = s.index.as_ref().and_then(|i| i.children(0).iter().copied().find(|&c| i.is_folder(c)));
            s.open_box(first.map_or(-1, |f| f as i32));
        }
        "search" => s.search("film"),
        // Selects a file deep down from another page, then goes back to the tree.
        "reveal" => {
            s.show(Page::Map);
            let deep = s.index.as_ref().and_then(|i| i.all_files().max_by_key(|&f| crate::map::chain(i, f).len()));
            if let Some(file) = deep {
                s.selection_edit(|x| x.only(file));
                s.show(Page::Folders);
            }
        }
        // Only asks: nothing is removed without an answer.
        "dialog" => {
            s.select_row(0, false, false);
            s.act(Action::Recycle);
        }
        // The question about a file of Windows, without anything behind it.
        "warning" | "warning-over" => {
            let mut dialog = crate::actions::DialogText {
                title: "Delete “notepad.exe” permanently?".into(),
                text: "Part of Windows. 352 KB in 1 file. This cannot be undone.".into(),
                path: r"C:\Windows\notepad.exe".into(),
                button: "Delete",
                ..Default::default()
            };
            dialog.warn();
            s.show_dialog(&dialog);
        }
        _ => {}
    }
}

/// Waits for the work to finish, goes to the page, lets the animations end and saves.
pub fn take(window: &MainWindow, out: PathBuf, page: String) -> Timer {
    let timer = Timer::default();
    let weak = window.as_weak();
    let started = Instant::now();
    let visited = Cell::new(false);
    let quiet = Cell::new(None::<Instant>);
    timer.start(TimerMode::Repeated, Duration::from_millis(100), move || {
        // The one page that must not wait for the scan to end.
        let now = page == "scanning" && started.elapsed() > SETTLE;
        let late = now || started.elapsed() > GIVE_UP;
        let counting = page == "warning-over" && with(|s| s.app().get_dialog_wait() > 0) == Some(true);
        if (counting || with(|s| s.idle()) != Some(true)) && !late {
            quiet.set(None);
            return;
        }
        let since = quiet.get().unwrap_or_else(Instant::now);
        quiet.set(Some(since));
        if since.elapsed() < SETTLE && !late {
            return;
        }
        if !visited.replace(true) && !late {
            with(|s| visit(s, &page));
            quiet.set(None);
            return;
        }
        if let Some(window) = weak.upgrade() {
            match window.window().take_snapshot().map_err(|e| e.to_string()) {
                Ok(picture) => {
                    if let Err(e) = save(&out, &picture) {
                        eprintln!("Could not save the picture: {e}");
                    }
                }
                Err(e) => eprintln!("Could not take the picture: {e}"),
            }
        }
        let _ = slint::quit_event_loop();
    });
    timer
}

fn save(out: &Path, picture: &SharedPixelBuffer<Rgba8Pixel>) -> io::Result<()> {
    let (width, height) = (picture.width(), picture.height());
    let rgb: Vec<u8> = picture.as_slice().iter().flat_map(|p| [p.r, p.g, p.b]).collect();
    let bytes = if out.extension().is_some_and(|e| e.eq_ignore_ascii_case("ppm")) {
        let mut ppm = format!("P6\n{width} {height}\n255\n").into_bytes();
        ppm.extend_from_slice(&rgb);
        ppm
    } else {
        png(width, height, &rgb)
    };
    std::fs::write(out, bytes)
}

/// A PNG without compression, which needs no library.
fn png(width: u32, height: u32, rgb: &[u8]) -> Vec<u8> {
    let mut lines = Vec::with_capacity(rgb.len() + height as usize);
    for line in rgb.chunks(width as usize * 3) {
        lines.push(0);
        lines.extend_from_slice(line);
    }
    let mut data = vec![0x78, 0x01];
    let blocks = lines.chunks(0xffff);
    let last = blocks.len().saturating_sub(1);
    for (i, block) in blocks.enumerate() {
        let len = block.len() as u16;
        data.push(u8::from(i == last));
        data.extend_from_slice(&len.to_le_bytes());
        data.extend_from_slice(&(!len).to_le_bytes());
        data.extend_from_slice(block);
    }
    let (a, b) = lines.iter().fold((1u32, 0u32), |(a, b), &x| {
        let a = (a + u32::from(x)) % 65521;
        (a, (b + a) % 65521)
    });
    data.extend_from_slice(&((b << 16) | a).to_be_bytes());

    let mut header = [width.to_be_bytes(), height.to_be_bytes()].concat();
    header.extend_from_slice(&[8, 2, 0, 0, 0]);
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    for (kind, body) in [(b"IHDR", header), (b"IDAT", data), (b"IEND", Vec::new())] {
        out.extend_from_slice(&(body.len() as u32).to_be_bytes());
        let from = out.len();
        out.extend_from_slice(kind);
        out.extend_from_slice(&body);
        let sum = crc(&out[from..]);
        out.extend_from_slice(&sum.to_be_bytes());
    }
    out
}

fn crc(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(!0u32, |crc, &byte| {
        (0..8).fold(crc ^ u32::from(byte), |c, _| (c >> 1) ^ (0xedb8_8320 & (c & 1).wrapping_neg()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_checksums() {
        assert_eq!(crc(b"123456789"), 0xCBF4_3926);
        let image = png(1, 1, &[1, 2, 3]);
        assert!(image.starts_with(b"\x89PNG") && image.ends_with(&[0xAE, 0x42, 0x60, 0x82]));
    }
}
