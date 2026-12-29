//! The fast scan: read the NTFS master file table itself and build the tree from its records.
//! Everything read here is untrusted: a record that does not add up is skipped.

use std::fs::File;
use std::io::{self, Read};
use std::os::windows::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use windows::Win32::System::Ioctl::{
    FSCTL_GET_NTFS_VOLUME_DATA, NTFS_VOLUME_DATA_BUFFER, VOLUME_DISK_EXTENTS,
};

use super::walk::is_name_surrogate;
use super::{Control, Progress, volumes};
use crate::index::{Index, IndexBuilder, Meta, NodeId, ROOT, encode_name, flags};

const IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS: u32 = 0x0056_0000;
const CHUNK: usize = 4 << 20;
const ROOT_RECORD: u32 = 5;
const EXTEND_RECORD: u32 = 11;
/// Records below this belong to NTFS itself.
const FIRST_USER_RECORD: u32 = 16;
/// Far more records than any real volume has, and it keeps numbers inside u32.
const MAX_RECORDS: u64 = 1 << 28;
const REFERENCE: u64 = 0x0000_FFFF_FFFF_FFFF;
/// Recall on data access. Listings also know recall on open, but on disk that bit means "has extended attributes".
const CLOUD_ATTRIBUTE: u32 = 0x0040_0000;

/// Reading a volume at a position, so that parsing can be tested from files.
pub(crate) trait ReadAt {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()>;
}

/// A volume or a disk, seen from where the volume starts.
struct Device {
    file: File,
    start: u64,
}

impl ReadAt for Device {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let mut at = offset.checked_add(self.start).ok_or_else(|| bad("position out of range"))?;
        let mut done = 0;
        while done < buf.len() {
            let n = self.file.seek_read(&mut buf[done..], at)?;
            if n == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            done += n;
            at += n as u64;
        }
        Ok(())
    }
}

fn bad(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what)
}

fn get<const N: usize>(data: &[u8], at: usize) -> Option<[u8; N]> {
    data.get(at..at.checked_add(N)?)?.try_into().ok()
}
fn u8_at(data: &[u8], at: usize) -> Option<u8> {
    data.get(at).copied()
}
fn u16_at(data: &[u8], at: usize) -> Option<u16> {
    get(data, at).map(u16::from_le_bytes)
}
fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    get(data, at).map(u32::from_le_bytes)
}
fn u64_at(data: &[u8], at: usize) -> Option<u64> {
    get(data, at).map(u64::from_le_bytes)
}

struct Boot {
    cluster: u64,
    record: usize,
    mft: u64,
    serial: u64,
    total: u64,
}

fn parse_boot(sector: &[u8]) -> Option<Boot> {
    if sector.get(3..11)? != b"NTFS    " {
        return None;
    }
    let bytes = u64::from(u16_at(sector, 11)?);
    let raw = u8_at(sector, 13)?;
    // Values above 128 mean a power of two.
    let sectors = if raw > 128 { 1u64.checked_shl(256 - u32::from(raw))? } else { u64::from(raw) };
    let cluster = bytes.checked_mul(sectors)?;
    if !matches!(bytes, 512 | 1024 | 2048 | 4096) || !cluster.is_power_of_two() || cluster > 2 << 20 {
        return None;
    }
    let size = u8_at(sector, 64)? as i8;
    let record = if size < 0 { 1u64.checked_shl(u32::from(size.unsigned_abs()))? } else { u64::from(size as u8) * cluster };
    if !matches!(record, 1024 | 2048 | 4096) {
        return None;
    }
    Some(Boot {
        cluster,
        record: record as usize,
        mft: u64_at(sector, 48)?.checked_mul(cluster)?,
        serial: u64_at(sector, 72)?,
        total: u64_at(sector, 40)?.checked_mul(bytes)?,
    })
}

