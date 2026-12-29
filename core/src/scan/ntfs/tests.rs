use std::collections::BTreeMap;

use super::*;

const FIXTURE: &[u8] = include_bytes!("../../../tests/fixtures/F-mft-raw.bin");
const RECORD: usize = 1024;

fn fixture_index() -> Index {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/F-mft-raw.bin");
    scan_mft_file(&path, RECORD, false).unwrap()
}

/// Relative path (with `/`) to entry, without Windows' own folder and NTFS itself.
fn entries(index: &Index) -> BTreeMap<String, NodeId> {
    let mut all = BTreeMap::new();
    for id in 1..index.len() as NodeId {
        let Some(path) = index.path(id) else { continue };
        let relative = path.strip_prefix(index.root_path()).unwrap().to_string_lossy().replace('\\', "/");
        if !relative.starts_with("System Volume Information") {
            assert!(all.insert(relative, id).is_none());
        }
    }
    all
}

#[test]
fn fast_and_standard_agree() {
    const F: u8 = flags::FOLDER;
    const HARD: u8 = flags::HARD_LINK;
    let mut expected: Vec<(String, u64, u8)> = [
        ("Deep", 123_456, F),
        ("Empty folder", 0, F),
        ("Many", (1..=600).map(|i| 100 + 7 * i).sum(), F),
        ("Media", 41_500_000, F),
        ("Media/Films", 39_000_000, F),
        ("Media/Films/big one.mp4", 30_000_000, 0),
        ("Media/Films/clip.mkv", 9_000_000, 0),
        ("Media/photo.jpg", 2_500_000, 0),
        // compressed, the original report and its copy, sparse, streams and the small ones.
        ("Work", 4_000_000 + 2 * 700_001 + 200_000_000 + 5_000 + 11 + 6, F),
        ("Work/Docs", 700_001, F),
        ("Work/Docs/report.pdf", 700_001, 0),
        ("Work/compressed.log", 4_000_000, 0),
        ("Work/film hardlink.mp4", 0, HARD),
        ("Work/junction to Media", 0, F | flags::LINK),
        ("Work/naïve 日本語 😀.txt", 5_000, 0),
        ("Work/report copy.pdf", 700_001, 0),
        ("Work/sparse.img", 200_000_000, 0),
        ("Work/tiny.txt", 11, 0),
        ("Work/with stream.txt", 6, 0),
        ("Work/zero.bin", 0, 0),
    ]
    .map(|(p, s, f)| (p.to_string(), s, f))
    .into();
    let mut deep = "Deep".to_string();
    for level in 1..=14 {
        deep = format!("{deep}/a rather long folder name {level}");
        expected.push((deep.clone(), 123_456, F));
    }
    expected.push((format!("{deep}/bottom.bin"), 123_456, 0));
    for i in 1..=600 {
        expected.push((format!("Many/f{i}.dat"), 100 + 7 * i, 0));
    }
    for i in 1..=40 {
        expected.push((format!("Many/a long hard link name to force an attribute list number {i}.pdf"), 0, HARD));
    }

    let index = fixture_index();
    let found = entries(&index);
    let got: BTreeMap<_, _> = found
        .iter()
        .map(|(p, &id)| {
            let shown = [F, flags::LINK, HARD].into_iter().filter(|&f| index.has(id, f)).fold(0, |a, f| a | f);
            (p.clone(), (index.size(id), shown))
        })
        .collect();
    let expected: BTreeMap<_, _> = expected.into_iter().map(|(p, s, f)| (p, (s, f))).collect();
    assert_eq!(got, expected);

    let on_disk = |p: &str| index.on_disk(found[p]);
    assert!(on_disk("Work/compressed.log") < 400_000);
    assert!(on_disk("Work/sparse.img") < 2_000_000);
    assert!(on_disk("Work/with stream.txt") >= 300_000);
    assert!(index.modified(found["Work/with stream.txt"]) > 130_000_000_000_000_000);
    assert_eq!(on_disk("Media/Films/big one.mp4"), 30_000_000u64.next_multiple_of(4096));
    assert_eq!(on_disk("Work/film hardlink.mp4"), 0);
    assert_eq!(index.children(found["Work/junction to Media"]), [] as [NodeId; 0]);

    let names: Vec<_> = index.children(ROOT).iter().map(|&c| index.name(c)).collect();
    assert!(names.iter().any(|n| n == "System files (NTFS)"), "{names:?}");
    assert!(!names.iter().any(|n| n == "Lost items" || n.starts_with('$')), "{names:?}");
}

