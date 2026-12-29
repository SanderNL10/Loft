//! The folder tree as a flat list of visible rows. Rows are built only when the list asks for them.

use std::any::Any;
use std::borrow::Cow;
use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

use loft_core::index::{Index, NodeId, ROOT, flags};
use loft_core::kinds::Kind;
use slint::{Model, ModelNotify, ModelRc, ModelTracker, SharedString, VecModel};

use crate::actions::Selection;
use crate::map::slot_color;
use crate::{Part, Row, SortBy, format, icons, shelf};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Order {
    pub by: SortBy,
    pub up: bool,
}

impl Default for Order {
    fn default() -> Self {
        Self { by: SortBy::Size, up: false }
    }
}

impl Order {
    /// A click on a column header. Names start at A, everything else at the biggest.
    pub fn click(self, by: SortBy) -> Self {
        Self { by, up: if self.by == by { !self.up } else { by == SortBy::Name } }
    }

    /// Whether children must be sorted again instead of read as they are.
    fn needs_sort(self) -> bool {
        !matches!(self.by, SortBy::Size | SortBy::Share)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Item {
    pub id: NodeId,
    pub depth: u16,
}

pub fn can_open(index: &Index, id: NodeId) -> bool {
    index.is_folder(id) && !index.has(id, flags::LINK | flags::DENIED) && !index.children(id).is_empty()
}

fn items_of(index: &Index, id: NodeId) -> u64 {
    u64::from(index.files(id)) + u64::from(index.folders(id))
}

pub fn sorted_children(index: &Index, folder: NodeId, order: Order) -> Cow<'_, [NodeId]> {
    let children = index.children(folder);
    if !order.needs_sort() {
        // Already largest first, and within one folder share follows size.
        return if order.up { children.iter().rev().copied().collect() } else { Cow::Borrowed(children) };
    }
    let mut sorted = children.to_vec();
    sort_ids(index, &mut sorted, order);
    Cow::Owned(sorted)
}

pub fn sort_ids(index: &Index, ids: &mut [NodeId], order: Order) {
    let way = |o: Ordering| if order.up { o } else { o.reverse() };
    match order.by {
        SortBy::Name => {
            ids.sort_by_cached_key(|&id| (index.name(id).to_lowercase(), id));
            if !order.up {
                ids.reverse();
            }
        }
        SortBy::Items => ids.sort_by(|&a, &b| way(items_of(index, a).cmp(&items_of(index, b))).then(a.cmp(&b))),
        SortBy::Modified => ids.sort_by(|&a, &b| way(index.modified(a).cmp(&index.modified(b))).then(a.cmp(&b))),
        SortBy::Size | SortBy::Share => ids.sort_by(|&a, &b| way(index.weight(a).cmp(&index.weight(b))).then(a.cmp(&b))),
    }
}

/// The visible rows below `folder`, without the folder itself.
pub fn flatten(index: &Index, folder: NodeId, depth: u16, open: &HashSet<NodeId>, order: Order) -> Vec<Item> {
    // A stack and not recursion, because paths can be hundreds of folders deep.
    let push = |stack: &mut Vec<Item>, folder, depth| {
        stack.extend(sorted_children(index, folder, order).iter().rev().map(|&id| Item { id, depth }));
    };
    let mut out = Vec::new();
    let mut stack = Vec::new();
    push(&mut stack, folder, depth);
    while let Some(item) = stack.pop() {
        out.push(item);
        if open.contains(&item.id) && can_open(index, item.id) {
            push(&mut stack, item.id, item.depth.saturating_add(1));
        }
    }
    out
}

/// How many entries `flatten` would have to sort, to decide whether it belongs on a worker.
pub fn sort_cost(index: &Index, folder: NodeId, open: &HashSet<NodeId>, order: Order) -> usize {
    if !order.needs_sort() {
        return 0;
    }
    let mut cost = index.children(folder).len();
    for &id in open {
        if id != folder && can_open(index, id) && index.is_inside(id, folder) {
            cost += index.children(id).len();
        }
    }
    cost
}

/// The smallest single cut that turns `old` into `new`: start, rows to remove, rows to add.
pub fn splice<T: PartialEq>(old: &[T], new: &[T]) -> (usize, usize, usize) {
    let start = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let end = old[start..].iter().rev().zip(new[start..].iter().rev()).take_while(|(a, b)| a == b).count();
    (start, old.len() - start - end, new.len() - start - end)
}

#[derive(Default)]
struct Data {
    index: Option<Arc<Index>>,
    items: Vec<Item>,
    open: HashSet<NodeId>,
    order: Order,
    /// First-level folders of a running scan, shown instead of `items`.
    preview: Option<(Vec<(SharedString, u64)>, u64)>,
}

pub struct TreeModel {
    data: RefCell<Data>,
    selection: Rc<RefCell<Selection>>,
    notify: ModelNotify,
}

impl TreeModel {
    pub fn new(selection: Rc<RefCell<Selection>>) -> Self {
        Self { data: RefCell::default(), selection, notify: ModelNotify::default() }
    }