/// Puts back the two bytes NTFS swaps out at the end of every 512 byte stride.
/// Fails when they do not match, which means a half written record.
fn apply_fixups(record: &mut [u8]) -> Option<()> {
    let at = usize::from(u16_at(record, 4)?);
    let count = usize::from(u16_at(record, 6)?);
    if count != record.len() / 512 + 1 {
        return None;
    }
    let number: [u8; 2] = get(record, at)?;
    for i in 1..count {
        let saved: [u8; 2] = get(record, at + i * 2)?;
        let end = record.get_mut(i * 512 - 2..i * 512)?;
        if end != number {
            return None;
        }
        end.copy_from_slice(&saved);
    }
    Some(())
}

struct Attribute<'a> {
    kind: u32,
    id: u16,
    name: &'a [u8],
    data: &'a [u8],
}

impl Attribute<'_> {
    fn resident(&self) -> bool {
        self.data.get(8) == Some(&0)
    }

    fn value(&self) -> Option<&[u8]> {
        if !self.resident() {
            return None;
        }
        let at = usize::from(u16_at(self.data, 20)?);
        self.data.get(at..at.checked_add(u32_at(self.data, 16)? as usize)?)
    }
}

/// Hands every attribute of a record to `each`. `None` if one runs outside it or has no length, or if `each` gave up.
fn each_attribute<'a>(record: &'a [u8], mut each: impl FnMut(Attribute<'a>) -> Option<()>) -> Option<()> {
    let used = (u32_at(record, 24)? as usize).min(record.len());
    let mut at = usize::from(u16_at(record, 20)?);
    loop {
        let kind = u32_at(record.get(..used)?, at)?;
        if kind == u32::MAX {
            return Some(());
        }
        let length = u32_at(record, at + 4)? as usize;
        if length < 24 {
            return None;
        }
        let data = record.get(..used)?.get(at..at.checked_add(length)?)?;
        let name_at = usize::from(u16_at(data, 10)?);
        let name = data.get(name_at..name_at.checked_add(usize::from(data[9]) * 2)?)?;
        each(Attribute { kind, id: u16_at(data, 14)?, name, data })?;
        at += length;
    }
}

fn attributes(record: &[u8]) -> Option<Vec<Attribute<'_>>> {
    let mut all = Vec::new();
    each_attribute(record, |a| {
        all.push(a);
        Some(())
    })?;
    Some(all)
}

/// One record that is in use.
struct Record {
    number: u32,
    sequence: u16,
    /// Zero for a base record, else the reference of the record this one extends.
    base: u64,
    folder: bool,
    flags: u8,
    size: u64,
    on_disk: u64,
    modified: i64,
}

struct Name {
    /// The base record that carries it.
    record: u32,
    in_extension: bool,
    /// Attribute number inside its record. The oldest name has the lowest.
    id: u16,
    parent: u64,
    start: usize,
    length: u8,
}

#[derive(Default)]
pub(crate) struct Parsed {
    records: Vec<Record>,
    names: Vec<Name>,
    units: Vec<u16>,
}

/// `data` holds whole records, the first one being number `first`.
pub(crate) fn parse_records(data: &[u8], record_size: usize, fixups_applied: bool, first: u64, out: &mut Parsed) {
    if record_size < 512 {
        return;
    }
    let mut fixed = vec![0u8; record_size];
    for (i, raw) in data.chunks_exact(record_size).enumerate() {
        let number = first + i as u64;
        // Free records are skipped before the copy. Fixups never touch the flags.
        let in_use = u16_at(raw, 22).is_some_and(|state| state & 1 != 0);
        if number >= MAX_RECORDS || !raw.starts_with(b"FILE") || !in_use {
            continue;
        }
        let record = if fixups_applied {
            raw
        } else {
            fixed.copy_from_slice(raw);
            if apply_fixups(&mut fixed).is_none() {
                continue;
            }
            &fixed
        };
        parse_record(record, number as u32, out);
    }
}

