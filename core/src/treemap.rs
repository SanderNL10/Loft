//! The map: squarified layout on whole pixels, hit testing and drawing.

use std::collections::HashMap;

use crate::index::{Index, NodeId, ROOT};
use crate::kinds::Kind;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.w && y < self.y + self.h
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Tile {
    pub node: NodeId,
    pub rect: Rect,
    pub depth: u8,
}

#[derive(Clone, Debug)]
pub struct Layout {
    pub root: NodeId,
    pub width: u32,
    pub height: u32,
    /// Files, folders too small to split, and one block per folder for entries too small to show.
    pub tiles: Vec<Tile>,
    /// Folder frames, parents before children.
    pub folders: Vec<Tile>,
    scale: f32,
}

/// Below this many square pixels (at scale 1) an entry is noise, not a block.
const MIN_AREA: f64 = 16.0;
const MIN_SIDE: f64 = 3.0;
/// Strips thinner than this look like scratches, so they are left to the frame.
const THIN: f64 = 5.0;

pub fn layout(index: &Index, root: NodeId, width: u32, height: u32, scale: f32) -> Layout {
    let scale = if scale.is_finite() { scale.clamp(0.5, 8.0) } else { 1.0 };
    let mut map = Layout { root, width, height, tiles: Vec::new(), folders: Vec::new(), scale };
    if width == 0 || height == 0 || index.weight(root) == 0 {
        return map;
    }
    let s = f64::from(scale);
    let gap = s.round().max(1.0);
    // An explicit stack, because paths can be hundreds of folders deep.
    let mut stack = vec![(root, [0.0, 0.0, f64::from(width), f64::from(height)], 0u8)];
    let mut placed = Vec::new();
    while let Some((node, [x, y, w, h], depth)) = stack.pop() {
        let tile = Tile { node, rect: rect(x, y, w, h), depth };
        let pad = match depth {
            0 => 0.0,
            1 | 2 => (2.0 * s).round(),
            _ => gap,
        };
        let (iw, ih) = (w - 2.0 * pad, h - 2.0 * pad);
        if !index.is_folder(node) || index.children(node).is_empty() || iw < MIN_SIDE || ih < MIN_SIDE {
            map.tiles.push(tile);
            continue;
        }
        // One gap wider and taller than the content, so that taking a gap off every child ends flush.
        let area = [x + pad, y + pad, iw + gap, ih + gap];
        placed.clear();
        let rest = squarify(index, node, area, s, &mut placed);
        if placed.is_empty() && depth > 0 {
            map.tiles.push(tile);
            continue;
        }
        map.folders.push(tile);
        let below = depth.saturating_add(1);
        let snap = |[x, y, w, h]: [f64; 4]| {
            let (left, top) = (x.round(), y.round());
            let (w, h) = ((x + w).round() - gap - left, (y + h).round() - gap - top);
            (w >= 1.0 && h >= 1.0).then_some([left, top, w, h])
        };
        for &(child, area) in &placed {
            let Some([x, y, w, h]) = snap(area) else { continue };
            if index.is_folder(child) {
                stack.push((child, [x, y, w, h], below));
            } else {
                map.tiles.push(Tile { node: child, rect: rect(x, y, w, h), depth: below });
            }
        }
        if let Some([x, y, w, h]) = rest.and_then(snap) {
            if w.min(h) >= (THIN * s).round() - gap {
                map.tiles.push(Tile { node, rect: rect(x, y, w, h), depth: below });
            }
        }
    }
    map
}

fn rect(x: f64, y: f64, w: f64, h: f64) -> Rect {
    Rect { x: x as f32, y: y as f32, w: w as f32, h: h as f32 }
}

