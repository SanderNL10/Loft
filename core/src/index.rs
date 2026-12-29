//! The scanned tree: compact, sorted by size and safe to share between threads.

use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::kinds::{KINDS, Kind, icon_of, kind_of};

pub type NodeId = u32;
pub const ROOT: NodeId = 0;
/// One color per kind of file.
pub const COLOR_SLOTS: usize = KINDS.len();
/// How much of each kind is inside a folder, by size on disk.
pub type Mix = [u64; COLOR_SLOTS];

pub mod flags {
    pub const FOLDER: u8 = 1;
    /// Junction, symbolic link or mount point. Never followed.
    pub const LINK: u8 = 2;
    /// The folder could not be read.
    pub const DENIED: u8 = 4;
    /// Content lives in the cloud and takes no space here.
    pub const CLOUD: u8 = 8;
    /// Another name for a file that was already counted.
    pub const HARD_LINK: u8 = 16;
    /// Not a real file, so it has no path and no actions.
    pub const SYNTHETIC: u8 = 32;
    pub const REMOVED: u8 = 64;
}

/// Every entry. A scan holds millions of these, so what only folders need lives in `Folder`.
#[derive(Clone, Copy, Debug)]
struct Node {
    size: u64,
    on_disk: u64,
    modified: i64,
    parent: NodeId,
    name_start: u32,
    /// Position in `folders` for a folder, in `types` for everything else.
    slot: u32,
    name_len: u16,
    flags: u8,
}

#[derive(Clone, Copy, Debug, Default)]
struct Folder {
    first_child: u32,
    child_count: u32,
    files: u32,
    folders: u32,
    /// The kinds inside are `mix[mix_start..]`, one value for every bit of `kinds_inside`, lowest first.
    mix_start: u32,
    kinds_inside: u16,
}

const _: () = assert!(size_of::<Node>() == 40 && COLOR_SLOTS <= u16::BITS as usize);

/// Items in pages, so that growing never copies what is there, which would double the memory for a while.
#[derive(Clone, Debug)]
struct Pages<T>(Vec<Vec<T>>);

const PAGE_BITS: u32 = 16;
const PAGE: usize = 1 << PAGE_BITS;

impl<T> Pages<T> {
    fn len(&self) -> usize {
        self.0.last().map_or(0, |last| (self.0.len() - 1) * PAGE + last.len())
    }

    fn push(&mut self, item: T) {
        match self.0.last_mut() {
            Some(last) if last.len() < PAGE => last.push(item),
            // The first page grows as it fills, so a small scan stays small.
            Some(_) => {
                let mut page = Vec::with_capacity(PAGE);
                page.push(item);
                self.0.push(page);
            }
            None => self.0.push(vec![item]),
        }
    }

    fn iter(&self) -> impl DoubleEndedIterator<Item = &T> {
        self.0.iter().flatten()
    }

    fn iter_mut(&mut self) -> impl Iterator<Item = &mut T> {
        self.0.iter_mut().flatten()
    }

    fn shrink_to_fit(&mut self) {
        self.0.iter_mut().for_each(Vec::shrink_to_fit);
    }
}

impl<T> std::ops::Index<usize> for Pages<T> {
    type Output = T;

    fn index(&self, at: usize) -> &T {
        &self.0[at >> PAGE_BITS][at & (PAGE - 1)]
    }
}

impl<T> std::ops::IndexMut<usize> for Pages<T> {
    fn index_mut(&mut self, at: usize) -> &mut T {
        &mut self.0[at >> PAGE_BITS][at & (PAGE - 1)]
    }
}

/// All names in one run of bytes each, kept in blocks of a fixed size for the same reason as `Pages`.
#[derive(Clone, Debug, Default)]
struct Names(Vec<Vec<u8>>);

const BLOCK_BITS: u32 = 20;
const BLOCK: usize = 1 << BLOCK_BITS;
/// A position is a `u32`, so this many blocks can be told apart.
const MAX_BLOCKS: usize = 1 << (u32::BITS - BLOCK_BITS);

impl Names {
    /// Where the name went and how long it is. A name that cannot be kept becomes empty.
    fn push(&mut self, name: &[u8]) -> (u32, u16) {
        // Windows limits names to 255 UTF-16 units, so only broken data gets cut to nothing here.
        let name = if name.len() <= usize::from(u16::MAX) { name } else { &[] };
        if self.0.last().is_none_or(|block| block.len() + name.len() > BLOCK) {
            if self.0.len() == MAX_BLOCKS {
                return (0, 0);
            }
            let capacity = if self.0.is_empty() { 0 } else { BLOCK };
            self.0.push(Vec::with_capacity(capacity));
        }
        let number = self.0.len() - 1;
        let block = &mut self.0[number];
        let start = (number << BLOCK_BITS) + block.len();
        block.extend_from_slice(name);
        // A block filled to the last byte only takes an empty name after that, which reads from anywhere.
        (u32::try_from(start).unwrap_or(0), name.len() as u16)
    }

    fn get(&self, start: u32, length: u16) -> &[u8] {
        if length == 0 {
            return &[];
        }
        let start = start as usize;
        &self.0[start >> BLOCK_BITS][start & (BLOCK - 1)..][..usize::from(length)]
    }
}

/// Positions in a `Mix` of the bits that are set.
fn bits(mut set: u16) -> impl Iterator<Item = usize> {
    std::iter::from_fn(move || {
        (set != 0).then(|| {
            let bit = set.trailing_zeros() as usize;
            set &= set - 1;
            bit
        })
    })
}

