//! The map: what it shows, where its tiles are, and drawing it on a worker.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use loft_core::index::{Index, NodeId, ROOT, flags};
use loft_core::kinds::{KINDS, Kind};
use loft_core::treemap::{self, Highlight, Layout, Rect};
use slint::{Color, ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel};

use crate::state::{State, View, ui, with};
use crate::{App, Area, Crumb, Label, format, tree_model};

pub const RESIZE_PAUSE: Duration = Duration::from_millis(80);

/// The color of an `Index::color_slot`.
pub fn slot_color(slot: usize) -> Color {
    let [r, g, b] = KINDS[slot % KINDS.len()].color();
    Color::from_rgb_u8(r, g, b)
}

/// What one picture of the map was made from.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Want {
    pub epoch: u64,
    pub root: NodeId,
    pub width: u32,
    pub height: u32,
    pub scale: f32,
    pub highlight: Option<Highlight>,
}

pub struct Picture {
    pub want: Want,
    pub layout: Layout,
    pub pixels: SharedPixelBuffer<Rgba8Pixel>,
    pub labels: Vec<Label>,
}

pub fn paint(index: &Index, want: Want) -> Picture {
    let layout = treemap::layout(index, want.root, want.width, want.height, want.scale);
    let raw = treemap::draw(&layout, index, &KINDS.map(Kind::color), want.highlight);
    let pixels = SharedPixelBuffer::clone_from_slice(&raw, want.width.max(1), want.height.max(1));
    let labels = labels(index, &layout, want.scale, want.highlight);
    Picture { want, layout, pixels, labels }
}

pub fn area(rect: Rect, scale: f32) -> Area {
    Area { x: rect.x / scale, y: rect.y / scale, w: rect.w / scale, h: rect.h / scale }
}

/// Names on the biggest tiles that have room for one.
fn labels(index: &Index, layout: &Layout, scale: f32, highlight: Option<Highlight>) -> Vec<Label> {
    let folders: HashSet<NodeId> = layout.folders.iter().map(|t| t.node).collect();
    let mut fit: Vec<_> = layout
        .tiles
        .iter()
        // A tile of a folder that also has a frame stands for its many small entries.
        .filter(|t| t.rect.w >= 90.0 * scale && t.rect.h >= 30.0 * scale && !folders.contains(&t.node))
        .collect();
    fit.sort_by(|a, b| (b.rect.w * b.rect.h).total_cmp(&(a.rect.w * a.rect.h)));
    fit.iter()
        .take(150)
        .map(|t| {
            let a = area(t.rect, scale);
            Label {
                x: a.x,
                y: a.y,
                w: a.w,
                h: a.h,
                name: index.name(t.node).into(),
                size: format::size(index.weight(t.node)).into(),
                dim: highlight.is_some_and(|h| !h.holds(index, t.node)),
            }
        })
        .collect()
}

/// "1.20 GB, MP4 file" or "1.20 GB, 312 items".
pub fn describe(index: &Index, id: NodeId) -> String {
    let what = if index.has(id, flags::SYNTHETIC) {
        String::new()
    } else if index.has(id, flags::LINK) {
        "link".into()
    } else if index.has(id, flags::DENIED) {
        "no access".into()
    } else if index.is_folder(id) {
        format::plural(u64::from(index.files(id)) + u64::from(index.folders(id)), "item")
    } else {
        match index.types().get(usize::from(index.ext(id))) {
            Some(kind) if !kind.name.is_empty() => format!("{} file", kind.name.to_uppercase()),
            _ => "file".into(),
        }
    };
    let mut text = format::size(index.weight(id));
    if !what.is_empty() {
        text += &format!(", {what}");
    }
    if index.has(id, flags::CLOUD) {
        text += ", in the cloud";
    } else if index.has(id, flags::HARD_LINK) {
        text += ", counted under another name";
    }
    text
}

/// Which way the picture moves when the shown folder changes: the zoom rectangle and whether it goes in.
pub fn zoom(index: &Index, old: &Picture, new: &Picture) -> Option<(Area, bool)> {
    let (from, to) = (old.want.root, new.want.root);
    if from == to || (old.want.width, old.want.height) != (new.want.width, new.want.height) {
        return None;
    }
    let (rect, inward) = if index.is_inside(to, from) {
        (old.layout.rect_of(index, to)?, true)
    } else if index.is_inside(from, to) {
        (new.layout.rect_of(index, from)?, false)
    } else {
        return None;
    };
    Some((area(rect, new.want.scale), inward))
}