    /// Shows the live folders of a running scan, changing rows in place so nothing flickers.
    pub fn preview(&self, top: &[(String, u64)], total: u64) {
        let (old, new) = {
            let mut data = self.data.borrow_mut();
            let old = data.preview.as_ref().map(|p| p.0.len());
            data.preview = Some((top.iter().map(|(n, s)| (n.as_str().into(), *s)).collect(), total));
            (old, top.len())
        };
        let Some(old) = old else {
            self.notify.reset();
            return;
        };
        for row in 0..old.min(new) {
            self.notify.row_changed(row);
        }
        if new > old {
            self.notify.row_added(old, new - old);
        } else if old > new {
            self.notify.row_removed(new, old - new);
        }
    }

    /// Back to the rows that were there before a scan that did not finish.
    pub fn end_preview(&self) {
        self.data.borrow_mut().preview = None;
        self.notify.reset();
    }

    /// Replaces everything, for a new scan or none.
    pub fn set_index(&self, index: Option<Arc<Index>>) {
        {
            let mut data = self.data.borrow_mut();
            data.preview = None;
            data.open.clear();
            data.items = index.as_ref().map_or_else(Vec::new, |i| flatten(i, ROOT, 0, &HashSet::new(), data.order));
            data.index = index;
        }
        self.notify.reset();
    }

    /// Lets go of the index so it can be changed. Put it back with `replace` before the list draws.
    pub fn release(&self) {
        self.data.borrow_mut().index = None;
    }

    pub fn put_back(&self, index: Arc<Index>) {
        self.data.borrow_mut().index = Some(index);
    }

    /// Takes new rows for the same scan, keeping the scroll position.
    pub fn replace(&self, items: Vec<Item>) {
        let (start, removed, added) = {
            let mut data = self.data.borrow_mut();
            let cut = splice(&data.items, &items);
            data.items = items;
            cut
        };
        if removed > 0 {
            self.notify.row_removed(start, removed);
        }
        if added > 0 {
            self.notify.row_added(start, added);
        }
        self.refresh_all();
    }

    /// Sizes and shares changed, the rows did not.
    pub fn refresh_all(&self) {
        for row in 0..self.row_count() {
            self.notify.row_changed(row);
        }
    }

    pub fn refresh(&self, ids: &HashSet<NodeId>) {
        let rows: Vec<usize> = {
            let data = self.data.borrow();
            data.items.iter().enumerate().filter(|(_, i)| ids.contains(&i.id)).map(|(row, _)| row).collect()
        };
        for row in rows {
            self.notify.row_changed(row);
        }
    }

    pub fn index(&self) -> Option<Arc<Index>> {
        self.data.borrow().index.clone()
    }

    pub fn open_set(&self) -> HashSet<NodeId> {
        self.data.borrow().open.clone()
    }

    pub fn order(&self) -> Order {
        self.data.borrow().order
    }

    pub fn set_order(&self, order: Order) {
        self.data.borrow_mut().order = order;
    }

    pub fn len(&self) -> usize {
        self.data.borrow().items.len()
    }

    pub fn ids(&self) -> Vec<NodeId> {
        self.data.borrow().items.iter().map(|i| i.id).collect()
    }

    pub fn item(&self, row: usize) -> Option<Item> {
        self.data.borrow().items.get(row).copied()
    }

    pub fn position(&self, id: NodeId) -> Option<usize> {
        self.data.borrow().items.iter().position(|i| i.id == id)
    }

    pub fn is_open(&self, id: NodeId) -> bool {
        self.data.borrow().open.contains(&id)
    }