impl Folder {
    /// Where the value of a kind that is inside lies in `mix`.
    fn at(&self, kind: usize) -> usize {
        self.mix_start as usize + (self.kinds_inside & ((1 << kind) - 1)).count_ones() as usize
    }
}

impl Node {
    /// Whether it counts as one file.
    fn is_file(&self) -> bool {
        self.flags & (flags::FOLDER | flags::LINK | flags::SYNTHETIC) == 0
    }
}

/// What one entry looked like on disk.
#[derive(Clone, Copy, Debug, Default)]
pub struct Meta {
    pub size: u64,
    pub on_disk: u64,
    /// Windows FILETIME: 100 ns steps since 1601.
    pub modified: i64,
    pub flags: u8,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TypeStat {
    /// Lower case without the dot. Empty for files without an extension.
    pub name: String,
    pub files: u32,
    pub size: u64,
    pub on_disk: u64,
}

#[derive(Clone, Debug)]
pub struct Index {
    root_path: PathBuf,
    nodes: Pages<Node>,
    names: Names,
    children: Vec<NodeId>,
    types: Vec<TypeStat>,
    /// Kind of each type.
    kinds: Vec<Kind>,
    folders: Pages<Folder>,
    mix: Vec<u64>,
    by_disk: bool,
}

/// Appends a UTF-16 name in the encoding of `OsStr`, without a buffer of its own for ordinary names.
pub(crate) fn encode_name(wide: impl Iterator<Item = u16> + Clone, out: &mut Vec<u8>) {
    let start = out.len();
    for unit in char::decode_utf16(wide.clone()) {
        let Ok(c) = unit else {
            // Unpaired surrogates have no UTF-8, so the standard library encodes those names.
            out.truncate(start);
            let wide: Vec<u16> = wide.collect();
            out.extend_from_slice(OsString::from_wide(&wide).as_encoded_bytes());
            return;
        };
        out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
    }
}

/// Other systems can write names to a disk that Windows would read as a path to somewhere else.
pub(crate) fn is_one_name(name: &OsStr) -> bool {
    let bytes = name.as_encoded_bytes();
    !matches!(bytes, b"" | b"." | b"..") && !bytes.iter().any(|b| matches!(b, b'\\' | b'/' | b':'))
}

pub struct IndexBuilder {
    index: Index,
    ext_ids: HashMap<String, u16>,
}

impl IndexBuilder {
    pub fn new(root_path: PathBuf) -> Self {
        let mut builder = Self {
            index: Index {
                root_path,
                nodes: Pages(Vec::new()),
                names: Names::default(),
                children: Vec::new(),
                types: vec![TypeStat::default()],
                kinds: vec![Kind::Other],
                folders: Pages(Vec::new()),
                mix: Vec::new(),
                by_disk: true,
            },
            ext_ids: HashMap::from([(String::new(), 0)]),
        };
        let name = builder.index.root_path.clone();
        builder.add(ROOT, name.as_os_str(), Meta { flags: flags::FOLDER, ..Meta::default() });
        builder
    }

    /// Adds an entry below `parent`, which must have been added before it.
    /// For folders, `size` and `on_disk` are what the folder itself takes.
    pub fn add(&mut self, parent: NodeId, name: &OsStr, meta: Meta) -> NodeId {
        self.add_encoded(parent, name.as_encoded_bytes(), meta)
    }

    /// `bytes` must be what `encode_name` or `OsStr::as_encoded_bytes` gave.
    pub(crate) fn add_encoded(&mut self, parent: NodeId, bytes: &[u8], meta: Meta) -> NodeId {
        let id = self.index.nodes.len() as NodeId;
        debug_assert!(parent < id || id == ROOT);
        let (name_start, name_len) = self.index.names.push(bytes);
        let mut node = Node {
            size: meta.size,
            on_disk: meta.on_disk,
            modified: meta.modified,
            parent,
            name_start,
            slot: 0,
            name_len,
            flags: meta.flags,
        };
        if meta.flags & flags::FOLDER != 0 {
            node.slot = self.index.folders.len() as u32;
            self.index.folders.push(Folder::default());
        } else if node.is_file() {
            node.slot = u32::from(self.ext_id(bytes));
        }
        self.index.nodes.push(node);
        id
    }

    fn ext_id(&mut self, name: &[u8]) -> u16 {
        // What `Path::extension` does, without allocating for the common ASCII case.
        let Some(dot) = name.iter().rposition(|&c| c == b'.').filter(|&dot| dot > 0) else { return 0 };
        let ext = &name[dot + 1..];
        if ext.len() > 16 || ext.contains(&b' ') {
            return 0;
        }
        let Ok(ext) = std::str::from_utf8(ext) else { return 0 };
        let mut small = [0; 16];
        let lower: Cow<str> = if ext.is_ascii() {
            let small = &mut small[..ext.len()];
            small.copy_from_slice(ext.as_bytes());
            small.make_ascii_lowercase();
            String::from_utf8_lossy(small)
        } else {
            ext.to_lowercase().into()
        };
        if let Some(&id) = self.ext_ids.get(lower.as_ref()) {
            return id;
        }
        // One below the limit, so that the number of types fits as well.
        let Some(id) = u16::try_from(self.index.types.len()).ok().filter(|&id| id < u16::MAX) else { return 0 };
        let ext = lower.into_owned();
        self.index.types.push(TypeStat { name: ext.clone(), ..TypeStat::default() });
        self.index.kinds.push(kind_of(&ext));
        self.ext_ids.insert(ext, id);
        id
    }