/// Fills `area` with the children that are big enough to see and returns what is left over.
/// Only looks at the children it places, so a huge folder costs no more than a small one.
fn squarify(
    index: &Index,
    folder: NodeId,
    area: [f64; 4],
    scale: f64,
    out: &mut Vec<(NodeId, [f64; 4])>,
) -> Option<[f64; 4]> {
    let [mut x, mut y, mut w, mut h] = area;
    let per_byte = w * h / index.weight(folder) as f64;
    let size = |id: NodeId| index.weight(id) as f64 * per_byte;
    let visible = MIN_AREA * scale * scale;
    let mut children = index.children(folder);
    while w > 0.0 && h > 0.0 {
        let Some(&first) = children.first() else { break };
        let side = w.min(h);
        let largest = size(first);
        // Sorted, so nothing after the first invisible child is visible.
        if largest < visible {
            break;
        }
        let (mut sum, mut count, mut worst) = (0.0, 0, f64::INFINITY);
        for &child in children {
            let next = size(child);
            if next < visible {
                break;
            }
            let total = sum + next;
            let ratio = (side * side * largest / (total * total)).max(total * total / (side * side * next));
            if ratio > worst {
                break;
            }
            (sum, count, worst) = (total, count + 1, ratio);
        }
        let wide = w >= h;
        let long = if wide { w } else { h };
        let thick = (sum / side).min(long);
        if thick < THIN * scale {
            break;
        }
        let mut before = 0.0;
        for &child in &children[..count] {
            let after = before + size(child);
            let (from, to) = (side * (before / sum), side * (after / sum));
            out.push((
                child,
                if wide { [x, y + from, thick, to - from] } else { [x + from, y, to - from, thick] },
            ));
            before = after;
        }
        children = &children[count..];
        if wide {
            (x, w) = (x + thick, w - thick);
        } else {
            (y, h) = (y + thick, h - thick);
        }
    }
    (w * h >= visible).then_some([x, y, w, h])
}

impl Layout {
    /// The entry and tile under a point in physical pixels.
    pub fn hit(&self, x: f32, y: f32) -> Option<(NodeId, Rect)> {
        let leaf = self.tiles.iter().find(|t| t.rect.contains(x, y));
        leaf.or_else(|| self.folders.iter().rev().find(|t| t.rect.contains(x, y))).map(|t| (t.node, t.rect))
    }

    pub fn rect_of(&self, index: &Index, node: NodeId) -> Option<Rect> {
        // Distance from `node` upwards, so one pass over the tiles finds the nearest one.
        let mut chain = HashMap::from([(node, 0)]);
        let mut at = node;
        while at != self.root && at != ROOT {
            at = index.parent(at);
            chain.insert(at, chain.len());
        }
        if at != self.root {
            return None;
        }
        // Frames first: a folder's block of small entries carries the folder's id too.
        self.folders
            .iter()
            .chain(&self.tiles)
            .filter_map(|t| chain.get(&t.node).map(|&far| (far, t.rect)))
            .min_by_key(|&(far, _)| far)
            .map(|(_, rect)| rect)
    }
}

/// Files to bring out on the map, while the rest fades.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Highlight {
    /// Position of the file type in `Index::types`.
    Type(u16),
    Kind(Kind),
}

impl Highlight {
    pub fn holds(self, index: &Index, id: NodeId) -> bool {
        !index.is_folder(id)
            && match self {
                Self::Type(ext) => index.ext(id) == ext,
                Self::Kind(kind) => index.color_slot(id) == kind as usize,
            }
    }
}