#[test]
#[ignore = "needs the F: test disk the fixture was taken from"]
fn sizes_and_times_are_what_windows_reports() {
    use std::os::windows::fs::MetadataExt;
    let index = fixture_index();
    for (path, id) in entries(&index) {
        let live = std::fs::symlink_metadata(Path::new(r"F:\").join(&path)).unwrap();
        assert_eq!(index.modified(id), live.last_write_time() as i64, "{path}");
        if !index.has(id, flags::FOLDER | flags::HARD_LINK) {
            assert_eq!(index.size(id), live.len(), "{path}");
        }
    }
}

/// The fixture placed where a volume would hold it, with a boot sector in front.
struct Image {
    boot: Vec<u8>,
    table_at: u64,
    largest_read: usize,
}

impl ReadAt for Image {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        assert!(offset % 512 == 0 && buf.len() % 512 == 0, "unaligned read");
        self.largest_read = self.largest_read.max(buf.len());
        for (i, byte) in buf.iter_mut().enumerate() {
            let at = offset + i as u64;
            *byte = if at >= self.table_at {
                FIXTURE.get((at - self.table_at) as usize).copied().unwrap_or(0)
            } else {
                self.boot.get(at as usize).copied().unwrap_or(0)
            };
        }
        Ok(())
    }
}

fn boot_sector() -> Vec<u8> {
    let mut b = vec![0; 512];
    b[3..11].copy_from_slice(b"NTFS    ");
    b[11..13].copy_from_slice(&512u16.to_le_bytes());
    b[13] = 8;
    b[40..48].copy_from_slice(&1_048_576u64.to_le_bytes());
    // Where F: had its table, matching the runs inside record 0.
    b[48..56].copy_from_slice(&42_320u64.to_le_bytes());
    b[64] = 0xF6;
    b[72..80].copy_from_slice(&7u64.to_le_bytes());
    b
}

#[test]
fn a_volume_image_gives_the_same_tree() {
    let boot = parse_boot(&boot_sector()).unwrap();
    assert_eq!((boot.cluster, boot.record, boot.serial), (4096, 1024, 7));
    let mut image = Image { boot: boot_sector(), table_at: boot.mft, largest_read: 0 };
    let table = read_table(&mut image, &boot, None).unwrap();
    let index = table.into_tree(PathBuf::from(r"X:\"), &|| false).unwrap().finish();
    assert_eq!(entries(&index).len(), entries(&fixture_index()).len());
    assert_eq!(index.on_disk(ROOT), fixture_index().on_disk(ROOT));
    assert!(image.largest_read <= CHUNK);
}

#[test]
fn bad_boot_sectors_are_refused() {
    let mut b = boot_sector();
    assert!(parse_boot(&b[..40]).is_none());
    for (at, value) in [(3, b'X'), (13, 0), (13, 200), (64, 0x80), (12, 0xFF)] {
        let keep = b[at];
        b[at] = value;
        assert!(parse_boot(&b).is_none(), "{at}");
        b[at] = keep;
    }
}

/// Records of the fixture that are in use, with fixups put back.
fn good_records() -> Vec<Vec<u8>> {
    FIXTURE
        .chunks_exact(RECORD)
        .filter(|r| r.starts_with(b"FILE") && r[22] & 1 != 0)
        .map(|r| {
            let mut r = r.to_vec();
            apply_fixups(&mut r).unwrap();
            r
        })
        .collect()
}

fn count(data: &[u8]) -> usize {
    let mut out = Parsed::default();
    parse_records(data, RECORD, true, 100, &mut out);
    out.records.len()
}

#[test]
fn corrupt_records_never_panic() {
    let records = good_records();
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    let mut random = move |below: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % below as u64) as usize
    };
    let mut table = Table::default();
    for round in 0..20_000 {
        let mut record = records[random(records.len())].clone();
        for _ in 0..1 + random(8) {
            // Half of the damage goes to the headers, where the lengths and offsets are.
            let at = if random(2) == 0 { random(128) } else { random(RECORD) };
            record[at] = [0, 0xFF, 0x80, random(256) as u8][random(4)];
        }
        let cut = if round % 10 == 0 { random(RECORD) } else { RECORD };
        let mut out = Parsed::default();
        parse_records(&record[..cut], RECORD, round % 3 != 0, random(2000) as u64, &mut out);
        table.merge(out);
        if round % 500 == 499 {
            std::mem::take(&mut table).into_tree(PathBuf::from(r"X:\"), &|| false).unwrap().finish();
        }
    }
    for length in [0, 1, 511, 1024, 1500] {
        parse_records(&FIXTURE[..length], RECORD, false, 0, &mut Parsed::default());
    }
    parse_records(FIXTURE, 0, false, 0, &mut Parsed::default());
}

#[test]
fn attributes_that_do_not_fit_skip_the_record() {
    let record = good_records().remove(0);
    assert_eq!(count(&record), 1);
    let first = usize::from(u16_at(&record, 20).unwrap());
    for length in [0u32, 8, 5000, u32::MAX] {
        let mut broken = record.clone();
        broken[first + 4..first + 8].copy_from_slice(&length.to_le_bytes());
        assert_eq!(count(&broken), 0, "{length}");
    }
    let mut torn = FIXTURE[..RECORD].to_vec();
    torn[510] ^= 1;
    let mut out = Parsed::default();
    parse_records(&torn, RECORD, false, 0, &mut out);
    assert!(out.records.is_empty());
}

#[test]
fn extended_attributes_do_not_make_a_cloud_file() {
    for (attributes, cloud) in [(0x20u32, false), (0x0004_0020, false), (0x0040_0020, true)] {
        let mut data = vec![0u8; 24 + 48];
        data[16] = 48;
        data[20] = 24;
        data[24 + 32..24 + 36].copy_from_slice(&attributes.to_le_bytes());
        let mut record =
            Record { number: 30, sequence: 1, base: 0, folder: false, flags: 0, size: 5, on_disk: 5, modified: 0 };
        let attribute = Attribute { kind: 0x10, id: 0, name: &[], data: &data };
        read_attribute(&attribute, 30, false, &mut record, &mut Parsed::default()).unwrap();
        assert_eq!(record.flags & flags::CLOUD != 0, cloud, "{attributes:#x}");
    }
}

#[test]
fn parent_cycles_end() {
    let mut part = Parsed::default();
    let record = |number, folder, size| Record {
        number,
        sequence: 1,
        base: 0,
        folder,
        flags: 0,
        size,
        on_disk: size,
        modified: 0,
    };
    let add = |part: &mut Parsed, number: u32, folder: bool, parent: u64, name: &str| {
        part.records.push(record(number, folder, 10));
        let start = part.units.len();
        part.units.extend(name.encode_utf16());
        let length = (part.units.len() - start) as u8;
        part.names.push(Name { record: number, in_extension: false, id: 0, parent, start, length });
    };
    let at = |number: u64| number | 1 << 48;
    add(&mut part, ROOT_RECORD, true, at(5), ".");
    add(&mut part, 20, true, at(21), "a");
    add(&mut part, 21, true, at(20), "b");
    add(&mut part, 22, false, at(20), "in the cycle");
    add(&mut part, 23, true, at(23), "self");
    add(&mut part, 24, false, at(5), "fine");
    add(&mut part, 25, false, 5 | 9 << 48, "stale parent");
    add(&mut part, 26, false, at(9999), "no parent");
    let mut table = Table::default();
    table.merge(part);
    let index = table.into_tree(PathBuf::from(r"X:\"), &|| false).unwrap().finish();
    let top: Vec<_> = index.children(ROOT).iter().map(|&c| index.name(c)).collect();
    assert!(top.contains(&"fine".to_string()) && top.contains(&"Lost items".to_string()), "{top:?}");
    let lost = *index.children(ROOT).iter().find(|&&c| index.name(c) == "Lost items").unwrap();
    assert_eq!(index.children(lost).len(), 6);
    assert_eq!(index.path(index.children(lost)[0]), None);
}