    /// Records folders as open without rebuilding the rows.
    pub fn mark_open(&self, ids: impl IntoIterator<Item = NodeId>) {
        self.data.borrow_mut().open.extend(ids);
    }

    /// Closes the folder at `row`.
    pub fn close(&self, row: usize) {
        let removed = {
            let mut data = self.data.borrow_mut();
            let Some(&Item { id, depth }) = data.items.get(row) else { return };
            data.open.remove(&id);
            let inside = data.items[row + 1..].iter().take_while(|i| i.depth > depth).count();
            data.items.drain(row + 1..row + 1 + inside);
            inside
        };
        if removed > 0 {
            self.notify.row_removed(row + 1, removed);
        }
        self.notify.row_changed(row);
    }

    /// Puts the already computed rows of an opened folder below it.
    pub fn insert(&self, id: NodeId, below: Vec<Item>) {
        let (row, added) = {
            let mut data = self.data.borrow_mut();
            let Some(row) = data.items.iter().position(|i| i.id == id && data.open.contains(&id)) else { return };
            // Opened twice before the first answer arrived.
            if data.items.get(row + 1).is_some_and(|next| next.depth > data.items[row].depth) {
                return;
            }
            let added = below.len();
            data.items.splice(row + 1..row + 1, below);
            (row, added)
        };
        if added > 0 {
            self.notify.row_added(row + 1, added);
        }
        self.notify.row_changed(row);
    }
}

impl Model for TreeModel {
    type Data = Row;

    fn row_count(&self) -> usize {
        let data = self.data.borrow();
        data.preview.as_ref().map_or(data.items.len(), |p| p.0.len())
    }