    pub(crate) fn name(&self, id: NodeId) -> String {
        self.index.name(id)
    }

    pub(crate) fn os_name(&self, id: NodeId) -> &OsStr {
        self.index.os_name(id)
    }

    pub fn add_flags(&mut self, node: NodeId, extra: u8) {
        self.index.nodes[node as usize].flags |= extra;
    }

    /// Sum of everything added so far, on disk.
    pub fn on_disk_so_far(&self) -> u64 {
        self.index.nodes.iter().fold(0, |sum, n| sum.saturating_add(n.on_disk))
    }

    pub fn finish(self) -> Index {
        let mut index = self.index;
        // Nothing is added any more.
        index.nodes.shrink_to_fit();
        index.names.0.iter_mut().for_each(Vec::shrink_to_fit);
        index.folders.shrink_to_fit();
        let Index { nodes, types, kinds, folders, .. } = &mut index;
        for node in nodes.iter().filter(|n| n.is_file()) {
            let stat = &mut types[node.slot as usize];
            stat.files += 1;
            stat.size = stat.size.saturating_add(node.size);
            stat.on_disk = stat.on_disk.saturating_add(node.on_disk);
        }
        // TypeScript and a video format share these endings. Videos are far larger.
        for (stat, kind) in types.iter().zip(kinds.iter_mut()) {
            if matches!(stat.name.as_str(), "ts" | "mts") && stat.size / u64::from(stat.files.max(1)) < 4 << 20 {
                *kind = Kind::Code;
            }
        }
        // Children always come after their parent, so one backwards pass adds everything up.
        // The first one finds which kinds each folder holds, to make room for only those.
        for i in (1..nodes.len()).rev() {
            let node = nodes[i];
            let inside = if node.flags & flags::FOLDER != 0 {
                folders[node.slot as usize].kinds_inside
            } else if node.on_disk > 0 {
                let ext = if node.is_file() { node.slot as usize } else { 0 };
                1 << kinds[ext] as u16
            } else {
                0
            };
            folders[nodes[node.parent as usize].slot as usize].kinds_inside |= inside;
        }
        let mut values = 0;
        for folder in folders.iter_mut() {
            folder.mix_start = values;
            values += folder.kinds_inside.count_ones();
        }
        let mut mix = vec![0u64; values as usize];
        let add = |sum: &mut u64, n: u64| *sum = sum.saturating_add(n);
        for i in (1..nodes.len()).rev() {
            let child = nodes[i];
            let parent = &mut nodes[child.parent as usize];
            parent.size = parent.size.saturating_add(child.size);
            parent.on_disk = parent.on_disk.saturating_add(child.on_disk);
            let parent = parent.slot as usize;
            let (files, inside) = if child.flags & flags::FOLDER != 0 {
                let own = folders[child.slot as usize];
                for kind in bits(own.kinds_inside) {
                    let inside = mix[own.at(kind)];
                    add(&mut mix[folders[parent].at(kind)], inside);
                }
                (own.files, own.folders.saturating_add(1))
            } else {
                if child.on_disk > 0 {
                    let ext = if child.is_file() { child.slot as usize } else { 0 };
                    add(&mut mix[folders[parent].at(kinds[ext] as usize)], child.on_disk);
                }
                (u32::from(child.is_file()), 0)
            };
            let parent = &mut folders[parent];
            parent.files = parent.files.saturating_add(files);
            parent.folders = parent.folders.saturating_add(inside);
            parent.child_count += 1;
        }
        let mut next = 0;
        for folder in folders.iter_mut() {
            folder.first_child = next;
            next += folder.child_count;
            folder.child_count = 0;
        }
        let mut children = vec![0; next as usize];
        for (i, node) in nodes.iter().enumerate().skip(1) {
            let parent = &mut folders[nodes[node.parent as usize].slot as usize];
            children[(parent.first_child + parent.child_count) as usize] = i as NodeId;
            parent.child_count += 1;
        }
        index.mix = mix;
        index.children = children;
        index.sort();
        index
    }
}

/// The largest entries of a list, and what the whole list comes to.
#[derive(Debug, Default)]
pub struct Found {
    pub ids: Vec<NodeId>,
    pub count: u64,
    /// Of the files, because folders can hold other results.
    pub size: u64,
}

impl Index {
    fn sort(&mut self) {
        let (nodes, by_disk) = (&self.nodes, self.by_disk);
        let weight = |id: &NodeId| {
            let n = &nodes[*id as usize];
            if by_disk { n.on_disk } else { n.size }
        };
        for folder in self.folders.iter() {
            let range = folder.first_child as usize..(folder.first_child + folder.child_count) as usize;
            if range.len() > 1 {
                self.children[range].sort_unstable_by_key(|id| (Reverse(weight(id)), *id));
            }
        }
    }

    fn node(&self, id: NodeId) -> &Node {
        &self.nodes[id as usize]
    }

    fn folder(&self, id: NodeId) -> Option<&Folder> {
        let node = self.node(id);
        (node.flags & flags::FOLDER != 0).then(|| &self.folders[node.slot as usize])
    }

    /// Number of ids, including removed entries.
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.children(ROOT).is_empty()
    }

    pub fn root_path(&self) -> &Path {
        &self.root_path
    }

    pub fn by_disk(&self) -> bool {
        self.by_disk
    }

