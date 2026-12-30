//! The flat lists: largest files, search results and duplicates.

use std::any::Any;
use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::{Arc, mpsc};

use loft_core::dupes::{self, DupeEvent, Group};
use loft_core::index::{Found, Index, NodeId, flags};
use loft_core::ops::{self, Removal};
use slint::{Model, ModelNotify, ModelTracker};

use crate::actions::{self, Selection};
use crate::state::{State, View, ui};
use crate::tree_model::{self, Order};
use slint::ComponentHandle;
use crate::{App, DupeRow, FileRow, Page, format, icons};

pub const LIST_LIMIT: usize = 1000;

#[derive(Default)]
struct Data {
    index: Option<Arc<Index>>,
    ids: Vec<NodeId>,
    order: Order,
}

pub struct FilesModel {
    data: RefCell<Data>,
    selection: Rc<RefCell<Selection>>,
    notify: ModelNotify,
}

impl FilesModel {
    pub fn new(selection: Rc<RefCell<Selection>>) -> Self {
        Self { data: RefCell::default(), selection, notify: ModelNotify::default() }
    }

    pub fn set(&self, index: Option<Arc<Index>>, ids: Vec<NodeId>) {
        let order = self.data.borrow().order;
        *self.data.borrow_mut() = Data { index, ids, order };
        self.sort(order);
    }

    pub fn order(&self) -> Order {
        self.data.borrow().order
    }

    pub fn sort(&self, order: Order) {
        {
            let mut data = self.data.borrow_mut();
            data.order = order;
            let Data { index, ids, .. } = &mut *data;
            if let Some(index) = index {
                tree_model::sort_ids(index, ids, order);
            }
        }
        self.notify.reset();
    }

    pub fn ids(&self) -> Vec<NodeId> {
        self.data.borrow().ids.clone()
    }

    pub fn release(&self) {
        self.data.borrow_mut().index = None;
    }

    pub fn id(&self, row: usize) -> Option<NodeId> {
        self.data.borrow().ids.get(row).copied()
    }

    pub fn len(&self) -> usize {
        self.data.borrow().ids.len()
    }

    pub fn position(&self, id: NodeId) -> Option<usize> {
        self.data.borrow().ids.iter().position(|&i| i == id)
    }

    pub fn refresh(&self, ids: &HashSet<NodeId>) {
        let rows: Vec<usize> = {
            let data = self.data.borrow();
            (0..data.ids.len()).filter(|&row| ids.contains(&data.ids[row])).collect()
        };
        for row in rows {
            self.notify.row_changed(row);
        }
    }
}

impl Model for FilesModel {
    type Data = FileRow;

    fn row_count(&self) -> usize {
        self.data.borrow().ids.len()
    }