fn parse_record(record: &[u8], number: u32, out: &mut Parsed) -> Option<()> {
    let state = u16_at(record, 22)?;
    let base = u64_at(record, 32)?;
    let owner = if base == 0 { number } else { u32::try_from(base & REFERENCE).ok()? };
    let mut found = Record {
        number,
        sequence: u16_at(record, 16)?,
        base,
        folder: state & 2 != 0,
        flags: 0,
        size: 0,
        on_disk: 0,
        modified: 0,
    };
    let (names, units) = (out.names.len(), out.units.len());
    let parsed = each_attribute(record, |a| read_attribute(&a, owner, base != 0, &mut found, out));
    if parsed.is_none() {
        out.names.truncate(names);
        out.units.truncate(units);
        return None;
    }
    out.records.push(found);
    Some(())
}

fn read_attribute(a: &Attribute, owner: u32, extension: bool, record: &mut Record, out: &mut Parsed) -> Option<()> {
    match a.kind {
        // Standard information.
        0x10 => {
            let value = a.value()?;
            record.modified = u64_at(value, 8)? as i64;
            if u32_at(value, 32)? & CLOUD_ATTRIBUTE != 0 {
                record.flags |= flags::CLOUD;
            }
        }
        // File name.
        0x30 => {
            let value = a.value()?;
            let length = u8_at(value, 64)?;
            let name = value.get(66..66 + usize::from(length) * 2)?;
            // Namespace 2 is the short DOS twin of a name that is also here.
            if u8_at(value, 65)? != 2 && length > 0 {
                out.names.push(Name {
                    record: owner,
                    in_extension: extension,
                    id: a.id,
                    parent: u64_at(value, 0)?,
                    start: out.units.len(),
                    length,
                });
                out.units.extend(name.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])));
            }
        }
        // Data, and the index that makes up a folder.
        0x80 | 0xA0 => {
            let (size, on_disk) = if a.resident() {
                (a.value()?.len() as u64, 0)
            } else if u64_at(a.data, 16)? == 0 {
                // Only the first piece of a split attribute carries the sizes.
                let flags = u16_at(a.data, 12)?;
                // Compressed or sparse: the real allocation follows the header.
                let allocated = if flags & 0x80FF != 0 { u64_at(a.data, 64)? } else { u64_at(a.data, 40)? };
                (u64_at(a.data, 48)?, allocated)
            } else {
                return Some(());
            };
            // $BadClus lists the whole volume as one stream.
            if owner == 8 {
                return Some(());
            }
            record.on_disk = record.on_disk.saturating_add(on_disk);
            // Named streams only take space. The size stays what Windows reports, which deleting checks.
            if a.kind == 0x80 && a.name.is_empty() {
                record.size = record.size.saturating_add(size);
            }
        }
        // Reparse point.
        0xC0 => {
            if let Some(tag) = a.value().and_then(|v| u32_at(v, 0)) {
                if is_name_surrogate(tag) {
                    record.flags |= flags::LINK;
                } else if tag & 0xFFFF_0FFF == 0x9000_001A && record.on_disk == 0 && record.size > 0 {
                    record.flags |= flags::CLOUD;
                }
            }
        }
        _ => {}
    }
    Some(())
}

#[derive(Clone, Copy, Default)]
struct Slot {
    used: bool,
    folder: bool,
    flags: u8,
    sequence: u16,
    size: u64,
    on_disk: u64,
    modified: i64,
}

/// All records, merged. Grows only as far as records were really read.
#[derive(Default)]
struct Table {
    slots: Vec<Slot>,
    extensions: Vec<Record>,
    names: Vec<Name>,
    units: Vec<u16>,
    files: u64,
    folders: u64,
    bytes: u64,
}