    fn row_data(&self, row: usize) -> Option<Row> {
        let data = self.data.borrow();
        if let Some((top, total)) = &data.preview {
            let (name, bytes) = top.get(row)?;
            let share = if *total > 0 { (*bytes as f32 / *total as f32).min(1.0) } else { 0.0 };
            return Some(Row {
                id: -1,
                name: name.clone(),
                folder: true,
                share,
                share_text: format::percent(share).into(),
                size: format::size(*bytes).into(),
                icon: icons::folder(name),
                mix: ModelRc::new(VecModel::from(vec![Part { x: 0.0, w: 1.0, color: slot_color(Kind::System as usize) }])),
                ..Row::default()
            });
        }
        let index = data.index.as_ref()?;
        let &Item { id, depth } = data.items.get(row)?;
        let weight = index.weight(id);
        let parent = index.weight(index.parent(id));
        let share = if parent > 0 { (weight as f64 / parent as f64).min(1.0) as f32 } else { 0.0 };
        let folder = index.is_folder(id);
        let note = if index.has(id, flags::LINK) {
            "Link"
        } else if index.has(id, flags::DENIED) {
            "No access"
        } else if index.has(id, flags::CLOUD) {
            "Cloud"
        } else if index.has(id, flags::HARD_LINK) {
            "Same file"
        } else {
            ""
        };
        let can_open = can_open(index, id);
        Some(Row {
            id: id as i32,
            depth: i32::from(depth),
            name: index.name(id).into(),
            folder,
            open: can_open && data.open.contains(&id),
            can_open,
            share,
            share_text: format::percent(share).into(),
            size: format::size(weight).into(),
            items: if folder && !index.has(id, flags::LINK | flags::DENIED) {
                format::count(items_of(index, id)).into()
            } else {
                SharedString::default()
            },
            modified: format::date(index.modified(id)).into(),
            note: note.into(),
            icon: icons::of(index, id, can_open && data.open.contains(&id)),
            mix: ModelRc::new(VecModel::from(shelf::parts(index, id))),
            selected: self.selection.borrow().set.contains(&id),
        })
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.notify
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use loft_core::index::{IndexBuilder, Meta};

    /// Root with "b" (folder: "y" 300, "x" 100), "A.txt" 50 and "empty".
    pub(crate) fn sample() -> (Index, [NodeId; 5]) {
        let file = |size, modified| Meta { size, on_disk: size, modified, flags: 0 };
        let folder = Meta { flags: flags::FOLDER, ..Meta::default() };
        let mut builder = IndexBuilder::new(r"C:\t".into());
        let b = builder.add(ROOT, "b".as_ref(), folder);
        let x = builder.add(b, "x".as_ref(), file(100, 2));
        let y = builder.add(b, "y".as_ref(), file(300, 1));
        let a = builder.add(ROOT, "A.txt".as_ref(), file(50, 3));
        let e = builder.add(ROOT, "empty".as_ref(), folder);
        (builder.finish(), [b, x, y, a, e])
    }

    fn ids(items: &[Item]) -> Vec<(NodeId, u16)> {
        items.iter().map(|i| (i.id, i.depth)).collect()
    }

    #[test]
    fn flattens_only_open_folders() {
        let (index, [b, x, y, a, e]) = sample();
        let closed = flatten(&index, ROOT, 0, &HashSet::new(), Order::default());
        assert_eq!(ids(&closed), [(b, 0), (a, 0), (e, 0)]);
        let open = flatten(&index, ROOT, 0, &HashSet::from([b, e]), Order::default());
        assert_eq!(ids(&open), [(b, 0), (y, 1), (x, 1), (a, 0), (e, 0)]);
        assert!(can_open(&index, b) && !can_open(&index, e) && !can_open(&index, a));
    }

    #[test]
    fn sorts_every_column() {
        let (index, [b, x, y, a, e]) = sample();
        let by = |by, up| sorted_children(&index, ROOT, Order { by, up }).into_owned();
        assert_eq!(by(SortBy::Size, false), [b, a, e]);
        assert_eq!(by(SortBy::Share, true), [e, a, b]);
        assert_eq!(by(SortBy::Name, true), [a, b, e]);
        assert_eq!(by(SortBy::Name, false), [e, b, a]);
        assert_eq!(by(SortBy::Items, false), [b, a, e]);
        assert_eq!(sorted_children(&index, b, Order { by: SortBy::Modified, up: true }).into_owned(), [y, x]);
    }

    #[test]
    fn header_clicks() {
        let order = Order::default().click(SortBy::Name);
        assert_eq!(order, Order { by: SortBy::Name, up: true });
        assert_eq!(order.click(SortBy::Name), Order { by: SortBy::Name, up: false });
        assert_eq!(order.click(SortBy::Items), Order { by: SortBy::Items, up: false });
    }

    #[test]
    fn splice_finds_the_cut() {
        assert_eq!(splice(&[1, 2, 3, 4], &[1, 4]), (1, 2, 0));
        assert_eq!(splice(&[1, 4], &[1, 2, 3, 4]), (1, 0, 2));
        assert_eq!(splice(&[1, 2], &[1, 2]), (2, 0, 0));
        assert_eq!(splice(&[1, 2, 3], &[1, 3, 2]), (1, 2, 2));
        assert_eq!(splice::<u8>(&[], &[]), (0, 0, 0));
    }

    #[test]
    fn removal_drops_the_rows() {
        let (index, [b, x, y, a, e]) = sample();
        let model = TreeModel::new(Rc::default());
        let mut shared = Arc::new(index);
        model.set_index(Some(shared.clone()));
        model.mark_open([b]);
        model.replace(flatten(&shared, ROOT, 0, &model.open_set(), model.order()));
        model.release();
        Arc::make_mut(&mut shared).remove(y);
        model.put_back(shared.clone());
        model.replace(flatten(&shared, ROOT, 0, &model.open_set(), model.order()));
        assert_eq!(model.row_count(), 4);
        assert_eq!(model.position(y), None);
        assert_eq!(model.position(x), Some(1));
        assert_eq!((model.position(a), model.position(e)), (Some(2), Some(3)));
        assert_eq!(model.row_data(0).unwrap().size, "100 bytes");
    }

    #[test]
    fn open_and_close_move_rows() {
        let (index, [b, x, y, a, e]) = sample();
        let model = TreeModel::new(Rc::default());
        model.set_index(Some(Arc::new(index)));
        assert_eq!(model.row_count(), 3);
        model.mark_open([b]);
        let below = flatten(&model.index().unwrap(), b, 1, &model.open_set(), model.order());
        model.insert(b, below.clone());
        model.insert(b, below);
        assert_eq!(model.row_count(), 5);
        assert_eq!(model.position(x), Some(2));
        assert!(model.row_data(0).unwrap().open);
        assert_eq!(model.row_data(1).unwrap().share_text, "75.0%");
        model.close(0);
        assert_eq!((model.row_count(), model.position(y), model.position(a)), (3, None, Some(1)));
        assert_eq!(model.position(e), Some(2));
    }
}
