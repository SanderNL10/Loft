//! The shelf above the folder list: the shown folder as boxes, as wide as the space they take.

use loft_core::index::{Index, NodeId, flags};
use loft_core::kinds::Kind;
use slint::{Color, ComponentHandle, ModelRc, VecModel};

use crate::map::slot_color;
use crate::state::State;
use crate::{App, Part, ShelfBox, format, tree_model};

/// Boxes smaller than this share of the shelf go together in the last one.
const SMALLEST: f64 = 0.018;
const MOST: usize = 14;

#[derive(Default)]
pub struct Shelf {
    root: NodeId,
    boxes: Vec<ShelfBox>,
    turn: i32,
}

/// Turns sizes, largest first, into boxes. What does not fit becomes one box without an id.
fn arrange(sizes: impl Iterator<Item = (i32, String, u64, Color, bool)>, count: usize, total: u64) -> Vec<ShelfBox> {
    let mut out = Vec::new();
    let mut used = 0f64;
    if total == 0 {
        return out;
    }
    for (id, name, bytes, color, opens) in sizes.take(MOST) {
        let w = bytes as f64 / total as f64;
        if w < SMALLEST || used + w > 1.0 + 1e-6 {
            break;
        }
        out.push(ShelfBox {
            id,
            x: used as f32,
            w: w as f32,
            name: name.into(),
            size: format::size(bytes).into(),
            color,
            opens,
        });
        used += w;
    }
    let rest = 1.0 - used;
    if rest > 0.002 && count > out.len() {
        let left = count - out.len();
        out.push(ShelfBox {
            id: -1,
            x: used as f32,
            w: rest as f32,
            name: format!("{} smaller", format::count(left as u64)).into(),
            size: format::size((rest * total as f64) as u64).into(),
            color: Color::from_rgb_u8(0x5a, 0x5a, 0x5f),
            opens: false,
        });
    }
    out
}

pub fn boxes(index: &Index, root: NodeId) -> Vec<ShelfBox> {
    let children = index.children(root);
    let sizes = children.iter().map(|&id| {
        let color = if index.has(id, flags::SYNTHETIC) {
            slot_color(Kind::Other as usize)
        } else {
            slot_color(index.main_kind(id) as usize)
        };
        (id as i32, index.name(id), index.weight(id), color, tree_model::can_open(index, id))
    });
    arrange(sizes, children.len(), index.weight(root))
}

/// Where the new boxes start, in shares of the shelf, so that a box seems to open or close.
fn start(index: &Index, old: &Shelf, root: NodeId, new: &[ShelfBox]) -> Option<(f32, f32)> {
    let holds = |all: &[ShelfBox], id| {
        all.iter().find(|b| b.id >= 0 && index.is_inside(id, b.id as NodeId)).map(|b| (b.x, b.w))
    };
    if old.root == root {
        None
    } else if index.is_inside(root, old.root) {
        holds(&old.boxes, root)
    } else {
        holds(new, old.root).filter(|b| b.1 > 0.0).map(|(x, w)| (-x / w, 1.0 / w))
    }
}

/// What is inside an entry, as pieces of its bar. Slivers count as other.
pub fn parts(index: &Index, id: NodeId) -> Vec<Part> {
    let mix = index.mix(id);
    let total: u64 = mix.iter().fold(0, |sum, &n| sum.saturating_add(n));
    if total == 0 {
        return vec![Part { x: 0.0, w: 1.0, color: slot_color(Kind::Other as usize) }];
    }
    let mut big: Vec<(usize, f64)> = mix
        .iter()
        .enumerate()
        .map(|(slot, &n)| (slot, n as f64 / total as f64))
        .filter(|&(slot, share)| share >= 0.04 && slot != Kind::Other as usize)
        .collect();
    big.sort_by(|a, b| b.1.total_cmp(&a.1));
    let rest = 1.0 - big.iter().map(|b| b.1).sum::<f64>();
    if rest > 0.005 {
        big.push((Kind::Other as usize, rest));
    }
    let mut x = 0.0;
    big.into_iter()
        .map(|(slot, w)| {
            let part = Part { x: x as f32, w: w as f32, color: slot_color(slot) };
            x += w;
            part
        })
        .collect()
}