impl Table {
    fn merge(&mut self, part: Parsed) {
        let shift = self.units.len();
        self.units.extend_from_slice(&part.units);
        self.names.extend(part.names.into_iter().map(|n| Name { start: n.start + shift, ..n }));
        for record in part.records {
            self.bytes = self.bytes.saturating_add(record.on_disk);
            if record.base != 0 {
                self.extensions.push(record);
                continue;
            }
            if record.number >= FIRST_USER_RECORD {
                if record.folder { self.folders += 1 } else { self.files += 1 }
            }
            let at = record.number as usize;
            if at >= self.slots.len() {
                self.slots.resize(at + 1, Slot::default());
            }
            self.slots[at] = Slot {
                used: true,
                folder: record.folder,
                flags: record.flags,
                sequence: record.sequence,
                size: record.size,
                on_disk: record.on_disk,
                modified: record.modified,
            };
        }
    }

    /// The slot a reference points to, if it still holds what the reference meant.
    fn slot(&self, reference: u64) -> Option<&Slot> {
        let slot = self.slots.get(usize::try_from(reference & REFERENCE).ok()?)?;
        let sequence = (reference >> 48) as u16;
        (slot.used && (sequence == 0 || sequence == slot.sequence)).then_some(slot)
    }

    fn apply_extensions(&mut self) {
        for extension in std::mem::take(&mut self.extensions) {
            if self.slot(extension.base).is_none() {
                continue;
            }
            let slot = &mut self.slots[(extension.base & REFERENCE) as usize];
            slot.size = slot.size.saturating_add(extension.size);
            slot.on_disk = slot.on_disk.saturating_add(extension.on_disk);
            slot.flags |= extension.flags;
        }
    }

    /// The name as the index takes it, written over `out`.
    fn encode<'a>(&self, name: &Name, out: &'a mut Vec<u8>) -> &'a [u8] {
        out.clear();
        encode_name(self.units[name.start..name.start + usize::from(name.length)].iter().copied(), out);
        out
    }

    /// Builds the tree top down from a list of children per folder. No recursion, so no cycle can hang it.
    fn into_tree(mut self, root_path: PathBuf, cancel: &dyn Fn() -> bool) -> io::Result<IndexBuilder> {
        self.apply_extensions();
        // The name that carries the size comes first for every record.
        // Numbers repeat between extension records, and the parent keeps the choice the same in every scan.
        self.names.sort_unstable_by_key(|n| (n.record, n.in_extension, n.id, n.parent));
        let parent_of = |name: &Name| {
            let parent = self.slot(name.parent)?;
            let number = (name.parent & REFERENCE) as u32;
            (parent.folder && parent.flags & flags::LINK == 0 && name.record != ROOT_RECORD).then_some(number)
        };
        // (parent, name), grouped by parent.
        let mut edges: Vec<(u32, u32)> = Vec::with_capacity(self.names.len());
        // For records with several names, the one that counts.
        let mut primary = vec![u32::MAX; self.slots.len()];
        for (i, name) in self.names.iter().enumerate() {
            let record = name.record as usize;
            let Some(slot) = self.slots.get(record).filter(|s| s.used) else { continue };
            let Some(parent) = parent_of(name) else { continue };
            if primary[record] == u32::MAX {
                primary[record] = i as u32;
            } else if slot.folder {
                continue;
            }
            edges.push((parent, i as u32));
        }
        edges.sort_unstable();

        let mut builder = IndexBuilder::new(root_path);
        let mut buffer = Vec::new();
        let mut reached = vec![false; self.slots.len()];
        let root = self.slots.get(ROOT_RECORD as usize);
        let mut system = root.map_or(0, |s| s.on_disk);
        // Folders to list: record number, and its place in the index unless it is part of NTFS itself.
        let mut queue: Vec<(u32, Option<NodeId>)> = vec![(ROOT_RECORD, Some(ROOT))];
        if let Some(seen) = reached.get_mut(ROOT_RECORD as usize) {
            *seen = true;
        }
        let mut next = 0;
        while let Some(&(folder, node)) = queue.get(next) {
            next += 1;
            if next % 4096 == 0 && cancel() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let from = edges.partition_point(|e| e.0 < folder);
            for &(_, i) in edges[from..].iter().take_while(|e| e.0 == folder) {
                let name = &self.names[i as usize];
                let record = name.record;
                let slot = self.slots[record as usize];
                let first = primary[record as usize] == i;
                if slot.folder && reached[record as usize] {
                    continue;
                }
                reached[record as usize] = true;
                let inside = node.filter(|_| {
                    folder != ROOT_RECORD || (record >= FIRST_USER_RECORD && record != EXTEND_RECORD)
                });
                let Some(parent) = inside else {
                    if first {
                        system = system.saturating_add(slot.on_disk);
                    }
                    if slot.folder {
                        queue.push((record, None));
                    }
                    continue;
                };
                let id = builder.add_encoded(parent, self.encode(name, &mut buffer), meta(&slot, first));
                if slot.folder && slot.flags & flags::LINK == 0 {
                    queue.push((record, Some(id)));
                }
            }
        }

        let mut lost = None;
        for (number, slot) in self.slots.iter().enumerate() {
            let number = number as u32;
            if !slot.used || number == ROOT_RECORD || reached[number as usize] {
                continue;
            }
            if number < FIRST_USER_RECORD {
                system = system.saturating_add(slot.on_disk);
                continue;
            }
            let at = self.names.partition_point(|n| n.record < number);
            let Some(name) = self.names.get(at).filter(|n| n.record == number) else { continue };
            let parent = *lost.get_or_insert_with(|| {
                let meta = Meta { flags: flags::FOLDER | flags::SYNTHETIC, ..Meta::default() };
                builder.add(ROOT, "Lost items".as_ref(), meta)
            });
            // Flat, because whatever held them is gone.
            builder.add_encoded(parent, self.encode(name, &mut buffer), meta(slot, true));
        }
        if system > 0 {
            let meta = Meta { size: system, on_disk: system, modified: 0, flags: flags::SYNTHETIC };
            builder.add(ROOT, "System files (NTFS)".as_ref(), meta);
        }
        Ok(builder)
    }
}