    fn row_data(&self, row: usize) -> Option<FileRow> {
        let data = self.data.borrow();
        let index = data.index.as_ref()?;
        let &id = data.ids.get(row)?;
        let parent = index.path(index.parent(id)).unwrap_or_else(|| index.root_path().to_path_buf());
        Some(FileRow {
            id: id as i32,
            name: index.name(id).into(),
            place: parent.to_string_lossy().as_ref().into(),
            size: format::size(index.weight(id)).into(),
            modified: format::date(index.modified(id)).into(),
            icon: icons::of(index, id, false),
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

/// Duplicate groups and which copies are ticked. Every group keeps at least one that is not.
#[derive(Default)]
pub struct Dupes {
    pub groups: Vec<Group>,
    pub checked: HashSet<NodeId>,
}

impl Dupes {
    pub fn new(groups: Vec<Group>) -> Self {
        Self { groups, checked: HashSet::new() }
    }

    /// `Err` when this would tick the last copy.
    pub fn toggle(&mut self, id: NodeId) -> Result<(), &'static str> {
        if self.checked.remove(&id) {
            return Ok(());
        }
        let Some(group) = self.groups.iter().find(|g| g.files.contains(&id)) else { return Ok(()) };
        if group.files.iter().all(|&f| f == id || self.checked.contains(&f)) {
            return Err("Keep at least one copy");
        }
        self.checked.insert(id);
        Ok(())
    }

    /// Ticks everything but the oldest copy of each group, and what cannot go. Unknown dates count as newest.
    pub fn pick_extra(&mut self, modified: impl Fn(NodeId) -> i64, stays: impl Fn(NodeId) -> bool) {
        self.checked.clear();
        for group in &self.groups {
            let age = |id: &NodeId| match modified(*id) {
                m if m <= 0 => i64::MAX,
                m => m,
            };
            let Some(&keep) = group.files.iter().min_by_key(|id| age(id)) else { continue };
            self.checked.extend(group.files.iter().copied().filter(|&f| f != keep && !stays(f)));
        }
    }

    /// Takes removed files out, and groups that are no longer duplicates.
    pub fn forget(&mut self, gone: impl Fn(NodeId) -> bool) {
        for group in &mut self.groups {
            group.files.retain(|&f| !gone(f));
        }
        self.groups.retain(|g| g.files.len() > 1);
        let left: HashSet<NodeId> = self.groups.iter().flat_map(|g| g.files.iter().copied()).collect();
        self.checked.retain(|id| left.contains(id));
        for group in &self.groups {
            // The kept copy may be the one that went.
            if group.files.iter().all(|f| self.checked.contains(f)) {
                self.checked.remove(&group.files[0]);
            }
        }
    }

    pub fn summary(&self) -> String {
        let free = self.groups.iter().fold(0u64, |sum, g| {
            sum.saturating_add(g.size.saturating_mul(g.files.len().saturating_sub(1) as u64))
        });
        format!("{} can be freed in {}", format::size(free), format::plural(self.groups.len() as u64, "group"))
    }

    fn picked_size(&self) -> u64 {
        let ticked = |g: &Group| g.files.iter().filter(|f| self.checked.contains(f)).count() as u64;
        self.groups.iter().fold(0, |sum, g| sum.saturating_add(g.size.saturating_mul(ticked(g))))
    }

    /// For each group with ticked copies: one copy that stays, to check it is still there.
    pub fn kept(&self) -> Vec<NodeId> {
        self.groups
            .iter()
            .filter(|g| g.files.iter().any(|f| self.checked.contains(f)))
            .filter_map(|g| g.files.iter().copied().find(|f| !self.checked.contains(f)))
            .collect()
    }

    pub fn rows(&self, index: &Index) -> Vec<DupeRow> {
        let mut rows = Vec::new();
        for (group, g) in self.groups.iter().enumerate() {
            let group = group as i32;
            rows.push(DupeRow {
                header: true,
                group,
                id: -1,
                name: g.files.first().map_or_else(String::new, |&f| index.name(f)).into(),
                detail: format!("{} copies", format::count(g.files.len() as u64)).into(),
                size: format::size(g.size).into(),
                kind: g.files.first().map_or(0, |&f| index.color_slot(f)) as i32,
                checked: false,
            });
            rows.extend(g.files.iter().map(|&f| DupeRow {
                header: false,
                group,
                id: f as i32,
                name: index.path(f).map_or_else(|| index.name(f), |p| p.to_string_lossy().into_owned()).into(),
                detail: format::date(index.modified(f)).into(),
                size: Default::default(),
                kind: 0,
                checked: self.checked.contains(&f),
            }));
        }
        rows
    }
}

/// Whether the copy that stays is still the file the scan saw. Touches the disk.
pub fn still_there(index: &Index, id: NodeId) -> bool {
    !index.has(id, flags::REMOVED)
        && index.path(id).and_then(|p| actions::live_file(&p)).is_some_and(|live| {
            // With several names the scanned time may be old.
            live.size == index.size(id) && (live.links > 1 || live.modified == index.modified(id))
        })
}

/// How much the list stands for, next to its heading.
fn total_text(found: &Found, one: &str) -> String {
    let (shown, size) = (found.ids.len() as u64, format::size(found.size));
    let all = format::plural(found.count, one);
    match found.count {
        0 => String::new(),
        n if n > shown => format!("The largest {} of {all}, {size} in total", format::count(shown)),
        _ => format!("{all}, {size}"),
    }
}

impl State {
    /// Fills the flat list with search results or the largest files, unless it already has them.
    pub fn run_files(&mut self) {
        let Some(index) = self.index.clone() else { return };
        if self.view() != View::Files || self.scan.is_some() {
            return;
        }
        let query = self.app().get_query().to_string();
        let only = self.highlight();
        let key = (self.epoch, query.clone(), only);
        if self.files_key.as_ref() == Some(&key) {
            return;
        }
        self.cancel_files();
        self.files_key = Some(key);
        self.files_busy = true;
        self.app().set_files_busy(true);
        let (generation, cancel) = (self.files_gen, self.files_cancel.clone());
        std::thread::spawn(move || {
            let keep = |id| only.is_none_or(|h| !index.is_folder(id) && h.holds(&index, id));
            let found = if query.is_empty() {
                Some(index.largest_files(LIST_LIMIT, keep))
            } else {
                index.search(&query, LIST_LIMIT, keep, &cancel)
            };
            let Some(found) = found else { return };
            ui(move |s| {
                if generation != s.files_gen {
                    return;
                }
                s.files_busy = false;
                s.app().set_files_busy(false);
                let note = if query.is_empty() { "There are no files here." } else { "Try a name, an ending like .mp4, or a size like >100mb." };
                s.app().set_files_note(note.into());
                s.app().set_files_total(total_text(&found, if query.is_empty() { "file" } else { "result" }).into());
                s.files.set(Some(index), found.ids);
                s.app().set_files_turn(s.files_gen as i32);
                s.refresh_focus();
            });
        });
    }

    pub fn cancel_files(&mut self) {
        self.files_cancel.store(true, Ordering::Relaxed);
        self.files_cancel = Arc::default();
        self.files_gen += 1;
        self.files_busy = false;
        self.app().set_files_busy(false);
        self.files_key = None;
    }

    pub fn search(&mut self, text: &str) {
        let app = self.app();
        app.set_query(text.into());
        // These two have no list to show results in.
        if !text.is_empty() && matches!(app.get_page(), Page::Start | Page::Settings) {
            app.set_page(Page::Folders);
        }
        // What was picked may not be on screen any more.
        self.selection_edit(|s| s.clear());
        if self.view() == View::Files {
            self.run_files();
        } else {
            self.cancel_files();
        }
        self.refresh_focus();
    }

    pub fn find_dupes(&mut self) {
        let Some(index) = self.index.clone().filter(|_| self.scan.is_none()) else { return };
        let mut scan = dupes::start(index.clone(), 1 << 20);
        let events = std::mem::replace(&mut scan.events, mpsc::channel().1);
        self.reset_dupes();
        self.dupe_scan = Some(scan);
        let generation = self.dupe_gen;
        let app = self.win.global::<App>();
        app.set_dupe_state(1);
        app.set_dupe_progress(0.0);
        app.set_dupe_summary("Looking for files with the same size".into());
        std::thread::spawn(move || {
            for event in events {
                match event {
                    DupeEvent::Progress { done, total } => ui(move |s| {
                        if generation == s.dupe_gen && total > 0 {
                            let app = s.win.global::<App>();
                            app.set_dupe_progress(done as f32 / total as f32);
                            let text = format!("{} of {} compared", format::size(done), format::size(total));
                            app.set_dupe_summary(text.into());
                        }
                    }),
                    DupeEvent::Done(groups) => {
                        let found = Dupes::new(groups);
                        let rows = found.rows(&index);
                        ui(move |s| {
                            if generation != s.dupe_gen {
                                return;
                            }
                            s.dupe_scan = None;
                            s.dupes = found;
                            // Something may have been removed while it ran.
                            s.forget_dupes(rows);
                            s.app().set_dupe_state(2);
                        });
                        return;
                    }
                }
            }
        });
    }

    pub fn reset_dupes(&mut self) {
        self.dupe_scan = None;
        self.dupe_gen += 1;
        self.dupes = Dupes::default();
        self.dupe_rows.set_vec(Vec::new());
        let app = self.win.global::<App>();
        app.set_dupe_state(0);
        app.set_dupe_picked(Default::default());
    }

    /// Drops removed files from the duplicate list and shows `rows`, rebuilt if any went.
    pub fn forget_dupes(&mut self, mut rows: Vec<DupeRow>) {
        let Some(index) = self.index.clone() else { return };
        let files: usize = self.dupes.groups.iter().map(|g| g.files.len()).sum();
        self.dupes.forget(|id| index.has(id, flags::REMOVED));
        if files != self.dupes.groups.iter().map(|g| g.files.len()).sum::<usize>() {
            rows = self.dupes.rows(&index);
        }
        self.dupe_rows.set_vec(rows);
        self.dupe_texts();
    }

    pub fn dupes_after_removal(&mut self) {
        if self.app().get_dupe_state() == 2 {
            let Some(index) = self.index.clone() else { return };
            let files: usize = self.dupes.groups.iter().map(|g| g.files.len()).sum();
            self.dupes.forget(|id| index.has(id, flags::REMOVED));
            if files != self.dupes.groups.iter().map(|g| g.files.len()).sum::<usize>() {
                self.dupe_rows.set_vec(self.dupes.rows(&index));
                self.dupe_texts();
            }
        }
    }

    fn dupe_texts(&mut self) {
        let app = self.win.global::<App>();
        app.set_dupe_summary(self.dupes.summary().into());
        let picked = match self.dupes.checked.len() {
            0 => String::new(),
            n => format!("Move {} ({}) to Recycle Bin", format::count(n as u64), format::size(self.dupes.picked_size())),
        };
        app.set_dupe_picked(picked.into());
    }

    /// Changes only the rows whose tick changed, so the list stays where it is.
    fn sync_checks(&mut self) {
        for row in 0..self.dupe_rows.row_count() {
            let Some(mut entry) = self.dupe_rows.row_data(row) else { continue };
            let checked = !entry.header && self.dupes.checked.contains(&(entry.id as NodeId));
            if checked != entry.checked {
                entry.checked = checked;
                self.dupe_rows.set_row_data(row, entry);
            }
        }
        self.dupe_texts();
    }

    pub fn toggle_dupe(&mut self, id: i32) {
        let path = self.index.as_ref().and_then(|i| i.path(id as NodeId));
        if let Some((_, why)) = path.and_then(|p| ops::guard_by_name()(&p)).filter(|g| g.0 == ops::Guard::Never) {
            return self.fail(why);
        }
        match self.dupes.toggle(id as NodeId) {
            Ok(()) => self.sync_checks(),
            Err(why) => self.fail(why),
        }
    }

    pub fn pick_dupes(&mut self) {
        let Some(index) = &self.index else { return };
        // Programs and Windows keep copies on purpose, so only the user ticks those.
        let blocked = ops::guard_by_name();
        self.dupes.pick_extra(|id| index.modified(id), |id| index.path(id).is_none_or(|p| blocked(&p).is_some()));
        self.sync_checks();
    }

    pub fn clear_dupes(&mut self) {
        self.dupes.checked.clear();
        self.sync_checks();
    }

    pub fn remove_dupes(&mut self) {
        let Some(index) = &self.index else { return };
        let ids = actions::top_level(index, &self.dupes.checked);
        if !ids.is_empty() {
            let kept = self.dupes.kept();
            self.ask_removal(ids, Removal::Recycle, kept);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dupes() -> Dupes {
        Dupes::new(vec![Group { size: 1 << 20, files: vec![1, 2, 3] }, Group { size: 2 << 20, files: vec![4, 5] }])
    }

    #[test]
    fn one_copy_always_stays() {
        let mut d = dupes();
        assert_eq!((d.toggle(1), d.toggle(2)), (Ok(()), Ok(())));
        assert_eq!(d.toggle(3), Err("Keep at least one copy"));
        assert_eq!(d.toggle(2), Ok(()));
        assert_eq!(d.toggle(3), Ok(()));
        assert_eq!(d.kept(), [2]);
    }

    #[test]
    fn extra_copies_keep_the_oldest() {
        let mut d = dupes();
        d.pick_extra(|id| [0, 0, 50, 60, 70, 40][id as usize], |id| id == 1);
        assert_eq!(d.checked, HashSet::from([3, 4]));
        d.pick_extra(|id| [0, 0, 50, 60, 70, 40][id as usize], |_| false);
        assert!(!d.checked.contains(&2) && !d.checked.contains(&5));
        assert_eq!(d.checked.len(), 3);
        assert_eq!(d.picked_size(), 4 << 20);
        assert_eq!(d.summary(), "4.00 MB can be freed in 2 groups");
    }

    #[test]
    fn removed_copies_leave() {
        let mut d = dupes();
        d.checked.extend([1, 2, 4]);
        d.forget(|id| id == 3 || id == 4);
        assert_eq!(d.groups.len(), 1);
        assert_eq!(d.groups[0].files, [1, 2]);
        assert_eq!(d.checked, HashSet::from([2]));
    }
}
