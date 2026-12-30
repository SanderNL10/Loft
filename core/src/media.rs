//! Length, dimensions and origin of pictures, video and sound, and what is in a ZIP, read from the files themselves.
//! These files come from anywhere, so every number in them is checked and every loop has an end.

use std::io::{Read, Seek, SeekFrom};

use crate::known::Fact;
use crate::text;

fn be(bytes: &[u8]) -> u64 {
    bytes.iter().take(8).fold(0, |n, &b| n << 8 | u64::from(b))
}

fn le(bytes: &[u8]) -> u64 {
    bytes.iter().take(8).rev().fold(0, |n, &b| n << 8 | u64::from(b))
}

fn dimensions(width: u64, height: u64) -> Option<Fact> {
    // Zero or larger than any format allows is broken data.
    let fine = (1..=1_000_000).contains(&width) && (1..=1_000_000).contains(&height);
    fine.then(|| Fact::new("Dimensions", format!("{width} × {height}")))
}

fn duration(seconds: f64) -> Option<Fact> {
    (0.5..=3_600_000.0).contains(&seconds).then(|| Fact::new("Length", text::length(seconds.round() as u64)))
}

fn read_at(file: &mut (impl Read + Seek), at: u64, most: usize) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    file.seek(SeekFrom::Start(at)).ok()?;
    file.take(most as u64).read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

/// What the file says about itself. Empty for anything that is not understood.
pub fn facts(file: &mut (impl Read + Seek)) -> Vec<Fact> {
    let Some(start) = read_at(file, 0, 256 * 1024) else { return Vec::new() };
    let s = start.as_slice();
    let at = |from: usize, len: usize| s.get(from..from + len);
    let one = |fact: Option<Fact>| fact.into_iter().collect();
    if s.starts_with(b"\x89PNG\r\n\x1A\n") {
        return one(at(16, 8).and_then(|b| dimensions(be(&b[..4]), be(&b[4..]))));
    }
    if s.starts_with(b"GIF8") {
        return one(at(6, 4).and_then(|b| dimensions(le(&b[..2]), le(&b[2..]))));
    }
    if s.starts_with(b"BM") {
        // The height is negative for a picture stored from the top.
        return one(at(18, 8).and_then(|b| dimensions(le(&b[..4]), u64::from((le(&b[4..]) as u32 as i32).unsigned_abs()))));
    }
    if s.starts_with(b"\xFF\xD8\xFF") {
        return jpeg(s);
    }
    if s.starts_with(b"RIFF") {
        return match at(8, 4) {
            Some(b"WEBP") => one(webp(s)),
            Some(b"WAVE") => one(wave(s)),
            _ => Vec::new(),
        };
    }
    if s.starts_with(b"fLaC") {
        // Rate in 20 bits, then 3 for the channels, 5 for the depth and 36 for the samples.
        return one(at(18, 8).and_then(|b| {
            let bits = be(b);
            let (rate, samples) = (bits >> 44, bits & 0xF_FFFF_FFFF);
            duration(samples as f64 / rate.max(1) as f64)
        }));
    }
    if at(4, 4) == Some(b"ftyp") {
        return mp4(file);
    }
    if s.starts_with(b"\x1A\x45\xDF\xA3") {
        return matroska(s);
    }
    if s.starts_with(b"PK\x03\x04") {
        return one(zip(file));
    }
    Vec::new()
}

/// How much is in a ZIP, from the list at its end.
fn zip(file: &mut (impl Read + Seek)) -> Option<Fact> {
    const END: usize = 22;
    let len = file.seek(SeekFrom::End(0)).ok()?;
    // A comment of at most 64 KB can follow.
    let tail = read_at(file, len.saturating_sub(65_557), 65_557)?;
    let at = (0..=tail.len().checked_sub(END)?).rev().find(|&i| tail[i..].starts_with(b"PK\x05\x06"))?;
    let end = &tail[at..at + END];
    let (count, size, from) = (le(&end[10..12]), le(&end[12..16]), le(&end[16..20]));
    // A very large ZIP keeps these numbers elsewhere.
    if count == 0xFFFF || from == 0xFFFF_FFFF || size > 32 << 20 {
        return None;
    }
    let list = read_at(file, from, size as usize)?;
    let (mut at, mut files, mut bytes) = (0usize, 0u64, 0u64);
    for _ in 0..count {
        let head = list.get(at..at.checked_add(46)?).filter(|h| h.starts_with(b"PK\x01\x02"))?;
        let skip = |i: usize| le(&head[i..i + 2]) as usize;
        let name = list.get(at + 46..at + 46 + skip(28))?;
        files += u64::from(!name.ends_with(b"/"));
        bytes += le(&head[24..28]);
        at += 46 + skip(28) + skip(30) + skip(32);
    }
    (files > 0).then(|| Fact::new("Holds", format!("{}, {} unpacked", text::plural(files, "file"), text::size(bytes))))
}

