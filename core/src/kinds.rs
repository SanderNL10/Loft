//! What a file is, judged by its extension. One color and one icon family per kind, everywhere in the app.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Kind {
    Video,
    Image,
    Audio,
    Archive,
    App,
    System,
    Document,
    Code,
    Game,
    Other,
}

pub const KINDS: [Kind; 10] = [
    Kind::Video,
    Kind::Image,
    Kind::Audio,
    Kind::Archive,
    Kind::App,
    Kind::System,
    Kind::Document,
    Kind::Code,
    Kind::Game,
    Kind::Other,
];

/// (icon, kind, extensions). The icon is the file name in `app/ui/icons` without "file-".
const TABLE: &[(&str, Kind, &str)] = &[
    (
        "video",
        Kind::Video,
        "mp4 mkv avi mov wmv webm m4v mpg mpeg flv ts m2ts vob 3gp ogv mts braw r3d bik bk2 mxf ogm divx asf rmvb f4v hevc mpv insv",
    ),
    (
        "image",
        Kind::Image,
        "jpg jpeg png gif webp heic heif avif bmp tif tiff svg ico raw cr2 cr3 nef arw dng orf rw2 psd psb ai xcf kra clip afphoto exr hdr tga dds jxl jfif icns cur ani apng indd sketch fig cdr eps rwl pef srw x3f jp2",
    ),
    ("audio", Kind::Audio, "mp3 flac wav m4a ogg opus aac wma aiff aif mid midi wem bnk ape alac mka amr dsf dff ac3 dts flp als cda caf"),
    ("archive", Kind::Archive, "zip rar 7z tar gz tgz bz2 xz zst lz4 cab nupkg jar apk xapk whl crate aab ipa deb rpm lzh lzma tbz tbz2 txz br ace arj war sitx"),
    ("disc", Kind::Archive, "iso img vhd vhdx vmdk vdi qcow2 wim esd dmg avhdx vfd nrg mdx ova cso"),
    ("backup", Kind::Archive, "bak old bkf tib tibx mrimg gho backup bup bkp wbcat"),
    ("app", Kind::App, "exe msi msix msixbundle appx appxbundle bat cmd com scr msp msu appinstaller xbap appimage"),
    (
        "system",
        Kind::System,
        "dll sys drv ocx mui cat inf pdb lib so etl evtx regtrans-ms blf cpl efi nls tlb winmd mum manifest pf lock ax mof admx adml library-ms sdb hiv rll",
    ),
    (
        "document",
        Kind::Document,
        "doc docx odt rtf txt md pages ppt pptx odp key epub mobi one eml msg pst ost log tex azw azw3 cbz cbr fb2 vsdx mpp ics vcf srt ass sub vtt pub wpd",
    ),
    ("pdf", Kind::Document, "pdf xps djvu"),
    ("sheet", Kind::Document, "xls xlsx xlsm xlsb ods csv tsv numbers"),
    ("font", Kind::Document, "ttf otf woff woff2 ttc fon eot"),
    (
        "code",
        Kind::Code,
        "rs js mjs cjs tsx jsx py c cc cpp h hpp cs java kt go rb php swift html htm css scss lua sh ps1 psm1 sql vue dart zig asm wasm pyc map o obj rlib rmeta class gradle kts ipynb exp pch ipch ilk tlog r jl ex exs erl clj scala svelte astro d dex",
    ),
    (
        "data",
        Kind::Code,
        "json xml db sqlite sqlite3 db3 parquet yaml yml toml ini cfg dat bin data ldb mdb accdb pack idx npy npz safetensors gguf onnx pt pth ckpt mdf ldf wal jsonl ndjson arrow feather h5 hdf5 ggml tfrecord avro db-wal db-shm sqlite-wal kdbx realm mbtiles osm geojson",
    ),
    (
        "game",
        Kind::Game,
        "pak vpk ucas utoc uasset umap bsa ba2 esm esp wad assets ress resource bundle unity3d forge rpf big pck gcf vdf rofl nca nsp xci chd rvz iwd ff pkg sga arc upk usm bsp vmt vtf mdl w3x mpq pk3 pk4 xnb wotmod mcworld mcpack mcaddon mca schematic litematic gba nds 3ds cia wbfs gcm pbp z64 n64 sfc sav pbo cpk ypf scs acf rpyc",
    ),
    ("model", Kind::Game, "blend blend1 fbx stl gltf glb 3mf step stp max c4d mb usd usdz ztl skp dwg iges igs sldprt sldasm f3d ply abc vdb vrm gcode dxf blend2 lwo x3d spp sbsar"),
    ("shortcut", Kind::Other, "lnk url"),
];