    /// Switches between size on disk and file size, and sorts everything again.
    pub fn set_by_disk(&mut self, by_disk: bool) {
        if self.by_disk != by_disk {
            self.by_disk = by_disk;
            self.sort();
        }
    }

    pub fn os_name(&self, id: NodeId) -> &OsStr {
        let node = self.node(id);
        let bytes = self.names.get(node.name_start, node.name_len);
        // SAFETY: `add_encoded` got one whole name, as UTF-8 or as the standard library encoded it.
        unsafe { OsStr::from_encoded_bytes_unchecked(bytes) }
    }

    pub fn name(&self, id: NodeId) -> String {
        self.os_name(id).to_string_lossy().into_owned()
    }

    /// The full path, or `None` for entries that are not real files or have a name Windows cannot reach.
    pub fn path(&self, id: NodeId) -> Option<PathBuf> {
        let mut parts = Vec::new();
        let mut at = id;
        while at != ROOT {
            if self.has(at, flags::SYNTHETIC) {
                return None;
            }
            let name = self.os_name(at);
            if !is_one_name(name) {
                return None;
            }
            parts.push(name);
            at = self.parent(at);
        }
        let mut path = self.root_path.clone();
        path.extend(parts.into_iter().rev());
        Some(path)
    }

    pub fn parent(&self, id: NodeId) -> NodeId {
        self.node(id).parent
    }

    /// Largest first, by the current weight.
    pub fn children(&self, id: NodeId) -> &[NodeId] {
        let Some(folder) = self.folder(id) else { return &[] };
        let start = folder.first_child as usize;
        &self.children[start..start + folder.child_count as usize]
    }

    pub fn is_inside(&self, mut id: NodeId, folder: NodeId) -> bool {
        while id != folder && id != ROOT {
            id = self.parent(id);
        }
        id == folder
    }

    pub fn has(&self, id: NodeId, flag: u8) -> bool {
        self.node(id).flags & flag != 0
    }

    pub fn is_folder(&self, id: NodeId) -> bool {
        self.has(id, flags::FOLDER)
    }

    pub fn size(&self, id: NodeId) -> u64 {
        self.node(id).size
    }

    pub fn on_disk(&self, id: NodeId) -> u64 {
        self.node(id).on_disk
    }

    /// Size or size on disk, whichever is shown now.
    pub fn weight(&self, id: NodeId) -> u64 {
        if self.by_disk { self.on_disk(id) } else { self.size(id) }
    }

    pub fn modified(&self, id: NodeId) -> i64 {
        self.node(id).modified
    }

    /// Files inside, or 1 for a file itself.
    pub fn files(&self, id: NodeId) -> u32 {
        self.folder(id).map_or_else(|| u32::from(self.node(id).is_file()), |f| f.files)
    }

    pub fn folders(&self, id: NodeId) -> u32 {
        self.folder(id).map_or(0, |f| f.folders)
    }

    /// Position in `types`.
    pub fn ext(&self, id: NodeId) -> u16 {
        if self.is_folder(id) { 0 } else { self.node(id).slot as u16 }
    }

    pub fn types(&self) -> &[TypeStat] {
        &self.types
    }

    pub fn type_weight(&self, ext: u16) -> u64 {
        let stat = &self.types[usize::from(ext)];
        if self.by_disk { stat.on_disk } else { stat.size }
    }

    /// Type positions, largest first. Types without files are left out.
    pub fn types_by_weight(&self) -> Vec<u16> {
        let mut ids: Vec<u16> =
            (0..self.types.len() as u16).filter(|&i| self.types[usize::from(i)].files > 0).collect();
        ids.sort_by_key(|&i| (Reverse(self.type_weight(i)), i));
        ids
    }