fn webp(s: &[u8]) -> Option<Fact> {
    match s.get(12..16)? {
        b"VP8X" => dimensions(le(s.get(24..27)?) + 1, le(s.get(27..30)?) + 1),
        b"VP8L" => {
            let bits = le(s.get(21..25)?);
            dimensions((bits & 0x3FFF) + 1, (bits >> 14 & 0x3FFF) + 1)
        }
        b"VP8 " => dimensions(le(s.get(26..28)?) & 0x3FFF, le(s.get(28..30)?) & 0x3FFF),
        _ => None,
    }
}

fn wave(s: &[u8]) -> Option<Fact> {
    let (mut at, mut rate) = (12usize, 0);
    for _ in 0..64 {
        let head = s.get(at..at.checked_add(8)?)?;
        let len = le(&head[4..]);
        match &head[..4] {
            b"fmt " => rate = le(s.get(at + 16..at + 20)?),
            b"data" => return duration(len as f64 / rate.max(1) as f64),
            _ => {}
        }
        at = at.checked_add(8 + usize::try_from(len).ok()?)?.checked_add(len as usize & 1)?;
    }
    None
}

fn jpeg(s: &[u8]) -> Vec<Fact> {
    let mut facts = Vec::new();
    let mut at = 2usize;
    for _ in 0..256 {
        let Some(head) = s.get(at..at + 4) else { break };
        if head[0] != 0xFF {
            break;
        }
        let len = be(&head[2..4]) as usize;
        let body = s.get(at + 4..(at + 2 + len).max(at + 4).min(s.len())).unwrap_or_default();
        match head[1] {
            0xE1 if body.starts_with(b"Exif\0\0") => exif(&body[6..], &mut facts),
            // All kinds of frames, but not the tables with numbers in between.
            0xC0..=0xCF if ![0xC4, 0xC8, 0xCC].contains(&head[1]) => {
                if let Some(size) = body.get(1..5) {
                    facts.extend(dimensions(be(&size[2..]), be(&size[..2])));
                }
                break;
            }
            0xDA | 0xD9 => break,
            _ => {}
        }
        at += 2 + len.max(2);
    }
    facts
}

/// The camera and the day, from the notes that a camera adds.
fn exif(t: &[u8], facts: &mut Vec<Fact>) {
    let little = t.starts_with(b"II");
    let number = |from: usize, len: usize| t.get(from..from.checked_add(len)?).map(|b| if little { le(b) } else { be(b) } as usize);
    // Finds a field in one list: where its value is, and how long.
    let field = |list: usize, wanted: usize| -> Option<(usize, usize)> {
        let count = number(list, 2)?.min(512);
        (0..count).map(|i| list + 2 + i * 12).find(|&e| number(e, 2) == Some(wanted)).and_then(|e| {
            let len = number(e + 4, 4)?;
            Some((if len > 4 { number(e + 8, 4)? } else { e + 8 }, len))
        })
    };
    let words = |(from, len): (usize, usize)| {
        let bytes = t.get(from..from.checked_add(len.min(64))?)?;
        text::clean(&String::from_utf8_lossy(bytes), 40)
    };
    let Some(list) = number(4, 4) else { return };
    let taken = field(list, 0x8769).and_then(|(at, _)| field(number(at, 4)?, 0x9003)).and_then(words);
    // "2024:07:03 18:22:01"
    let day = taken.and_then(|t| {
        let mut parts = t.split([':', ' ']);
        let mut number = || parts.next()?.parse().ok();
        text::day(number()?, number()?, number()?)
    });
    facts.extend(day.map(|d| Fact::new("Taken", d)));
    facts.extend(field(list, 0x0110).and_then(words).map(|camera| Fact::new("Camera", camera)));
}