fn find(ext: &str) -> Option<&'static (&'static str, Kind, &'static str)> {
    TABLE.iter().find(|(_, _, all)| !ext.is_empty() && all.split(' ').any(|e| e == ext))
}

/// `ext` in lower case without the dot.
pub fn kind_of(ext: &str) -> Kind {
    find(ext).map_or(Kind::Other, |f| f.1)
}

pub fn icon_of(ext: &str) -> &'static str {
    find(ext).map_or("file", |f| f.0)
}

/// Icon of a folder that Windows or games give a meaning, by its name in lower case.
pub fn folder_icon(name: &str) -> &'static str {
    match name {
        "$recycle.bin" => "bin",
        "users" => "users",
        "windows" | "windows.old" | "winsxs" | "system32" | "syswow64" => "windows",
        "program files" | "program files (x86)" | "programs" | "windowsapps" => "programs",
        "downloads" => "downloads",
        "videos" | "movies" | "captures" => "videos",
        "pictures" | "photos" | "screenshots" | "camera roll" => "pictures",
        "music" => "music",
        "documents" => "documents",
        "desktop" => "desktop",
        "appdata" | "programdata" | "local" | "roaming" | "locallow" => "appdata",
        "steam" | "steamapps" | "curseforge" | "prismlauncher" | "modrinthapp" | "roblox" | "steamlibrary" | "epic games" | "games" | "gog galaxy" | "ubisoft"
        | "riot games" | "xboxgames" | "battle.net" | "ea games" | "saved games" | "my games" | "gog games" | "epic" | "minecraft"
        | ".minecraft" => "games",
        "onedrive" | "dropbox" | "google drive" | "icloud drive" | "icloudphotos" => "cloud",
        _ => "folder",
    }
}

/// The icon of a folder by its own name, or else by the folder it is in. All in lower case, nearest first.
pub fn folder_icon_in(name: &str, above: [&str; 2]) -> &'static str {
    match (folder_icon(name), above) {
        ("folder", ["common", "steamapps"] | ["epic games" | "xboxgames" | "gog games" | "riot games" | "ea games", _]) => "games",
        ("folder", ["games", "ubisoft game launcher"]) => "games",
        ("folder", ["program files" | "program files (x86)" | "windowsapps", _] | ["programs", "local"]) => "programs",
        (icon, _) => icon,
    }
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Video => "Video",
            Self::Image => "Pictures",
            Self::Audio => "Audio",
            Self::Archive => "Archives",
            Self::App => "Apps",
            Self::System => "System",
            Self::Document => "Documents",
            Self::Code => "Code and data",
            Self::Game => "Games and 3D",
            Self::Other => "Other",
        }
    }

    pub fn color(self) -> [u8; 3] {
        match self {
            Self::Video => [0x8E, 0x98, 0xF5],
            Self::Image => [0x4F, 0xC3, 0xAE],
            Self::Audio => [0xEE, 0x86, 0xB7],
            Self::Archive => [0xF0, 0xC0, 0x4F],
            Self::App => [0xFF, 0x94, 0x66],
            Self::System => [0x9A, 0x9A, 0xA1],
            Self::Document => [0x6D, 0xB6, 0xF2],
            Self::Code => [0xA2, 0xD2, 0x66],
            Self::Game => [0xC5, 0x8B, 0xF2],
            Self::Other => [0x77, 0x77, 0x7D],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn every_extension_is_listed_once() {
        let mut seen = HashSet::new();
        for ext in TABLE.iter().flat_map(|t| t.2.split(' ')) {
            assert!(seen.insert(ext), "{ext} is listed twice");
            assert_eq!(ext, ext.to_lowercase());
        }
    }

    #[test]
    fn games_and_programs_have_their_icon() {
        assert_eq!(folder_icon_in("hades", ["common", "steamapps"]), "games");
        assert_eq!(folder_icon_in("hades", ["common", "stuff"]), "folder");
        assert_eq!(folder_icon_in("blender", ["program files", ""]), "programs");
        assert_eq!(folder_icon_in("epic games", ["program files", ""]), "games");
    }

    #[test]
    fn kinds_match_their_position() {
        for (i, kind) in KINDS.iter().enumerate() {
            assert_eq!(*kind as usize, i);
        }
        assert_eq!((kind_of("mp4"), kind_of("nope"), kind_of("")), (Kind::Video, Kind::Other, Kind::Other));
        assert_eq!((icon_of("pdf"), icon_of("iso"), folder_icon("downloads")), ("pdf", "disc", "downloads"));
    }
}