    /// The name of the icon for files of this type.
    pub fn type_icon(&self, ext: u16) -> &'static str {
        match (icon_of(&self.types[usize::from(ext)].name), self.kinds[usize::from(ext)]) {
            ("video", Kind::Code) => "code",
            (icon, _) => icon,
        }
    }

    pub fn type_slot(&self, ext: u16) -> usize {
        self.kinds[usize::from(ext)] as usize
    }

    pub fn color_slot(&self, id: NodeId) -> usize {
        let plain = !self.has(id, flags::FOLDER | flags::LINK | flags::SYNTHETIC);
        if plain { self.type_slot(self.ext(id)) } else { COLOR_SLOTS - 1 }
    }

    /// What is inside a folder, or the file itself.
    pub fn mix(&self, id: NodeId) -> Mix {
        let mut mix = Mix::default();
        match self.folder(id) {
            Some(folder) => bits(folder.kinds_inside).for_each(|kind| mix[kind] = self.mix[folder.at(kind)]),
            None => mix[self.color_slot(id)] = self.on_disk(id),
        }
        mix
    }

    /// The kind that takes the most space inside.
    pub fn main_kind(&self, id: NodeId) -> Kind {
        let mix = self.mix(id);
        KINDS.into_iter().rev().max_by_key(|k| mix[*k as usize]).unwrap_or(Kind::Other)
    }

    /// Files, size and size on disk of every kind that has files, largest first.
    pub fn kinds_by_weight(&self) -> Vec<(Kind, TypeStat)> {
        let mut all: Vec<_> =
            KINDS.iter().map(|k| (*k, TypeStat { name: k.name().into(), ..Default::default() })).collect();
        for (stat, kind) in self.types.iter().zip(&self.kinds) {
            let sum = &mut all[*kind as usize].1;
            sum.files += stat.files;
            sum.size = sum.size.saturating_add(stat.size);
            sum.on_disk = sum.on_disk.saturating_add(stat.on_disk);
        }
        all.retain(|(_, stat)| stat.files > 0);
        all.sort_by_key(|(_, s)| Reverse(if self.by_disk { s.on_disk } else { s.size }));
        all
    }

    fn is_live_file(&self, id: NodeId) -> bool {
        !self.has(id, flags::FOLDER | flags::LINK | flags::SYNTHETIC | flags::REMOVED)
    }

    /// All files that still exist, in no useful order.
    pub fn all_files(&self) -> impl Iterator<Item = NodeId> + '_ {
        (0..self.nodes.len() as NodeId).filter(|&id| self.is_live_file(id))
    }

    pub fn largest_files(&self, limit: usize, keep: impl Fn(NodeId) -> bool) -> Found {
        self.largest(limit, self.all_files().filter(|&id| keep(id)))
    }

    fn largest(&self, limit: usize, all: impl Iterator<Item = NodeId>) -> Found {
        let mut found = Found::default();
        let mut heap = BinaryHeap::with_capacity(limit + 1);
        for id in all {
            found.count += 1;
            // What is in a folder can be a result as well.
            if !self.is_folder(id) {
                found.size = found.size.saturating_add(self.weight(id));
            }
            heap.push(Reverse((self.weight(id), Reverse(id))));
            if heap.len() > limit {
                heap.pop();
            }
        }
        found.ids = heap.into_sorted_vec().into_iter().map(|Reverse((_, Reverse(id)))| id).collect();
        found
    }

    /// Takes an entry with everything in it out of the tree and all totals.
    pub fn remove(&mut self, id: NodeId) {
        if id == ROOT || self.has(id, flags::REMOVED) {
            return;
        }
        let gone = *self.node(id);
        let files = self.files(id);
        let folders = self.folders(id) + u32::from(gone.flags & flags::FOLDER != 0);
        let gone_mix = self.mix(id);

        let mut stack = vec![id];
        while let Some(at) = stack.pop() {
            stack.extend_from_slice(self.children(at));
            if self.is_live_file(at) {
                let (size, on_disk) = (self.size(at), self.on_disk(at));
                let ext = usize::from(self.ext(at));
                let stat = &mut self.types[ext];
                stat.files -= 1;
                stat.size = stat.size.saturating_sub(size);
                stat.on_disk = stat.on_disk.saturating_sub(on_disk);
            }
            self.nodes[at as usize].flags |= flags::REMOVED;
        }

        let parent = &mut self.folders[self.nodes[gone.parent as usize].slot as usize];
        let range = parent.first_child as usize..(parent.first_child + parent.child_count) as usize;
        parent.child_count -= 1;
        let siblings = &mut self.children[range];
        if let Some(position) = siblings.iter().position(|&c| c == id) {
            siblings[position..].rotate_left(1);
        }

        let mut at = gone.parent;
        loop {
            let node = &mut self.nodes[at as usize];
            node.size = node.size.saturating_sub(gone.size);
            node.on_disk = node.on_disk.saturating_sub(gone.on_disk);
            let up = node.parent;
            let folder = &mut self.folders[node.slot as usize];
            folder.files = folder.files.saturating_sub(files);
            folder.folders = folder.folders.saturating_sub(folders);
            for kind in bits(folder.kinds_inside) {
                let value = &mut self.mix[folder.at(kind)];
                *value = value.saturating_sub(gone_mix[kind]);
            }
            if at == ROOT {
                break;
            }
            self.resort_child(up, at);
            at = up;
        }
    }

    /// Puts an entry back that `remove` took out. False when it was not removed, or its folder is gone too.
    pub fn restore(&mut self, id: NodeId) -> bool {
        if id == ROOT || !self.has(id, flags::REMOVED) || self.has(self.parent(id), flags::REMOVED) {
            return false;
        }
        let back = *self.node(id);
        let slot = self.nodes[back.parent as usize].slot as usize;
        let start = self.folders[slot].first_child as usize;
        let end = start + self.folders[slot].child_count as usize;
        // Removed entries wait right behind the ones that are left.
        let Some(position) = self.children[end..].iter().position(|&c| c == id) else { return false };
        self.children[end..=end + position].rotate_right(1);
        self.folders[slot].child_count += 1;

        // Only what was there when it was removed: earlier removals are no longer among the children.
        let mut stack = vec![id];
        while let Some(at) = stack.pop() {
            self.nodes[at as usize].flags &= !flags::REMOVED;
            stack.extend_from_slice(self.children(at));
            if self.is_live_file(at) {
                let (size, on_disk) = (self.size(at), self.on_disk(at));
                let stat = &mut self.types[usize::from(self.nodes[at as usize].slot as u16)];
                stat.files += 1;
                stat.size = stat.size.saturating_add(size);
                stat.on_disk = stat.on_disk.saturating_add(on_disk);
            }
        }

        let (files, back_mix) = (self.files(id), self.mix(id));
        let folders = self.folders(id) + u32::from(back.flags & flags::FOLDER != 0);
        let mut at = back.parent;
        loop {
            let node = &mut self.nodes[at as usize];
            node.size = node.size.saturating_add(back.size);
            node.on_disk = node.on_disk.saturating_add(back.on_disk);
            let up = node.parent;
            let folder = &mut self.folders[node.slot as usize];
            folder.files = folder.files.saturating_add(files);
            folder.folders = folder.folders.saturating_add(folders);
            for kind in bits(folder.kinds_inside) {
                let value = &mut self.mix[folder.at(kind)];
                *value = value.saturating_add(back_mix[kind]);
            }
            if at == ROOT {
                break;
            }
            at = up;
        }
        self.sort();
        true
    }

    /// Moves a child that became smaller to its new place.
    fn resort_child(&mut self, parent: NodeId, child: NodeId) {
        let Some(folder) = self.folder(parent) else { return };
        let start = folder.first_child as usize;
        let end = start + folder.child_count as usize;
        let Some(from) = self.children[start..end].iter().position(|&c| c == child) else { return };
        let from = start + from;
        let weight = self.weight(child);
        let smaller = self.children[from + 1..end].iter().take_while(|&&c| self.weight(c) > weight).count();
        self.children[from..=from + smaller].rotate_left(1);
    }

    /// Finds entries that match every word: text, `.ext`, `>100mb` or `<1gb`.
    /// Largest first. Returns `None` when `cancel` was set.
    pub fn search(&self, query: &str, limit: usize, keep: impl Fn(NodeId) -> bool, cancel: &AtomicBool) -> Option<Found> {
        let terms: Vec<Term> = query.split_whitespace().map(|w| Term::parse(w, self)).collect();
        if terms.is_empty() {
            return Some(Found::default());
        }
        // A file has one ending, so several of them mean any of them.
        let (endings, rest): (Vec<_>, Vec<_>) = terms.into_iter().partition(|t| matches!(t, Term::Type(_)));
        let stopped = || cancel.load(Ordering::Relaxed);
        let matches = |id: NodeId| {
            !self.has(id, flags::REMOVED | flags::SYNTHETIC)
                && (endings.is_empty() || endings.iter().any(|t| t.matches(self, id)))
                && rest.iter().all(|t| t.matches(self, id))
                && keep(id)
        };
        let all = (1..self.nodes.len() as NodeId).take_while(|id| id % 8192 != 0 || !stopped());
        let found = self.largest(limit, all.filter(|&id| matches(id)));
        (!stopped()).then_some(found)
    }
}

