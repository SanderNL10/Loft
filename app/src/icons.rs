//! The file and folder icons. Drawn by `assets/icons.py`, chosen by `loft_core::kinds`.

use std::cell::RefCell;
use std::collections::HashMap;

use loft_core::index::{Index, NodeId, flags};
use loft_core::kinds::{Kind, folder_icon, folder_icon_in};
use slint::Image;

macro_rules! drawings {
    ($($name:literal)*) => {
        &[$(($name, include_bytes!(concat!("../ui/icons/", $name, ".svg")))),*]
    };
}

const DRAWINGS: &[(&str, &[u8])] = drawings! {
    "file-app" "file-archive" "file-audio" "file-backup" "file-code" "file-data" "file-disc" "file-document"
    "file-file" "file-font" "file-game" "file-image" "file-model" "file-pdf" "file-sheet" "file-shortcut"
    "file-system" "file-video"
    "dir-appdata" "dir-bin" "dir-cloud" "dir-desktop" "dir-documents" "dir-downloads" "dir-folder" "dir-folder-open"
    "dir-games" "dir-locked" "dir-music" "dir-pictures" "dir-programs" "dir-users" "dir-videos" "dir-windows"
};

fn drawing(name: &str) -> Image {
    thread_local!(static LOADED: RefCell<HashMap<&'static str, Image>> = RefCell::default());
    let Some(&(name, svg)) = DRAWINGS.iter().find(|d| d.0 == name) else { return Image::default() };
    LOADED.with_borrow_mut(|all| {
        all.entry(name).or_insert_with(|| Image::load_from_svg_data(svg).unwrap_or_default()).clone()
    })
}

/// The icon of a file type, by its position in `Index::types`.
pub fn file(index: &Index, ext: u16) -> Image {
    drawing(&format!("file-{}", index.type_icon(ext)))
}

pub fn folder(name: &str) -> Image {
    drawing(&format!("dir-{}", folder_icon(&name.to_lowercase())))
}

/// The icon of an entry. An ordinary folder opens its eyes when it is open.
pub fn of(index: &Index, id: NodeId, open: bool) -> Image {
    if index.has(id, flags::DENIED) {
        return drawing("dir-locked");
    }
    if !index.is_folder(id) {
        return file(index, index.ext(id));
    }
    let name = |id| index.name(id).to_lowercase();
    let above = index.parent(id);
    match folder_icon_in(&name(id), [&name(above), &name(index.parent(above))]) {
        "folder" if open => drawing("dir-folder-open"),
        name => drawing(&format!("dir-{name}")),
    }
}

pub fn kind(kind: Kind) -> Image {
    drawing(match kind {
        Kind::Video => "file-video",
        Kind::Image => "file-image",
        Kind::Audio => "file-audio",
        Kind::Archive => "file-archive",
        Kind::App => "file-app",
        Kind::System => "file-system",
        Kind::Document => "file-document",
        Kind::Code => "file-code",
        Kind::Game => "file-game",
        Kind::Other => "file-file",
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use loft_core::kinds::{KINDS, icon_of};

    #[test]
    fn every_icon_has_a_drawing() {
        for ext in ["mp4", "png", "mp3", "zip", "iso", "bak", "exe", "dll", "txt", "pdf", "csv", "ttf", "rs", "json", "pak", "fbx", "lnk", "", "?"] {
            assert!(drawing(&format!("file-{}", icon_of(ext))).size().width > 0, "{ext}");
        }
        for name in ["Users", "Windows", "Program Files", "Downloads", "Videos", "Pictures", "Music", "Documents", "Desktop", "AppData", "Steam", "OneDrive", "x"] {
            assert!(folder(name).size().width > 0, "{name}");
        }
        assert!(KINDS.iter().all(|&k| kind(k).size().width > 0));
    }
}