pub fn draw(layout: &Layout, index: &Index, colors: &[[u8; 3]], highlight: Option<Highlight>) -> Vec<u8> {
    let width = layout.width as usize;
    let mut pixels = vec![0; width * layout.height as usize * 4];
    let scale = layout.scale;
    let radius = |r: &Rect| if r.w.min(r.h) > 10.0 * scale { 3.0 * scale } else { 0.0 };
    // The root has no frame, so the window shows between the top folders.
    for frame in layout.folders.iter().filter(|f| f.depth > 0) {
        // Replaces instead of adding up, so that deep nesting does not turn white.
        let alpha = 10 + 4 * frame.depth.min(4);
        fill(&mut pixels, width, &frame.rect, radius(&frame.rect) + 1.0, |_| [255, 255, 255, alpha]);
    }
    for tile in &layout.tiles {
        // A block of small things has the color of most of what is in that folder.
        let slot = if index.is_folder(tile.node) { index.main_kind(tile.node) as usize } else { index.color_slot(tile.node) };
        let color = colors.get(slot).copied().unwrap_or([128; 3]);
        let lit = highlight.is_none_or(|h| h.holds(index, tile.node));
        // Blocks standing for many small things are quieter than real files.
        let alpha = match (lit, index.is_folder(tile.node)) {
            (false, _) => 64,
            (true, true) => 120,
            (true, false) => 255,
        };
        let height = tile.rect.h.max(1.0);
        fill(&mut pixels, width, &tile.rect, radius(&tile.rect), |row| {
            // 4 percent lighter at the top, 4 percent darker at the bottom.
            let light = 1.04 - 0.08 * ((row as f32 + 0.5) / height);
            let [r, g, b] = color.map(|c| (f32::from(c) * light).round().min(255.0) as u8);
            [r, g, b, alpha]
        });
    }
    pixels
}

/// Puts a rounded rectangle on whole pixels into an RGBA image `width` pixels wide.
fn fill(pixels: &mut [u8], width: usize, rect: &Rect, radius: f32, color: impl Fn(usize) -> [u8; 4]) {
    let (left, top) = (rect.x as usize, rect.y as usize);
    let (w, h) = (rect.w as usize, rect.h as usize);
    let corner = (radius.ceil() as usize).min(w / 2).min(h / 2);
    for row in 0..h {
        let paint = color(row);
        let start = ((top + row) * width + left) * 4;
        let line = &mut pixels[start..start + w * 4];
        let edge = row.min(h - 1 - row);
        if edge >= corner {
            line.as_chunks_mut::<4>().0.fill(paint);
            continue;
        }
        line.as_chunks_mut::<4>().0[corner..w - corner].fill(paint);
        for column in 0..corner {
            let dx = radius - (column as f32 + 0.5);
            let dy = radius - (edge as f32 + 0.5);
            let cover = (radius - dx.max(0.0).hypot(dy.max(0.0)) + 0.5).clamp(0.0, 1.0);
            for at in [column, w - 1 - column] {
                mix(&mut line[at * 4..at * 4 + 4], paint, cover);
            }
        }
    }
}