/// Walks the boxes of an MP4, MOV or M4A.
fn mp4(file: &mut (impl Read + Seek)) -> Vec<Fact> {
    let end = file.seek(SeekFrom::End(0)).unwrap_or(0);
    let (mut length, mut size) = (None, None);
    let mut ranges = vec![(0u64, end)];
    for _ in 0..400 {
        let Some((at, end)) = ranges.pop() else { break };
        let Some(head) = read_at(file, at, 16).filter(|h| h.len() >= 8) else { continue };
        let (mut len, mut skip) = (be(&head[..4]), 8);
        if len == 1 && head.len() == 16 {
            (len, skip) = (be(&head[8..]), 16);
        } else if len == 0 {
            len = end.saturating_sub(at);
        }
        let Some(next) = at.checked_add(len).filter(|&n| len >= skip && n <= end) else { continue };
        if next < end {
            ranges.push((next, end));
        }
        match &head[4..8] {
            b"moov" | b"trak" => ranges.push((at + skip, next)),
            kind @ (b"mvhd" | b"tkhd") => {
                let Some(b) = read_at(file, at + skip, 104) else { continue };
                let long = b.first() == Some(&1);
                if kind == b"mvhd" {
                    let (scale, time) = if long { (b.get(20..24), b.get(24..32)) } else { (b.get(12..16), b.get(16..20)) };
                    if let (Some(scale), Some(time)) = (scale, time) {
                        length = duration(be(time) as f64 / be(scale).max(1) as f64);
                    }
                } else if let Some(b) = if long { b.get(88..96) } else { b.get(76..84) } {
                    // Whole pixels are in the upper half. Sound has none.
                    size = size.or(dimensions(be(&b[..2]), be(&b[4..6])));
                }
            }
            _ => {}
        }
    }
    [length, size].into_iter().flatten().collect()
}