/// The folder chain from the top of the scan down to `id`.
pub fn chain(index: &Index, id: NodeId) -> Vec<NodeId> {
    let mut chain = vec![id];
    let mut at = id;
    while at != ROOT {
        at = index.parent(at);
        chain.push(at);
    }
    chain.reverse();
    chain
}

#[derive(Default)]
pub struct MapState {
    /// Logical size of the view.
    pub size: (f32, f32),
    pub root: NodeId,
    pub shown: Option<Arc<Picture>>,
    pub image: Image,
    pub turn: i32,
    pub busy: bool,
    pub last_paint: Option<Instant>,
    pub hover: Option<NodeId>,
}

impl MapState {
    pub fn want(&self, epoch: u64, scale: f32, highlight: Option<Highlight>) -> Want {
        let px = |v: f32| (v * scale).round().clamp(0.0, 16384.0) as u32;
        Want { epoch, root: self.root, width: px(self.size.0), height: px(self.size.1), scale, highlight }
    }
}

impl State {
    fn scale(&self) -> f32 {
        self.win.window().scale_factor()
    }

    /// Draws the map again on a worker when what should be on it has changed.
    pub fn paint_map(&mut self) {
        let Some(index) = self.index.clone() else { return };
        if self.view() != View::Map || self.map.busy || self.scan.is_some() {
            return;
        }
        let want = self.map.want(self.epoch, self.scale(), self.highlight());
        if want.width == 0 || want.height == 0 {
            return;
        }
        if self.map.shown.as_ref().is_some_and(|p| p.want == want) {
            self.outline();
            return;
        }
        self.map.busy = true;
        self.map.last_paint = Some(Instant::now());
        std::thread::spawn(move || {
            let picture = paint(&index, want);
            drop(index);
            ui(move |s| s.painted(picture));
        });
    }

    fn painted(&mut self, picture: Picture) {
        self.map.busy = false;
        let Some(index) = self.index.clone() else { return };
        if picture.want.epoch != self.epoch {
            return self.paint_map();
        }
        let moved = self.map.shown.as_ref().filter(|old| old.want.epoch == self.epoch);
        let moved = moved.and_then(|old| zoom(&index, old, &picture));
        let image = Image::from_rgba8(picture.pixels.clone());
        let app = self.win.global::<App>();
        if let Some((from, inward)) = moved {
            self.map.turn += 1;
            app.set_map_previous(self.map.image.clone());
            app.set_map_from(from);
            app.set_map_inward(inward);
            // The old picture is only needed while it moves away.
            let turn = self.map.turn;
            slint::Timer::single_shot(Duration::from_millis(500), move || {
                with(|s| {
                    if s.map.turn == turn {
                        s.app().set_map_previous(Image::default());
                    }
                });
            });
        }
        app.set_map_image(image.clone());
        app.set_map_labels(ModelRc::new(VecModel::from(picture.labels.clone())));
        app.set_map_turn(self.map.turn);
        self.map.image = image;
        self.map.shown = Some(Arc::new(picture));
        self.map_left();
        self.outline();
        self.paint_map();
    }

    /// Forgets the picture of an earlier scan.
    pub fn clear_map(&mut self) {
        self.map.root = ROOT;
        self.map.shown = None;
        self.map.image = Image::default();
        let app = self.win.global::<App>();
        app.set_map_image(Image::default());
        app.set_map_previous(Image::default());
        app.set_map_labels(Default::default());
        app.set_map_selected(Area::default());
        self.map_left();
    }

    /// While the border is dragged the old picture is stretched, and redrawn now and then.
    pub fn map_resized(&mut self, width: f32, height: f32) {
        self.map.size = (width, height);
        let since = self.map.last_paint.map_or(RESIZE_PAUSE, |t| t.elapsed());
        if since >= RESIZE_PAUSE {
            self.paint_map();
        } else {
            self.resize_timer.start(slint::TimerMode::SingleShot, RESIZE_PAUSE - since, || {
                with(|s| s.paint_map());
            });
        }
    }

    fn under(&self, x: f32, y: f32) -> Option<(NodeId, Rect)> {
        let picture = self.map.shown.as_ref().filter(|p| p.want.epoch == self.epoch)?;
        let scale = picture.want.scale;
        picture.layout.hit(x * scale, y * scale).filter(|&(node, _)| node != picture.want.root)
    }