/// Moves a straight-alpha pixel towards `paint` by `cover`.
fn mix(pixel: &mut [u8], paint: [u8; 4], cover: f32) {
    let old = f32::from(pixel[3]) * (1.0 - cover);
    let new = f32::from(paint[3]) * cover;
    let alpha = old + new;
    if alpha <= 0.0 {
        return;
    }
    for (p, c) in pixel.iter_mut().zip(&paint[..3]) {
        *p = ((f32::from(*p) * old + f32::from(*c) * new) / alpha).round() as u8;
    }
    pixel[3] = alpha.round() as u8;
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::path::PathBuf;
    use std::time::Instant;

    use super::*;
    use crate::kinds::KINDS;
    use crate::index::{COLOR_SLOTS, IndexBuilder, Meta, flags};

    fn file(size: u64) -> Meta {
        Meta { size, on_disk: size, modified: 0, flags: 0 }
    }

    fn folder() -> Meta {
        Meta { flags: flags::FOLDER, ..Meta::default() }
    }

    fn flat(sizes: &[u64]) -> (Index, Vec<NodeId>) {
        let mut b = IndexBuilder::new(PathBuf::from("X"));
        let ids = sizes
            .iter()
            .enumerate()
            .map(|(i, &s)| b.add(ROOT, format!("f{i}.bin").as_ref(), file(s)))
            .collect();
        (b.finish(), ids)
    }

    struct Random(u64);

    impl Random {
        fn below(&mut self, limit: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 % limit
        }
    }

    /// Looks like a used drive: games, videos, photos, code and system folders.
    fn generated(files: usize) -> Index {
        // (name, share of files, files per folder, typical size in KiB, extensions)
        const KINDS: [(&str, usize, usize, u64, &[&str]); 7] = [
            ("Games", 4, 30, 300_000, &["pak", "pak", "bin", "dll"]),
            ("Videos", 1, 12, 700_000, &["mp4", "mkv"]),
            ("Pictures", 15, 200, 3_000, &["jpg", "jpg", "png", "raw"]),
            ("Code", 30, 25, 40, &["rs", "js", "json", "obj", "pdb"]),
            ("Windows", 35, 300, 500, &["dll", "exe", "sys", "mui"]),
            ("Downloads", 3, 60, 40_000, &["zip", "iso", "exe", "msi", "pdf"]),
            ("Documents", 12, 40, 300, &["pdf", "docx", "xlsx", "txt"]),
        ];
        let mut random = Random(0x2545_F491_4F6C_DD1D);
        let mut b = IndexBuilder::new(PathBuf::from(r"C:\"));
        for (name, share, per_folder, kib, extensions) in KINDS {
            let top = b.add(ROOT, name.as_ref(), folder());
            let mut parents = vec![top];
            let mut left = files * share / 100;
            while left > 0 {
                let parent = parents[random.below(parents.len().min(12) as u64) as usize];
                let dir = b.add(parent, format!("d{}", parents.len()).as_ref(), folder());
                parents.push(dir);
                let ext = random.below(extensions.len() as u64) as usize;
                let weight = 1 + random.below(8) * random.below(8);
                for i in 0..left.min(1 + random.below(per_folder as u64 * 2) as usize) {
                    let ext = if random.below(4) == 0 {
                        extensions[random.below(extensions.len() as u64) as usize]
                    } else {
                        extensions[ext]
                    };
                    let skew = 1 + random.below(30);
                    let size = kib * 1024 * weight * 30 / (skew * skew + 20);
                    b.add(dir, format!("f{i}.{ext}").as_ref(), file(size));
                    left -= 1;
                }
            }
        }
        b.finish()
    }

    #[test]
    fn areas_match_weights() {
        let (i, ids) = flat(&[60, 30, 10]);
        let map = layout(&i, ROOT, 100, 100, 1.0);
        let areas: Vec<f32> = ids
            .iter()
            .map(|&id| {
                let r = map.rect_of(&i, id).unwrap();
                (r.w + 1.0) * (r.h + 1.0)
            })
            .collect();
        for (got, want) in [(areas[0] / areas[2], 6.0), (areas[1] / areas[2], 3.0)] {
            assert!((got / want - 1.0).abs() < 0.05, "{got} {want}");
        }
    }

    #[test]
    fn tiles_stay_inside_and_do_not_overlap() {
        let i = generated(2000);
        for (width, height, scale) in [(1200, 700, 1.0), (801, 333, 1.5), (90, 600, 2.0)] {
            let map = layout(&i, ROOT, width, height, scale);
            assert!(!map.tiles.is_empty());
            let mut taken = vec![false; (width * height) as usize];
            for t in &map.tiles {
                let r = t.rect;
                assert!(r.x >= 0.0 && r.y >= 0.0 && r.w >= 1.0 && r.h >= 1.0, "{r:?}");
                assert!(r.x + r.w <= width as f32 && r.y + r.h <= height as f32, "{r:?}");
                for y in r.y as u32..(r.y + r.h) as u32 {
                    for x in r.x as u32..(r.x + r.w) as u32 {
                        let at = (y * width + x) as usize;
                        assert!(!taken[at], "overlap at {x} {y}");
                        taken[at] = true;
                    }
                }
            }
        }
    }

    #[test]
    fn neighbors_keep_a_hairline() {
        let (i, _) = flat(&[5, 4, 3, 3, 2, 2, 1, 1]);
        let map = layout(&i, ROOT, 300, 200, 1.0);
        for a in &map.tiles {
            for b in &map.tiles {
                let (a, b) = (a.rect, b.rect);
                let rows = a.y < b.y + b.h && b.y < a.y + a.h;
                assert!(!(rows && b.x == a.x + a.w), "{a:?} {b:?}");
            }
        }
        // No gap is wasted at the outer edges.
        assert!(map.tiles.iter().any(|t| t.rect.x + t.rect.w == 300.0));
        assert!(map.tiles.iter().any(|t| t.rect.y + t.rect.h == 200.0));
    }

    #[test]
    fn zero_sized_files_and_empty_root_do_not_panic() {
        let empty = IndexBuilder::new(PathBuf::from("X")).finish();
        let (zeros, _) = flat(&[0, 0, 0]);
        for i in [empty, zeros] {
            for (w, h) in [(100, 100), (0, 0), (1, 1)] {
                let map = layout(&i, ROOT, w, h, f32::NAN);
                assert!(map.tiles.is_empty() && map.folders.is_empty());
                assert_eq!(map.hit(0.0, 0.0), None);
                assert_eq!(draw(&map, &i, &[], None).len(), (w * h * 4) as usize);
            }
        }
    }

    #[test]
    fn hit_finds_the_tile_center() {
        let i = generated(3000);
        let map = layout(&i, ROOT, 900, 600, 1.0);
        for t in &map.tiles {
            let r = t.rect;
            assert_eq!(map.hit(r.x + r.w / 2.0, r.y + r.h / 2.0), Some((t.node, t.rect)));
        }
        for (x, y) in [(-1.0, 5.0), (5.0, -1.0), (900.0, 5.0), (5.0, 600.0)] {
            assert_eq!(map.hit(x, y), None);
        }
    }

    #[test]
    fn rect_of_falls_back_to_an_ancestor() {
        let mut b = IndexBuilder::new(PathBuf::from("X"));
        let a = b.add(ROOT, "a".as_ref(), folder());
        b.add(a, "big".as_ref(), file(1_000_000));
        let tiny = b.add(a, "tiny".as_ref(), file(1));
        let other = b.add(ROOT, "o".as_ref(), folder());
        let far = b.add(other, "far".as_ref(), file(1_000_000));
        let i = b.finish();
        let map = layout(&i, ROOT, 200, 100, 1.0);
        assert_eq!(map.rect_of(&i, tiny), map.rect_of(&i, a));
        assert!(map.rect_of(&i, a).is_some());
        assert_eq!(layout(&i, a, 200, 100, 1.0).rect_of(&i, far), None);
    }

    #[test]
    fn deep_paths_do_not_overflow() {
        let mut b = IndexBuilder::new(PathBuf::from("X"));
        let mut at = ROOT;
        for _ in 0..20_000 {
            at = b.add(at, "d".as_ref(), folder());
        }
        let leaf = b.add(at, "f".as_ref(), file(100));
        let i = b.finish();
        std::thread::scope(|s| {
            std::thread::Builder::new()
                .stack_size(64 * 1024)
                .spawn_scoped(s, || {
                    let map = layout(&i, ROOT, 3840, 2000, 1.0);
                    assert!(!map.tiles.is_empty());
                    assert!(map.rect_of(&i, leaf).is_some());
                })
                .unwrap();
        });
    }

    #[test]
    fn huge_folder_is_bounded() {
        // Equal children, and a long tail behind a few big ones.
        let mut sizes = vec![4096; 500_000];
        let (i, _) = flat(&sizes);
        sizes[..10].fill(100_000_000);
        let (tail, _) = flat(&sizes);
        for i in [i, tail] {
            let start = Instant::now();
            let map = layout(&i, ROOT, 1200, 700, 1.0);
            draw(&map, &i, &[[1, 2, 3]; COLOR_SLOTS], None);
            assert!(start.elapsed().as_millis() < 500);
            assert!(!map.tiles.is_empty() && map.tiles.len() <= 140_000);
        }
    }

    #[test]
    fn absurd_sizes_stay_inside() {
        let (i, _) = flat(&[u64::MAX, u64::MAX, u64::MAX / 2]);
        for t in layout(&i, ROOT, 100, 60, 1.0).tiles {
            assert!(t.rect.x + t.rect.w <= 100.0 && t.rect.y + t.rect.h <= 60.0);
        }
    }

    #[test]
    fn draw_has_exact_length_and_color() {
        let (i, _) = flat(&[5]);
        let map = layout(&i, ROOT, 64, 40, 1.0);
        let mut colors = [[0, 0, 0]; COLOR_SLOTS];
        let want = [124, 134, 201];
        colors[i.color_slot(i.children(ROOT)[0])] = want;
        let pixels = draw(&map, &i, &colors, None);
        assert_eq!(pixels.len(), 64 * 40 * 4);
        let center = &pixels[(20 * 64 + 32) * 4..][..4];
        for (&got, want) in center.iter().zip(want) {
            assert!((f32::from(got) / f32::from(want) - 1.0).abs() < 0.08);
        }
        assert_eq!(center[3], 255);
        // The corner is rounded away.
        assert!(pixels[3] < 128);
        let ext = i.ext(i.children(ROOT)[0]);
        assert_eq!(draw(&map, &i, &colors, Some(Highlight::Type(ext)))[(20 * 64 + 32) * 4 + 3], 255);
        assert_eq!(draw(&map, &i, &colors, Some(Highlight::Type(ext + 1)))[(20 * 64 + 32) * 4 + 3], 64);
        let kind = KINDS[i.color_slot(i.children(ROOT)[0])];
        assert_eq!(draw(&map, &i, &colors, Some(Highlight::Kind(kind)))[(20 * 64 + 32) * 4 + 3], 255);
    }

    const COLORS: [[u8; 3]; COLOR_SLOTS] = [
        [0x7C, 0x86, 0xC9],
        [0x6F, 0xA3, 0xA0],
        [0xC0, 0x8F, 0x72],
        [0xB2, 0x7A, 0x97],
        [0x8F, 0xA8, 0x6B],
        [0xC2, 0xA4, 0x5A],
        [0x6C, 0x9B, 0xC4],
        [0xA9, 0x8B, 0xC9],
        [0xC9, 0x7F, 0x7F],
        [0x5F, 0xA8, 0x8A],
    ];

    #[test]
    #[ignore = "writes a picture to look at"]
    fn render_preview() {
        let i = generated(60_000);
        let video = i.types().iter().position(|t| t.name == "mp4").unwrap() as u16;
        let video = Highlight::Type(video);
        for (name, scale, ext) in
            [("loft-map.ppm", 1.0, None), ("loft-map-highlight.ppm", 1.5, Some(video))]
        {
            let map = layout(&i, ROOT, 1200, 700, scale);
            let path = std::env::temp_dir().join(name);
            let mut out = std::io::BufWriter::new(std::fs::File::create(&path).unwrap());
            write!(out, "P6\n1200 700\n255\n").unwrap();
            for p in draw(&map, &i, &COLORS, ext).chunks_exact(4) {
                let over = |c: u8, back: u32| {
                    ((u32::from(c) * u32::from(p[3]) + back * (255 - u32::from(p[3]))) / 255) as u8
                };
                out.write_all(&[over(p[0], 0x23), over(p[1], 0x24), over(p[2], 0x27)]).unwrap();
            }
            println!("{} tiles, {} frames: {}", map.tiles.len(), map.folders.len(), path.display());
        }
    }

    #[test]
    #[ignore = "timing"]
    fn time_a_million_files() {
        let i = generated(1_000_000);
        println!("{} files", i.files(ROOT));
        for (width, height, scale) in [(1200, 700, 1.0), (3840, 2000, 2.0), (3840, 2000, 1.0)] {
            let (mut plan, mut paint) = (f64::MAX, f64::MAX);
            let mut tiles = 0;
            for _ in 0..5 {
                let start = Instant::now();
                let map = layout(&i, ROOT, width, height, scale);
                let laid = Instant::now();
                let pixels = draw(&map, &i, &COLORS, None);
                plan = plan.min((laid - start).as_secs_f64() * 1000.0);
                paint = paint.min(laid.elapsed().as_secs_f64() * 1000.0);
                tiles = map.tiles.len();
                assert!(!pixels.is_empty());
            }
            println!("{width}x{height} x{scale}: layout {plan:.2} ms, draw {paint:.2} ms, {tiles} tiles");
        }
    }
}