/// Walks the elements at the start of an MKV or WebM.
fn matroska(s: &[u8]) -> Vec<Fact> {
    /// A number whose first byte says how long it is. `keep` leaves that mark in.
    fn number(s: &[u8], at: usize, keep: bool) -> Option<(u64, usize)> {
        let first = *s.get(at)?;
        let len = first.leading_zeros() as usize + 1;
        let value = be(s.get(at..at.checked_add(len)?).filter(|_| len <= 8)?);
        Some((if keep { value } else { value & !(1u64 << (7 * len)) }, len))
    }
    let (mut unit, mut time, mut width, mut height) = (1_000_000u64, 0f64, 0, 0);
    let mut ranges = vec![(0usize, s.len())];
    for _ in 0..2000 {
        let Some((at, end)) = ranges.pop() else { break };
        let Some((id, a)) = number(s, at, true) else { continue };
        let Some((len, b)) = number(s, at + a, false) else { continue };
        let from = at + a + b;
        // The segment is far longer than what was read, or has no length at all.
        let to = from.saturating_add(usize::try_from(len).unwrap_or(usize::MAX)).min(end);
        if to < end {
            ranges.push((to, end));
        }
        let body = s.get(from..to).unwrap_or_default();
        match id {
            0x1853_8067 | 0x1549_A966 | 0x1654_AE6B | 0xAE | 0xE0 => ranges.push((from, to)),
            0x2A_D7B1 => unit = be(body),
            0x4489 if body.len() == 4 => time = f64::from(f32::from_bits(be(body) as u32)),
            0x4489 if body.len() == 8 => time = f64::from_bits(be(body)),
            0xB0 if width == 0 => width = be(body),
            0xBA if height == 0 => height = be(body),
            // The video itself. Everything of use comes before it.
            0x1F43_B675 => break,
            _ => {}
        }
    }
    [duration(time * unit as f64 / 1e9), dimensions(width, height)].into_iter().flatten().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn boxed(kind: &[u8], body: &[u8]) -> Vec<u8> {
        [&(body.len() as u32 + 8).to_be_bytes()[..], kind, body].concat()
    }

    fn samples() -> Vec<(Vec<u8>, &'static str)> {
        let png = [&b"\x89PNG\r\n\x1A\n\0\0\0\rIHDR"[..], &1920u32.to_be_bytes(), &1080u32.to_be_bytes()].concat();
        let mut movie = vec![0; 100];
        movie[12..16].copy_from_slice(&1000u32.to_be_bytes());
        movie[16..20].copy_from_slice(&6_130_000u32.to_be_bytes());
        let mut track = vec![0; 84];
        track[76..78].copy_from_slice(&1280u16.to_be_bytes());
        track[80..82].copy_from_slice(&720u16.to_be_bytes());
        let inner = [boxed(b"mvhd", &movie), boxed(b"trak", &boxed(b"tkhd", &track))].concat();
        let mp4 = [boxed(b"ftyp", b"isom"), boxed(b"mdat", &[7; 50]), boxed(b"moov", &inner)].concat();
        let mut wav = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\0\0\0\0".to_vec();
        wav.extend(1000u32.to_le_bytes());
        wav.extend([0; 4]);
        wav.extend(b"data");
        wav.extend(42_000u32.to_le_bytes());
        // A segment without a known length, with 90 seconds and 640 by 360.
        let info = [&b"\x15\x49\xA9\x66\x87\x44\x89\x84"[..], &90_000f32.to_be_bytes()].concat();
        let mkv = [&b"\x1A\x45\xDF\xA3\x80\x18\x53\x80\x67\x01\xFF\xFF\xFF\xFF\xFF\xFF\xFF"[..], &info, b"\x16\x54\xAE\x6B\x8C\xAE\x8A\xE0\x88\xB0\x82\x02\x80\xBA\x82\x01\x68"].concat();
        let mut tiff = b"II*\0\x08\0\0\0\x02\0".to_vec();
        tiff.extend(b"\x10\x01\x02\0\x07\0\0\0\x26\0\0\0");
        tiff.extend(b"\x69\x87\x04\0\x01\0\0\0\x30\0\0\0");
        tiff.extend([0; 4]);
        tiff.extend(b"Pixel 9\0\0\0");
        tiff.extend(b"\x01\0\x03\x90\x02\0\x14\0\0\0\x42\0\0\0\0\0\0\0");
        tiff.extend(b"2024:07:03 18:22:01\0");
        let app = [&b"Exif\0\0"[..], &tiff].concat();
        let mut jpg = b"\xFF\xD8\xFF\xE1".to_vec();
        jpg.extend((app.len() as u16 + 2).to_be_bytes());
        jpg.extend(&app);
        jpg.extend(b"\xFF\xC0\0\x0B\x08\x0B\xD0\x0F\xC0\x01\0\0\0");
        let mut zip = b"PK\x03\x04data".to_vec();
        for (name, size) in [("a/", 0u32), ("a/b", 2048)] {
            let mut head = b"PK\x01\x02".to_vec();
            head.resize(46, 0);
            head[24..28].copy_from_slice(&size.to_le_bytes());
            head[28] = name.len() as u8;
            zip.extend(head);
            zip.extend(name.as_bytes());
        }
        let size = zip.len() as u32 - 8;
        zip.extend(b"PK\x05\x06\0\0\0\0\x02\0\x02\0");
        zip.extend(size.to_le_bytes());
        zip.extend(8u32.to_le_bytes());
        zip.extend([0; 2]);
        vec![
            (zip, "Holds 1 file, 2.00 KB unpacked"),
            (png, "Dimensions 1920 × 1080"),
            (mp4, "Length 1:42:10, Dimensions 1280 × 720"),
            (wav, "Length 0:42"),
            (mkv, "Length 1:30, Dimensions 640 × 360"),
            (jpg, "Taken 3 Jul 2024, Camera Pixel 9, Dimensions 4032 × 3024"),
            (b"GIF89a\x40\x01\xF0\0".to_vec(), "Dimensions 320 × 240"),
        ]
    }

    #[test]
    fn reads_length_and_dimensions() {
        for (bytes, wanted) in samples() {
            let found = facts(&mut Cursor::new(bytes));
            let found: Vec<_> = found.iter().map(|f| format!("{} {}", f.label, f.value)).collect();
            assert_eq!(found.join(", "), wanted);
        }
    }

    #[test]
    fn broken_files_never_panic() {
        // The same every time, so a failure can be repeated.
        let mut random = 0x2545_F491u32;
        for (bytes, _) in samples() {
            for len in 0..bytes.len() {
                facts(&mut Cursor::new(&bytes[..len]));
            }
            for _ in 0..20_000 {
                let mut broken = bytes.clone();
                for _ in 0..3 {
                    random ^= random << 13;
                    random ^= random >> 17;
                    random ^= random << 5;
                    let at = random as usize % broken.len();
                    broken[at] = (random >> 24) as u8 | if random & 1 == 0 { 0xFF } else { 0 };
                }
                facts(&mut Cursor::new(broken));
            }
        }
    }
}