fn meta(slot: &Slot, first_name: bool) -> Meta {
    let mut meta = Meta { size: slot.size, on_disk: slot.on_disk, modified: slot.modified, flags: slot.flags };
    if slot.folder {
        meta.flags |= flags::FOLDER;
        meta.size = 0;
    }
    if meta.flags & flags::CLOUD != 0 {
        meta.on_disk = 0;
    }
    if meta.flags & flags::LINK != 0 {
        (meta.size, meta.on_disk) = (0, 0);
    }
    if !first_name {
        meta.flags |= flags::HARD_LINK;
        (meta.size, meta.on_disk) = (0, 0);
    }
    meta
}

type Chunk = (u64, Vec<u8>);

/// Collects bytes of the table and passes them on in whole records.
struct Feeder {
    send: SyncSender<Chunk>,
    record: usize,
    next: u64,
    held: Vec<u8>,
}

impl Feeder {
    /// False when nobody is listening any more.
    fn push(&mut self, mut bytes: Vec<u8>) -> bool {
        if !self.held.is_empty() {
            self.held.append(&mut bytes);
            std::mem::swap(&mut self.held, &mut bytes);
        }
        let whole = bytes.len() - bytes.len() % self.record;
        self.held.extend_from_slice(&bytes[whole..]);
        bytes.truncate(whole);
        let first = self.next;
        self.next += (whole / self.record) as u64;
        whole == 0 || self.send.send((first, bytes)).is_ok()
    }
}