    pub fn map_moved(&mut self, x: f32, y: f32) {
        let Some((node, rect)) = self.under(x, y) else { return self.map_left() };
        let (Some(index), Some(picture)) = (&self.index, &self.map.shown) else { return };
        let app = self.win.global::<App>();
        // A folder has its frame and a block for its small entries, so the rectangle can change alone.
        app.set_map_hover(area(rect, picture.want.scale));
        if self.map.hover != Some(node) {
            app.set_map_hover_name(index.name(node).into());
            app.set_map_hover_size(describe(index, node).into());
            self.map.hover = Some(node);
        }
    }

    pub fn map_left(&mut self) {
        self.map.hover = None;
        let app = self.win.global::<App>();
        app.set_map_hover(Area::default());
        app.set_map_hover_name(Default::default());
    }

    pub fn map_clicked(&mut self, x: f32, y: f32) {
        match self.under(x, y) {
            Some((node, _)) => self.selection_edit(|s| s.only(node)),
            None => self.selection_edit(|s| s.clear()),
        }
    }

    pub fn map_zoomed(&mut self, x: f32, y: f32) {
        let (Some((node, _)), Some(index)) = (self.under(x, y), &self.index) else { return };
        let target = if tree_model::can_open(index, node) { node } else { index.parent(node) };
        self.zoom_to(target);
    }

    pub fn zoom_to(&mut self, folder: NodeId) {
        if folder != self.map.root {
            self.map.root = folder;
            if let Some(index) = self.index.clone() {
                // Nothing may stay chosen out of sight.
                self.selection_edit(|s| s.forget(|id| id == folder || !index.is_inside(id, folder)));
            }
            self.map_left();
            self.crumbs();
            self.rebuild_tree(false);
            let app = self.app();
            app.set_rows_turn(app.get_rows_turn() + 1);
            self.paint_map();
        }
    }

    pub fn go_up(&mut self) {
        if let Some(index) = &self.index {
            let up = index.parent(self.map.root);
            self.zoom_to(up);
        }
    }

    pub fn crumbs(&mut self) {
        let Some(index) = &self.index else { return };
        let name = self.scan_name.clone();
        let crumbs: Vec<Crumb> = chain(index, self.map.root)
            .into_iter()
            .map(|id| Crumb {
                id: id as i32,
                name: if id == ROOT { name.as_str().into() } else { index.name(id).into() },
            })
            .collect();
        self.app().set_crumbs(ModelRc::new(VecModel::from(crumbs)));
        self.totals();
        self.update_shelf();
    }

    /// The outline around the selected entry.
    pub fn outline(&mut self) {
        let selection = self.selection.borrow();
        let found = (|| {
            let (index, picture) = (self.index.as_ref()?, self.map.shown.as_ref()?);
            let &id = selection.set.iter().next().filter(|_| selection.set.len() == 1)?;
            if id == picture.want.root || picture.want.epoch != self.epoch {
                return None;
            }
            let rect = picture.layout.rect_of(index, id)?;
            // Too small to have a tile: outlining the whole map would say nothing.
            let whole = rect.w >= picture.want.width as f32 && rect.h >= picture.want.height as f32;
            (!whole).then(|| area(rect, picture.want.scale))
        })();
        self.app().set_map_selected(found.unwrap_or_default());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree_model::tests::sample;

    fn picture(index: &Index, root: NodeId) -> Picture {
        paint(index, Want { epoch: 0, root, width: 800, height: 400, scale: 2.0, highlight: None })
    }

    #[test]
    fn hits_labels_and_zoom() {
        let (index, [b, _, y, a, _]) = sample();
        let whole = picture(&index, ROOT);
        let (node, rect) = whole.layout.hit(1.0, 100.0).unwrap();
        assert!(node == y || node == b, "{node}");
        assert!(area(rect, 2.0).w * 2.0 == rect.w);
        assert_eq!(whole.layout.hit(900.0, 900.0), None);
        assert!(whole.labels.iter().all(|l| l.w >= 90.0 && l.h >= 30.0));
        assert!(whole.labels.iter().any(|l| l.name == "y"));

        let inside = picture(&index, b);
        let (from, inward) = zoom(&index, &whole, &inside).unwrap();
        assert!(inward && from.w > 0.0 && from.w < 400.0);
        let (back, inward) = zoom(&index, &inside, &whole).unwrap();
        assert!(!inward && back.w == from.w);
        assert!(zoom(&index, &whole, &whole).is_none());
        assert_eq!(chain(&index, a), [ROOT, a]);
        assert_eq!(chain(&index, ROOT), [ROOT]);
    }

    #[test]
    fn descriptions() {
        let (index, [b, _, _, a, _]) = sample();
        assert_eq!(describe(&index, a), "50 bytes, TXT file");
        assert_eq!(describe(&index, b), "400 bytes, 2 items");
    }
}