enum Term {
    Text(String),
    Path(String),
    Type(Option<u16>),
    Over(u64),
    Under(u64),
}

impl Term {
    fn parse(word: &str, index: &Index) -> Self {
        if let Some(size) = word.strip_prefix('>').and_then(parse_size) {
            return Self::Over(size);
        }
        if let Some(size) = word.strip_prefix('<').and_then(parse_size) {
            return Self::Under(size);
        }
        let lower = word.to_lowercase();
        let ext = lower.strip_prefix("*.").or_else(|| lower.strip_prefix('.'));
        if let Some(ext) = ext.filter(|e| !e.is_empty()) {
            let known = index.types.iter().position(|t| t.name == ext);
            // An unknown one is usually half typed, so it keeps matching as text.
            return match known {
                Some(i) => Self::Type(Some(i as u16)),
                None if lower.starts_with('*') => Self::Type(None),
                None => Self::Text(lower),
            };
        }
        if lower.contains(['\\', '/']) { Self::Path(lower.replace('/', "\\")) } else { Self::Text(lower) }
    }

    fn matches(&self, index: &Index, id: NodeId) -> bool {
        match self {
            Self::Text(text) => contains_ignoring_case(index.os_name(id), text),
            Self::Path(text) => {
                index.path(id).is_some_and(|p| p.to_string_lossy().to_lowercase().contains(text))
            }
            Self::Type(ext) => index.is_live_file(id) && Some(index.ext(id)) == *ext,
            Self::Over(size) => index.weight(id) > *size,
            Self::Under(size) => index.weight(id) < *size,
        }
    }
}

fn contains_ignoring_case(name: &OsStr, lower: &str) -> bool {
    let (name_bytes, needle) = (name.as_encoded_bytes(), lower.as_bytes());
    if name_bytes.is_ascii() || lower.is_ascii() && !needle.contains(&b'k') && !needle.contains(&b's') {
        return name_bytes.windows(needle.len()).any(|w| w.eq_ignore_ascii_case(needle));
    }
    name.to_string_lossy().to_lowercase().contains(lower)
}