/// Reads on one thread, parses on several and merges on this one.
fn run_pipeline(
    record: usize,
    fixups_applied: bool,
    total: u64,
    control: Option<&Control>,
    read: impl FnOnce(&mut Feeder) -> io::Result<()> + Send,
) -> io::Result<Table> {
    let cancelled = AtomicBool::new(false);
    let stop = || control.is_some_and(Control::cancelled);
    let (send, chunks) = mpsc::sync_channel::<Chunk>(4);
    let (parsed, results) = mpsc::sync_channel::<(u64, Parsed)>(8);
    // Owned by the parsers, so the channel closes and the reader stops if they all end.
    let chunks = Arc::new(Mutex::new(chunks));
    let threads = std::thread::available_parallelism().map_or(2, |n| n.get()).saturating_sub(1).clamp(1, 8);
    std::thread::scope(|scope| {
        let reader = scope.spawn(move || read(&mut Feeder { send, record, next: 0, held: Vec::new() }));
        for _ in 0..threads {
            let (chunks, parsed, cancelled) = (chunks.clone(), parsed.clone(), &cancelled);
            scope.spawn(move || {
                loop {
                    let chunk = chunks.lock().unwrap_or_else(PoisonError::into_inner).recv();
                    let Ok((first, data)) = chunk else { return };
                    if cancelled.load(std::sync::atomic::Ordering::Relaxed) {
                        return;
                    }
                    let mut part = Parsed::default();
                    parse_records(&data, record, fixups_applied, first, &mut part);
                    if parsed.send(((data.len() / record) as u64, part)).is_err() {
                        return;
                    }
                }
            });
        }
        drop((chunks, parsed));

        let mut table = Table::default();
        let (mut done, mut last) = (0u64, Instant::now());
        for (count, part) in &results {
            if stop() {
                cancelled.store(true, std::sync::atomic::Ordering::Relaxed);
                break;
            }
            done += count;
            table.merge(part);
            if let Some(control) = control
                && last.elapsed() >= Duration::from_millis(100)
            {
                last = Instant::now();
                control.progress(Progress {
                    files: table.files,
                    folders: table.folders,
                    bytes: table.bytes,
                    fraction: (total > 0).then(|| (done as f64 / total as f64).min(0.99) as f32),
                    top: Vec::new(),
                });
            }
        }
        drop(results);
        match reader.join() {
            _ if stop() => Err(io::ErrorKind::Interrupted.into()),
            Ok(Ok(())) => Ok(table),
            Ok(Err(e)) => Err(e),
            Err(_) => Err(bad("reading the file table failed")),
        }
    })
}

/// A piece of the table on the volume: byte position and length.
type Extent = (u64, u64);
/// Far more pieces than a real table has.
const MAX_EXTENTS: usize = 1 << 17;

/// Decodes a list of data runs into extents.
fn runs(attribute: &Attribute, boot: &Boot, out: &mut Vec<Extent>) -> Option<()> {
    let data = attribute.data;
    let mut at = usize::from(u16_at(data, 32)?);
    let mut cluster: i64 = 0;
    let mut total = out.iter().fold(0u64, |sum, e| sum.saturating_add(e.1));
    loop {
        let header = u8_at(data, at)?;
        if header == 0 {
            return Some(());
        }
        let (length_bytes, offset_bytes) = (usize::from(header & 15), usize::from(header >> 4));
        // A run without a position is a hole, which the file table never has.
        if !(1..=8).contains(&length_bytes) || !(1..=8).contains(&offset_bytes) {
            return None;
        }
        let mut number = [0u8; 8];
        number[..length_bytes].copy_from_slice(data.get(at + 1..at + 1 + length_bytes)?);
        let length = u64::from_le_bytes(number);
        let mut number = [0u8; 8];
        number[..offset_bytes].copy_from_slice(data.get(at + 1 + length_bytes..at + 1 + length_bytes + offset_bytes)?);
        let shift = 64 - 8 * offset_bytes as u32;
        cluster = cluster.checked_add((i64::from_le_bytes(number) << shift) >> shift)?;
        let start = u64::try_from(cluster).ok()?.checked_mul(boot.cluster)?;
        let bytes = length.checked_mul(boot.cluster)?;
        if length == 0 || start.checked_add(bytes)? > boot.total {
            return None;
        }
        out.push((start, bytes));
        // Also ends lists that repeat the same clusters over and over.
        total = total.saturating_add(bytes);
        if total > boot.total || out.len() > MAX_EXTENTS {
            return None;
        }
        at += 1 + length_bytes + offset_bytes;
    }
}