impl State {
    pub fn update_shelf(&mut self) {
        let Some(index) = &self.index else { return };
        let root = self.map.root;
        let boxes = boxes(index, root);
        let from = start(index, &self.shelf, root, &boxes);
        let app = self.win.global::<App>();
        app.set_shelf(ModelRc::new(VecModel::from(boxes.clone())));
        if let Some((x, w)) = from {
            self.shelf.turn += 1;
            app.set_shelf_from_x(x);
            app.set_shelf_from_w(w);
            app.set_shelf_turn(self.shelf.turn);
        }
        self.shelf.root = root;
        self.shelf.boxes = boxes;
    }

    /// The boxes of a scan that still runs. What they hold is not known yet, so they are all grey.
    pub fn preview_shelf(&mut self, top: &[(String, u64)]) {
        let total = top.iter().fold(0u64, |sum, t| sum.saturating_add(t.1));
        let grey = Color::from_rgb_u8(0xa8, 0xa8, 0xae);
        let sizes = top.iter().map(|(name, bytes)| (-1, name.clone(), *bytes, grey, false));
        self.app().set_shelf(ModelRc::new(VecModel::from(arrange(sizes, top.len(), total))));
        self.shelf = Shelf { turn: self.shelf.turn, ..Shelf::default() };
    }

    /// A click on a box: folders open up on the shelf and in the list, files are selected.
    pub fn open_box(&mut self, id: i32) {
        let (Ok(id), Some(index)) = (NodeId::try_from(id), self.index.clone()) else { return };
        if tree_model::can_open(&index, id) {
            self.selection_edit(|s| s.clear());
            self.zoom_to(id);
        } else {
            self.selection_edit(|s| s.only(id));
            self.reveal_selection();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree_model::tests::sample;
    use loft_core::index::ROOT;

    #[test]
    fn boxes_fill_the_shelf() {
        let (index, [b, ..]) = sample();
        for root in [ROOT, b] {
            let all = boxes(&index, root);
            let sum: f32 = all.iter().map(|b| b.w).sum();
            assert!((sum - 1.0).abs() < 0.01, "{sum}");
            assert!(all.windows(2).all(|w| (w[0].x + w[0].w - w[1].x).abs() < 1e-4));
        }
    }

    #[test]
    fn opening_and_closing_start_at_the_box() {
        let (index, [b, ..]) = sample();
        let top = Shelf { root: ROOT, boxes: boxes(&index, ROOT), turn: 0 };
        let inside = Shelf { root: b, boxes: boxes(&index, b), turn: 0 };
        let (x, w) = start(&index, &top, b, &inside.boxes).unwrap();
        assert!(x >= 0.0 && w > 0.0 && x + w <= 1.001);
        let (back_x, back_w) = start(&index, &inside, ROOT, &top.boxes).unwrap();
        assert!((back_w - 1.0 / w).abs() < 1e-3 && (back_x + x / w).abs() < 1e-3);
        assert!(start(&index, &top, ROOT, &top.boxes).is_none());
    }

    #[test]
    fn many_small_things_share_a_box() {
        let sizes = (0..100).map(|i| (i, i.to_string(), 1u64, Color::default(), false));
        let all = arrange(sizes, 100, 100);
        assert_eq!((all.len(), all[0].id, all[0].w), (1, -1, 1.0));
        assert!(arrange(std::iter::empty(), 0, 0).is_empty());
    }

    #[test]
    fn parts_fill_the_bar() {
        let (index, [b, _, _, a, _]) = sample();
        for id in [ROOT, a, b] {
            let sum: f32 = parts(&index, id).iter().map(|p| p.w).sum();
            assert!((sum - 1.0).abs() < 0.01);
        }
    }
}