fn parse_size(text: &str) -> Option<u64> {
    let text = text.to_lowercase();
    let digits = text.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let unit = match text[digits.len()..].trim_end_matches('b') {
        "" => 1.0,
        "k" => 1024.0,
        "m" => 1024.0 * 1024.0,
        "g" => 1024.0 * 1024.0 * 1024.0,
        "t" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };
    let number: f64 = digits.replace(',', ".").parse().ok()?;
    (number >= 0.0).then_some((number * unit) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(size: u64) -> Meta {
        Meta { size, on_disk: size.next_multiple_of(4096), modified: 0, flags: 0 }
    }

    fn folder() -> Meta {
        Meta { flags: flags::FOLDER, ..Meta::default() }
    }

    /// C:\ { a { big.MP4 50000, small.txt 10 }, b { c { photo.jpg 9000 } }, loose.txt 100 }
    fn sample() -> (Index, [NodeId; 7]) {
        let mut b = IndexBuilder::new(PathBuf::from(r"C:\"));
        let loose = b.add(ROOT, "loose.txt".as_ref(), file(100));
        let bb = b.add(ROOT, "b".as_ref(), folder());
        let a = b.add(ROOT, "a".as_ref(), folder());
        let small = b.add(a, "small.txt".as_ref(), file(10));
        let big = b.add(a, "big.MP4".as_ref(), file(50000));
        let c = b.add(bb, "c".as_ref(), folder());
        let photo = b.add(c, "photo.jpg".as_ref(), file(9000));
        (b.finish(), [loose, bb, a, small, big, c, photo])
    }

    #[test]
    fn totals_add_up_and_children_are_sorted() {
        let (i, [loose, b, a, small, big, c, photo]) = sample();
        assert_eq!((i.size(ROOT), i.files(ROOT), i.folders(ROOT)), (59110, 4, 3));
        assert_eq!(i.children(ROOT), [a, b, loose]);
        assert_eq!(i.children(a), [big, small]);
        assert_eq!((i.size(b), i.files(b), i.folders(b)), (9000, 1, 1));
        assert_eq!(i.path(photo).unwrap(), PathBuf::from(r"C:\b\c\photo.jpg"));
        assert!(i.is_inside(photo, b) && i.is_inside(c, ROOT) && !i.is_inside(photo, a));
    }

    #[test]
    fn types_merge_case_and_know_their_kind() {
        let (i, [loose, _, a, small, big, ..]) = sample();
        let names: Vec<_> =
            i.types_by_weight().iter().map(|&t| i.types()[usize::from(t)].name.clone()).collect();
        assert_eq!(names, ["mp4", "jpg", "txt"]);
        let slot = |k: Kind| k as usize;
        assert_eq!((i.color_slot(big), i.color_slot(loose)), (slot(Kind::Video), slot(Kind::Document)));
        assert_eq!(i.color_slot(a), COLOR_SLOTS - 1);
        assert_eq!(i.ext(small), i.ext(loose));
    }

    #[test]
    fn removing_updates_every_total() {
        let (mut i, [loose, b, a, _, big, _, photo]) = sample();
        i.remove(big);
        assert_eq!((i.size(a), i.size(ROOT), i.files(ROOT)), (10, 9110, 3));
        // `b` is now the biggest folder. `a` and `loose` both take one cluster.
        assert_eq!(i.children(ROOT)[0], b);
        assert_eq!(i.children(ROOT).len(), 3);
        i.remove(b);
        assert_eq!((i.size(ROOT), i.files(ROOT), i.folders(ROOT)), (110, 2, 1));
        assert!(i.has(photo, flags::REMOVED));
        assert!(!i.children(ROOT).contains(&b) && i.children(ROOT).contains(&loose));
        i.remove(b);
        i.remove(ROOT);
        assert_eq!(i.files(ROOT), 2);
        assert_eq!(i.types_by_weight().len(), 1);
    }

    #[test]
    fn restoring_undoes_a_removal() {
        let (fresh, [loose, b, a, small, big, c, photo]) = sample();
        let same = |i: &Index| {
            for id in 0..i.len() as NodeId {
                assert!(!i.has(id, flags::REMOVED));
                assert_eq!(i.children(id), fresh.children(id));
                assert_eq!((i.size(id), i.on_disk(id)), (fresh.size(id), fresh.on_disk(id)));
                assert_eq!((i.files(id), i.folders(id), i.mix(id)), (fresh.files(id), fresh.folders(id), fresh.mix(id)));
            }
            assert_eq!(i.types_by_weight(), fresh.types_by_weight());
            assert_eq!(i.kinds_by_weight(), fresh.kinds_by_weight());
        };
        let mut i = fresh.clone();
        for id in [loose, b, a, small, big, c, photo] {
            i.remove(id);
            assert!(i.restore(id) && !i.restore(id));
            same(&i);
        }
        // In another order than they were removed, and one inside the other.
        for id in [small, a, loose] {
            i.remove(id);
        }
        assert!(!i.restore(small), "its folder is gone");
        assert!(i.restore(a) && i.has(small, flags::REMOVED));
        assert_eq!(i.children(a), [big]);
        assert!(i.restore(loose) && i.restore(small));
        same(&i);
    }

    #[test]
    fn folders_know_what_is_inside() {
        let (mut i, [_, b, a, _, big, _, photo]) = sample();
        assert_eq!(i.mix(ROOT).iter().sum::<u64>(), i.on_disk(ROOT));
        assert_eq!(i.mix(a)[Kind::Video as usize], i.on_disk(big));
        assert_eq!(
            (i.main_kind(ROOT), i.main_kind(b), i.main_kind(photo)),
            (Kind::Video, Kind::Image, Kind::Image)
        );
        assert_eq!(
            i.kinds_by_weight().iter().map(|k| k.0).collect::<Vec<_>>(),
            [Kind::Video, Kind::Image, Kind::Document]
        );
        i.remove(big);
        assert_eq!((i.mix(ROOT)[0], i.mix(a)[0], i.main_kind(ROOT)), (0, 0, Kind::Image));
        i.remove(b);
        assert_eq!(i.mix(ROOT).iter().sum::<u64>(), i.on_disk(ROOT));
    }

    #[test]
    fn weight_mode_changes_the_order() {
        let mut b = IndexBuilder::new(PathBuf::from("X"));
        let sparse = b.add(ROOT, "s".as_ref(), Meta { size: 1000, on_disk: 1, ..Meta::default() });
        let plain = b.add(ROOT, "p".as_ref(), Meta { size: 10, on_disk: 10, ..Meta::default() });
        let mut i = b.finish();
        assert_eq!(i.children(ROOT), [plain, sparse]);
        i.set_by_disk(false);
        assert_eq!(i.children(ROOT), [sparse, plain]);
    }

    #[test]
    fn search_combines_words() {
        let (i, [loose, _, a, small, big, c, photo]) = sample();
        let find = |q: &str| i.search(q, 100, |_| true, &AtomicBool::new(false)).unwrap().ids;
        assert_eq!(find("BIG"), [big]);
        assert_eq!(find(".txt"), [loose, small]);
        assert_eq!(find("*.txt lo"), [loose]);
        assert_eq!(find(">40kb"), [a, big]);
        assert_eq!(find(r"b\c\ph"), [photo]);
        assert_eq!(find("*.nope"), [] as [NodeId; 0]);
        assert_eq!(find("  "), [] as [NodeId; 0]);
        assert!(find("c").contains(&c));
        assert!(find(">x").is_empty());
        assert!(i.search("a", 2, |_| true, &AtomicBool::new(false)).unwrap().ids.len() <= 2);
    }

    #[test]
    fn largest_files_are_ordered_and_limited() {
        let (i, [_, _, _, _, big, _, photo]) = sample();
        let two = i.largest_files(2, |_| true);
        assert_eq!((two.ids, two.count, two.size), (vec![big, photo], 4, 73_728));
        assert_eq!(i.largest_files(5, |id| id != big).ids[0], photo);
    }

    #[test]
    fn names_that_are_paths_lead_nowhere() {
        let mut b = IndexBuilder::new(PathBuf::from(r"E:\"));
        for name in [r"a\b", r"C:\Users", "a/b", "a:stream", "..", ".", ""] {
            let odd = b.add(ROOT, name.as_ref(), folder());
            b.add(odd, "inside.txt".as_ref(), file(1));
        }
        let good = b.add(ROOT, "..a. b".as_ref(), file(1));
        let i = b.finish();
        assert!((1..good).all(|id| i.path(id).is_none()));
        assert_eq!(i.path(good), Some(PathBuf::from(r"E:\..a. b")));
    }

    #[test]
    fn small_ts_files_are_code() {
        for (size, kind) in [(20_000, Kind::Code), (900 << 20, Kind::Video)] {
            let mut b = IndexBuilder::new(PathBuf::from(r"C:\"));
            let id = b.add(ROOT, "a.ts".as_ref(), file(size));
            let i = b.finish();
            assert_eq!((i.color_slot(id), i.main_kind(ROOT)), (kind as usize, kind));
            assert_eq!(i.type_icon(i.ext(id)), if kind == Kind::Code { "code" } else { "video" });
        }
    }

    #[test]
    fn several_endings_and_a_filter() {
        let (i, [_, _, _, small, big, ..]) = sample();
        let find = |q: &str, keep: &dyn Fn(NodeId) -> bool| i.search(q, 1, keep, &AtomicBool::new(false)).unwrap();
        let both = find(".mp4 .txt", &|_| true);
        assert_eq!((both.ids, both.count), (vec![big], 3));
        assert_eq!(find(".mp4 .txt small", &|_| true).ids, [small]);
        assert_eq!(find(".mp4 .txt", &|id| id != big).count, 2);
        assert!(i.search("a", 1, |_| true, &AtomicBool::new(true)).is_none());
    }

    #[test]
    fn broken_utf16_names_survive() {
        use std::os::windows::ffi::{OsStrExt, OsStringExt};
        let wide = [0x61, 0xD800, 0x62];
        let name = std::ffi::OsString::from_wide(&wide);
        let mut b = IndexBuilder::new(PathBuf::from(r"C:\"));
        let id = b.add(ROOT, &name, file(1));
        let path = b.finish().path(id).unwrap();
        assert_eq!(path.file_name().unwrap().encode_wide().collect::<Vec<_>>(), wide);
    }

    #[test]
    fn many_entries_cross_pages_and_blocks() {
        let mut b = IndexBuilder::new(PathBuf::from(r"C:\"));
        let count = PAGE + 100;
        let name = |i: usize| format!("{i:0>40}");
        for i in 0..count {
            let parent = b.add(ROOT, name(i).as_ref(), folder());
            b.add(parent, "f.bin".as_ref(), file(1));
        }
        let i = b.finish();
        assert_eq!((i.files(ROOT) as usize, i.folders(ROOT) as usize), (count, count));
        assert_eq!(i.mix(ROOT).iter().sum::<u64>(), 4096 * count as u64);
        for id in [1, PAGE - 1, PAGE + 1, 2 * count - 1] {
            assert_eq!(i.name(id as NodeId), name((id - 1) / 2));
        }
    }

    #[test]
    fn encoded_names_match_the_standard_library() {
        for wide in [vec![0x61, 0xE5, 0xD83D, 0xDE00], vec![0x61, 0xDE00, 0x62, 0xD83D]] {
            let mut bytes = Vec::new();
            encode_name(wide.iter().copied(), &mut bytes);
            assert_eq!(bytes, OsString::from_wide(&wide).as_encoded_bytes());
        }
    }

    #[test]
    fn synthetic_entries_have_no_path() {
        let mut b = IndexBuilder::new(PathBuf::from(r"C:\"));
        let id = b.add(
            ROOT,
            "System and hidden".as_ref(),
            Meta { flags: flags::SYNTHETIC, on_disk: 5, ..Meta::default() },
        );
        let i = b.finish();
        assert_eq!((i.path(id), i.files(ROOT), i.on_disk(ROOT)), (None, 0, 5));
    }
}