/// Reads any byte range through sector aligned reads.
fn read_range(volume: &mut dyn ReadAt, offset: u64, length: usize) -> io::Result<Vec<u8>> {
    let start = offset & !4095;
    let skip = (offset - start) as usize;
    let mut buffer = vec![0; (skip + length).next_multiple_of(4096)];
    volume.read_at(start, &mut buffer)?;
    buffer.truncate(skip + length);
    buffer.drain(..skip);
    Ok(buffer)
}

fn read_record(volume: &mut dyn ReadAt, offset: u64, size: usize) -> io::Result<Vec<u8>> {
    let mut record = read_range(volume, offset, size)?;
    if !record.starts_with(b"FILE") || apply_fixups(&mut record).is_none() {
        return Err(bad("a file table record is damaged"));
    }
    Ok(record)
}

/// Where the whole table lies, and how many bytes of it are in use.
fn locate_table(volume: &mut dyn ReadAt, boot: &Boot) -> io::Result<(Vec<Extent>, u64)> {
    let damaged = || bad("the file table could not be located");
    let zero = read_record(volume, boot.mft, boot.record)?;
    let all = attributes(&zero).ok_or_else(damaged)?;
    let data = all.iter().find(|a| a.kind == 0x80 && a.name.is_empty() && !a.resident()).ok_or_else(damaged)?;
    // What lies past the initialized part is left over from whatever used that place before.
    let ready = u64_at(data.data, 56).ok_or_else(damaged)?;
    let length = u64_at(data.data, 48).ok_or_else(damaged)?.min(ready).min(boot.total);
    let mut extents = Vec::new();
    runs(data, boot, &mut extents).ok_or_else(damaged)?;

    // A very scattered table lists the rest of itself in other records.
    if let Some(list) = all.iter().find(|a| a.kind == 0x20) {
        let list = match list.value() {
            Some(value) => value.to_vec(),
            None => {
                let size = u64_at(list.data, 48).filter(|&s| s <= 1 << 20).ok_or_else(damaged)? as usize;
                let mut places = Vec::new();
                runs(list, boot, &mut places).ok_or_else(damaged)?;
                let mut bytes = Vec::new();
                for (start, len) in places {
                    let want = (size - bytes.len()).min(usize::try_from(len).unwrap_or(usize::MAX));
                    bytes.extend(read_range(volume, start, want)?);
                }
                bytes
            }
        };
        // (first cluster of the table it describes, record holding it)
        let mut pieces = Vec::new();
        let mut at = 0;
        while let (Some(kind), Some(size)) = (u32_at(&list, at), u16_at(&list, at + 4)) {
            if size < 26 {
                break;
            }
            let (Some(first), Some(holder)) = (u64_at(&list, at + 8), u64_at(&list, at + 16)) else { break };
            if kind == 0x80 && u8_at(&list, at + 6) == Some(0) && first > 0 {
                pieces.push((first, holder & REFERENCE));
            }
            at += usize::from(size);
        }
        pieces.sort_unstable();
        pieces.dedup();
        for (first, holder) in pieces {
            // The holding record is in a part of the table that is already known.
            let mut skip = holder.checked_mul(boot.record as u64).ok_or_else(damaged)?;
            let mut position = None;
            for &(start, len) in &extents {
                if skip < len {
                    position = Some(start + skip);
                    break;
                }
                skip -= len;
            }
            let record = read_record(volume, position.ok_or_else(damaged)?, boot.record)?;
            let more = attributes(&record).ok_or_else(damaged)?;
            let piece = more
                .iter()
                .find(|a| a.kind == 0x80 && a.name.is_empty() && !a.resident() && u64_at(a.data, 16) == Some(first))
                .ok_or_else(damaged)?;
            runs(piece, boot, &mut extents).ok_or_else(damaged)?;
        }
    }
    Ok((extents, length))
}

/// Reads and merges the whole table of a volume.
fn read_table(volume: &mut (dyn ReadAt + Send), boot: &Boot, control: Option<&Control>) -> io::Result<Table> {
    let (extents, length) = locate_table(volume, boot)?;
    run_pipeline(boot.record, false, length / boot.record as u64, control, move |feed| {
        let mut left = length;
        for (mut start, mut bytes) in extents {
            while bytes > 0 && left > 0 {
                let step = bytes.min(CHUNK as u64);
                let mut buffer = vec![0; step as usize];
                volume.read_at(start, &mut buffer)?;
                buffer.truncate(left.min(step) as usize);
                left -= buffer.len() as u64;
                if !feed.push(buffer) {
                    return Ok(());
                }
                start += step;
                bytes -= step;
            }
        }
        if left > 0 { Err(bad("part of the file table is missing")) } else { Ok(()) }
    })
}

/// Opens the volume for reading. Some system drives refuse that, and then the disk underneath is read.
fn open_volume(mount: &Path) -> io::Result<(Device, Boot)> {
    let path = volumes::volume_device(mount).ok_or_else(|| bad("the volume has no device name"))?;
    let file = File::open(path)?;
    let mut data = NTFS_VOLUME_DATA_BUFFER::default();
    volumes::control::<(), _>(&file, FSCTL_GET_NTFS_VOLUME_DATA, None, &mut data)
        .ok_or_else(io::Error::last_os_error)?;
    let serial = data.VolumeSerialNumber as u64;

    let mut device = Device { file, start: 0 };
    let mut sector = vec![0; 4096];
    if let Err(error) = device.read_at(0, &mut sector) {
        // 50: not supported.
        if error.raw_os_error() != Some(50) {
            return Err(error);
        }
        let mut extents = VOLUME_DISK_EXTENTS::default();
        // Only room for one extent, so a volume spread over several fails here.
        volumes::control::<(), _>(&device.file, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, None, &mut extents)
            .ok_or_else(io::Error::last_os_error)?;
        if extents.NumberOfDiskExtents != 1 {
            return Err(bad("the volume is spread over several disks"));
        }
        let extent = extents.Extents[0];
        let disk = File::open(format!(r"\\.\PhysicalDrive{}", extent.DiskNumber))?;
        device = Device { file: disk, start: u64::try_from(extent.StartingOffset).map_err(|_| bad("bad offset"))? };
        device.read_at(0, &mut sector)?;
    }
    let boot = parse_boot(&sector).filter(|b| b.serial == serial).ok_or_else(|| bad("the disk does not match the volume"))?;
    Ok((device, boot))
}

pub(crate) fn scan_volume(root: &Path, control: &Control) -> io::Result<IndexBuilder> {
    let (mut device, boot) = open_volume(root)?;
    let table = read_table(&mut device, &boot, Some(control))?;
    table.into_tree(root.to_path_buf(), &|| control.cancelled())
}

/// Builds the tree from a saved copy of a file table, for tests and measurements.
#[doc(hidden)]
pub fn scan_mft_file(path: &Path, record_size: usize, fixups_applied: bool) -> io::Result<Index> {
    let mut file = File::open(path)?;
    let total = file.metadata()?.len() / record_size.max(1) as u64;
    if !matches!(record_size, 1024 | 2048 | 4096) {
        return Err(bad("record size"));
    }
    let table = run_pipeline(record_size, fixups_applied, total, None, move |feed| {
        loop {
            let mut buffer = Vec::with_capacity(CHUNK);
            if (&mut file).take(CHUNK as u64).read_to_end(&mut buffer)? == 0 || !feed.push(buffer) {
                return Ok(());
            }
        }
    })?;
    Ok(table.into_tree(PathBuf::from(r"X:\"), &|| false)?.finish())
}

#[cfg(test)]
mod tests;
