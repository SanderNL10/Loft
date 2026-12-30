//! Selection, and everything that must be checked before something is removed.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use loft_core::cleanup::PlaceId;
use loft_core::export;
use loft_core::index::{Index, NodeId, ROOT, flags};
use loft_core::known::{self, Verdict};
use loft_core::ops::{self, Expect, Guard, Removal};
use loft_core::programs::Programs;
use loft_core::recent::{Batch, Item};
use slint::platform::Key;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, GetFileInformationByHandle,
};

use crate::sound::{self, Sound};
use crate::state::{State, View, ui, with};
use slint::ComponentHandle;
use crate::{Action, App, MenuItem, Page, format, lists, tree_model, win};

/// One selection, shared by the tree, the lists and the map.
#[derive(Default)]
pub struct Selection {
    pub set: HashSet<NodeId>,
    anchor: Option<NodeId>,
    pub focus: Option<NodeId>,
}

impl Selection {
    pub fn only(&mut self, id: NodeId) {
        self.set = HashSet::from([id]);
        (self.anchor, self.focus) = (Some(id), Some(id));
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// A click on row `row` of a list of `len` entries, where `at` names the entry of a row.
    pub fn click(&mut self, len: usize, at: impl Fn(usize) -> Option<NodeId>, row: usize, ctrl: bool, shift: bool) {
        let Some(id) = at(row) else { return };
        if shift {
            let anchor = self.anchor.and_then(|a| (0..len).find(|&r| at(r) == Some(a))).unwrap_or(row);
            if !ctrl {
                self.set.clear();
            }
            self.set.extend((anchor.min(row)..=anchor.max(row)).filter_map(&at));
            self.focus = Some(id);
            self.anchor = at(anchor);
        } else if ctrl {
            if !self.set.remove(&id) {
                self.set.insert(id);
            }
            (self.anchor, self.focus) = (Some(id), Some(id));
        } else {
            self.only(id);
        }
    }

    pub fn forget(&mut self, gone: impl Fn(NodeId) -> bool) {
        self.set.retain(|&id| !gone(id));
        self.anchor = self.anchor.filter(|&id| !gone(id));
        self.focus = self.focus.filter(|&id| !gone(id));
    }
}

/// Drops entries that lie inside another chosen folder, and sorts the rest largest first.
pub fn top_level(index: &Index, chosen: &HashSet<NodeId>) -> Vec<NodeId> {
    let inside_chosen = |mut id: NodeId| {
        while id != ROOT {
            id = index.parent(id);
            if chosen.contains(&id) {
                return true;
            }
        }
        false
    };
    let mut top: Vec<NodeId> =
        chosen.iter().copied().filter(|&id| !index.has(id, flags::REMOVED) && !inside_chosen(id)).collect();
    top.sort_by_key(|&id| (std::cmp::Reverse(index.weight(id)), id));
    top
}

/// "Videos" or "3 items".
fn subject(index: &Index, ids: &[NodeId]) -> String {
    match ids {
        [id] => format!("“{}”", index.name(*id)),
        _ => format::plural(ids.len() as u64, "item"),
    }
}

pub fn title(index: &Index, ids: &[NodeId]) -> String {
    match ids {
        [] => String::new(),
        [id] => index.name(*id),
        _ => {
            let top = top_level(index, &ids.iter().copied().collect());
            let size = top.iter().fold(0u64, |sum, &id| sum.saturating_add(index.weight(id)));
            format!("{}, {}", format::plural(ids.len() as u64, "item"), format::size(size))
        }
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct DialogText {
    pub title: String,
    pub text: String,
    pub path: String,
    pub button: &'static str,
    pub danger: bool,
    /// Seconds before the button works.
    pub wait: u32,
}

/// Time to read the warning about something Windows needs.
pub const WAIT: u32 = 10;

impl DialogText {
    /// Makes this the question about things that Windows needs.
    pub fn warn(&mut self) {
        self.text = format!(
            "Windows needs this. Without it your PC may not work or start anymore, and you may have to install Windows again. {}",
            self.text
        );
        self.danger = true;
        self.wait = WAIT;
    }
}

pub struct RemovalPlan {
    pub how: Removal,
    /// Windows needs some of it, and the question says so.
    pub careful: bool,
    /// `None` for what is newer than the scan.
    pub ids: Vec<Option<NodeId>>,
    pub items: Vec<Expect>,
    /// What Recently Deleted calls it, and the folder it is in.
    pub name: String,
    pub place: String,
    pub dialog: DialogText,
}

/// One line on whether a well-known file or folder can go.
pub fn advice(verdict: Verdict) -> &'static str {
    match verdict {
        Verdict::Safe => "Safe to delete",
        Verdict::Likely => "Probably not needed",
        Verdict::Setting => "Remove it the proper way",
        Verdict::Leave => "Leave this alone",
        Verdict::About => "",
    }
}

/// The question to ask. `no_bin` means the user wanted the Recycle Bin but it cannot take these.
pub fn removal_text(
    index: &Index,
    ids: &[NodeId],
    paths: &[PathBuf],
    how: Removal,
    no_bin: bool,
    programs: &Programs,
) -> DialogText {
    let (mut size, mut files) = (0u64, 0u64);
    for &id in ids {
        size = size.saturating_add(index.weight(id));
        files += u64::from(index.files(id));
    }
    let known = known::explain_all(index, ids, programs);
    // The most serious one, when there are more.
    let warning = known.filter(|k| k.verdict != Verdict::Safe).min_by_key(|k| match k.verdict {
        Verdict::Leave => 0,
        Verdict::Setting => 1,
        _ => 2,
    });
    let warning = warning.map_or(String::new(), |k| match advice(k.verdict) {
        "" => format!("{} ", k.text),
        advice => format!("{advice}. {} ", k.text),
    });
    let amount = format!("{warning}{} in {}.", format::size(size), format::plural(files, "file"));
    let mut path: Vec<String> = paths.iter().take(3).map(|p| p.to_string_lossy().into_owned()).collect();
    if paths.len() > 3 {
        path[2] = format!("and {} more", format::count(paths.len() as u64 - 2));
    }
    let path = path.join("\n");
    let subject = subject(index, ids);
    match how {
        Removal::Recycle => {
            let them = if ids.len() == 1 { "it" } else { "them" };
            DialogText {
                title: format!("Move {subject} to the Recycle Bin?"),
                text: format!("{amount} You can restore {them} from the Recycle Bin."),
                path,
                button: "Move to Recycle Bin",
                danger: false,
                wait: 0,
            }
        }
        Removal::Permanent => {
            let why = if no_bin { "The Recycle Bin cannot take this. The drive has none, it is too large, or a path inside is too long. " } else { "" };
            DialogText {
                title: format!("Delete {subject} permanently?"),
                text: format!("{why}{amount} This cannot be undone."),
                path,
                button: "Delete",
                danger: true,
                wait: 0,
            }
        }
    }
}

#[derive(Clone, Copy)]
pub struct LiveFile {
    pub size: u64,
    pub modified: i64,
    pub links: u32,
}

/// What the file system says about a file right now.
pub fn live_file(path: &Path) -> Option<LiveFile> {
    let file = fs::OpenOptions::new()
        .access_mode(0)
        .custom_flags((FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS).0)
        .open(path)
        .ok()?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }.ok()?;
    let joined = |high: u32, low: u32| u64::from(high) << 32 | u64::from(low);
    Some(LiveFile {
        size: joined(info.nFileSizeHigh, info.nFileSizeLow),
        modified: joined(info.ftLastWriteTime.dwHighDateTime, info.ftLastWriteTime.dwLowDateTime) as i64,
        links: info.nNumberOfLinks,
    })
}

/// Whether Windows needs it, or why it can never go.
fn careful(path: &Path) -> Result<bool, String> {
    match ops::guard(path) {
        Some((Guard::Never, why)) => Err(why.to_string()),
        found => Ok(found.is_some_and(|(guard, _)| guard == Guard::Careful)),
    }
}

/// What an entry is now, for the check right before it is removed. The user chose it by its name, so a file that
/// was written to since the scan still counts. With `scanned` it does not: a duplicate is only one if nothing changed.
fn expect(index: &Index, id: NodeId, scanned: bool) -> Result<Expect, String> {
    let Some(path) = index.path(id) else {
        return Err(format!("“{}” is not a real file, so it cannot be removed", index.name(id)));
    };
    let is_dir = index.is_folder(id);
    let (mut size, mut modified) = (index.size(id), index.modified(id));
    // Windows updates size and time per name, so what the scan saw of a file with several names may be old.
    if !is_dir {
        let live = live_file(&path);
        let several = index.has(id, flags::HARD_LINK) || live.is_some_and(|l| l.links > 1);
        match live {
            Some(live) if several || !scanned => (size, modified) = (live.size, live.modified),
            None if several => return Err("It is no longer there".into()),
            _ => {}
        }
    }
    Ok(Expect { path, root: index.root_path().into(), is_dir, size, modified })
}

/// Checks the chosen entries and writes the question. Touches the disk, so it belongs on a worker.
pub fn plan_removal(
    index: &Index,
    programs: &Programs,
    ids: Vec<NodeId>,
    how: Removal,
    scanned: bool,
) -> Result<RemovalPlan, String> {
    let items = ids.iter().map(|&id| expect(index, id, scanned)).collect::<Result<Vec<_>, _>>()?;
    if items.is_empty() {
        return Err("Nothing is selected".into());
    }
    let mut needed = false;
    for item in &items {
        needed |= careful(&item.path)?;
    }
    let (actual, partly) = possible(&items, how);
    let paths: Vec<PathBuf> = items.iter().map(|i| i.path.clone()).collect();
    let mut dialog = removal_text(index, &ids, &paths, actual, actual != how, programs);
    if partly {
        dialog.text += PARTLY;
    }
    if needed {
        dialog.warn();
    }
    let name = match &ids[..] {
        [id] => index.name(*id),
        _ => format::plural(ids.len() as u64, "item"),
    };
    let place = paths[0].parent().map_or_else(String::new, |p| p.to_string_lossy().into_owned());
    Ok(RemovalPlan { how: actual, careful: needed, ids: ids.into_iter().map(Some).collect(), items, name, place, dialog })
}

/// Everything that is in the folder right now, but not the folder itself. Belongs on a worker.
pub fn plan_contents(index: &Index, programs: &Programs, folder: NodeId, how: Removal) -> Result<RemovalPlan, String> {
    let itself = expect(index, folder, false)?;
    let mut needed = careful(&itself.path)?;
    if !itself.is_dir || index.has(folder, flags::LINK) {
        return Err("This is not a folder".into());
    }
    let unreadable = |e: std::io::Error| format!("The folder could not be read: {e}");
    let known: HashMap<_, _> = index.children(folder).iter().map(|&id| (index.os_name(id), id)).collect();
    let (mut ids, mut items) = (Vec::new(), Vec::new());
    for entry in fs::read_dir(&itself.path).map_err(unreadable)? {
        let entry = entry.map_err(unreadable)?;
        let path = entry.path();
        needed |= careful(&path)
            .map_err(|why| format!("“{}” cannot be deleted. {why}", entry.file_name().to_string_lossy()))?;
        // Not from the listing, which can be behind for files with several names.
        let meta = fs::symlink_metadata(&path).map_err(unreadable)?;
        ids.push(known.get(entry.file_name().as_os_str()).copied());
        items.push(Expect {
            path,
            root: itself.root.clone(),
            is_dir: meta.file_attributes() & 0x10 != 0,
            size: meta.len(),
            modified: meta.last_write_time() as i64,
        });
    }
    if items.is_empty() {
        return Err("This folder is already empty".into());
    }
    let (actual, partly) = possible(&items, how);
    let mut dialog = removal_text(index, &[folder], std::slice::from_ref(&itself.path), actual, actual != how, programs);
    let name = index.name(folder);
    dialog.title = match actual {
        Removal::Recycle => format!("Move everything in “{name}” to the Recycle Bin?"),
        Removal::Permanent => format!("Delete everything in “{name}” permanently?"),
    };
    if partly {
        dialog.text += PARTLY;
    }
    dialog.text += " The folder itself stays.";
    if needed {
        dialog.warn();
    }
    let place = itself.path.to_string_lossy().into_owned();
    Ok(RemovalPlan { how: actual, careful: needed, ids, items, name: format!("Contents of {name}"), place, dialog })
}

const PARTLY: &str = " The Recycle Bin cannot take all of it. Loft asks about the rest afterwards.";

/// The Recycle Bin if it can take any of these, else for good. Also whether it takes only a part.
fn possible(items: &[Expect], how: Removal) -> (Removal, bool) {
    if how == Removal::Recycle {
        let mut taken = 0;
        let refused = items.iter().filter(|i| !ops::can_recycle(&i.path, &mut taken)).count();
        if refused == items.len() {
            return (Removal::Permanent, false);
        }
        return (how, refused > 0);
    }
    (how, false)
}

/// Asks to delete for good what the Recycle Bin did not take. `None` when that would not help either.
fn plan_rest(plan: &RemovalPlan, failed: &[(PathBuf, String)]) -> Option<RemovalPlan> {
    if plan.how != Removal::Recycle {
        return None;
    }
    let stuck: HashMap<&PathBuf, &String> =
        failed.iter().filter(|(_, why)| ops::can_force(why)).map(|(path, why)| (path, why)).collect();
    let (ids, items): (Vec<_>, Vec<_>) =
        plan.ids.iter().zip(&plan.items).filter(|(_, i)| stuck.contains_key(&i.path)).map(|(id, i)| (*id, i.clone())).unzip();
    let first = items.first()?;
    let name = match items.len() {
        1 => first.path.file_name().unwrap_or_default().to_string_lossy().into_owned(),
        n => format::plural(n as u64, "item"),
    };
    let mut path: Vec<String> = items.iter().take(3).map(|i| i.path.to_string_lossy().into_owned()).collect();
    if items.len() > 3 {
        path[2] = format!("and {} more", format::count(items.len() as u64 - 2));
    }
    let why = stuck[&first.path].trim_end_matches('.');
    let mut dialog = DialogText {
        title: if items.len() == 1 { format!("Delete “{name}” permanently?") } else { format!("Delete {name} permanently?") },
        text: format!("The Recycle Bin did not work for this. {why}. Loft can delete it permanently instead. This cannot be undone."),
        path: path.join("\n"),
        button: "Delete",
        danger: true,
        wait: 0,
    };
    if plan.careful {
        dialog.warn();
    }
    let place = plan.place.clone();
    Some(RemovalPlan { how: Removal::Permanent, careful: plan.careful, ids, items, name, place, dialog })
}

/// What the open dialog will do.
pub enum Pending {
    Remove { plan: Box<RemovalPlan>, epoch: u64 },
    Clean(PlaceId),
    /// Starts Loft again with the rights to delete.
    Elevate,
}

/// Every second one less, as long as the same question is open.
fn count_down(turn: u64) {
    slint::Timer::single_shot(Duration::from_secs(1), move || {
        with(|s| {
            let app = s.app();
            if turn != s.dialog_turn || !app.get_dialog_open() {
                return;
            }
            let left = app.get_dialog_wait() - 1;
            app.set_dialog_wait(left.max(0));
            if left > 0 {
                count_down(turn);
            }
        });
    });
}

impl State {
    pub fn act(&mut self, action: Action) {
        let Some(index) = self.index.clone() else { return };
        if self.scan.is_some() {
            return;
        }
        let ids: Vec<NodeId> = self.selection.borrow().set.iter().copied().collect();
        let single = (ids.len() == 1).then(|| ids[0]);
        let path = single.and_then(|id| index.path(id));
        match action {
            Action::Recycle => self.remove_selected(Removal::Recycle),
            Action::Delete => self.remove_selected(Removal::Permanent),
            Action::DeleteContents => {
                if let Some(id) = single.filter(|&id| index.is_folder(id)) {
                    self.ask(move |index, programs| plan_contents(index, programs, id, Removal::Recycle));
                }
            }
            Action::Rescan => self.rescan(),
            Action::Zoom => {
                if let Some(id) = single.filter(|&id| index.is_folder(id)) {
                    self.zoom_to(id);
                    self.show(Page::Map);
                }
            }
            Action::Export => self.export(single.filter(|&id| index.is_folder(id)).unwrap_or(ROOT)),
            Action::Open => self.shell(path, ops::open),
            Action::Reveal => self.shell(path, ops::reveal),
            Action::Terminal => self.shell(path, ops::open_terminal),
            Action::CopyPath => {
                let mut paths: Vec<PathBuf> =
                    top_level(&index, &self.selection.borrow().set).into_iter().filter_map(|id| index.path(id)).collect();
                if paths.is_empty() {
                    return;
                }
                let mut text = std::mem::take(&mut paths[0]).into_os_string();
                for path in &paths[1..] {
                    text.push("\r\n");
                    text.push(path);
                }
                self.shell(Some(text.into()), ops::copy_text);
            }
            Action::Properties => {
                if let Some(path) = path {
                    // The shell pumps messages, so this must run with no state borrowed.
                    slint::Timer::single_shot(Duration::ZERO, move || {
                        if let Err(why) = ops::show_properties(&path) {
                            with(|s| s.fail(&why));
                        }
                    });
                }
            }
        }
    }

    fn shell(&mut self, path: Option<PathBuf>, run: fn(&Path) -> Result<(), String>) {
        let Some(path) = path else { return };
        std::thread::spawn(move || {
            if let Err(why) = win::with_com(|| run(&path)) {
                ui(move |s| s.fail(&why));
            }
        });
    }

    fn export(&mut self, folder: NodeId) {
        let Some(index) = self.index.clone() else { return };
        let owner = win::hwnd();
        let name = index.path(folder).and_then(|p| p.file_name().map(|n| n.to_os_string())).unwrap_or_default();
        let name = if name.is_empty() { "scan".into() } else { name.to_string_lossy().into_owned() };
        std::thread::spawn(move || {
            let Some(out) = win::pick_csv(owner, &format!("{name}.csv")) else { return };
            let message = match export::csv(&index, folder, &out) {
                Ok(()) => "Exported".to_string(),
                Err(e) => format!("Could not export: {e}"),
            };
            ui(move |s| s.toast(&message));
        });
    }

    pub fn remove_selected(&mut self, how: Removal) {
        let Some(index) = &self.index else { return };
        let ids = top_level(index, &self.selection.borrow().set);
        if !ids.is_empty() {
            self.ask_removal(ids, how, Vec::new());
        }
    }

    /// Checks on a worker, then asks. `kept` are duplicate copies that must still exist.
    pub fn ask_removal(&mut self, ids: Vec<NodeId>, how: Removal, kept: Vec<NodeId>) {
        self.ask(move |index, programs| {
            if kept.iter().all(|&id| lists::still_there(index, id)) {
                plan_removal(index, programs, ids, how, !kept.is_empty())
            } else {
                Err("A copy that would stay has changed. Find duplicates again.".into())
            }
        });
    }

    fn ask(&mut self, plan: impl FnOnce(&Index, &Programs) -> Result<RemovalPlan, String> + Send + 'static) {
        let Some(index) = self.index.clone() else { return };
        if self.removing {
            return self.toast("Still removing. Try again in a moment.");
        }
        self.dialog_gen += 1;
        let (generation, epoch) = (self.dialog_gen, self.epoch);
        self.planning = true;
        // A large folder takes a while to check.
        slint::Timer::single_shot(Duration::from_millis(400), move || {
            with(|s| {
                if s.planning && generation == s.dialog_gen {
                    s.toast("Checking what would go");
                }
            });
        });
        let programs = self.programs.clone();
        std::thread::spawn(move || {
            let plan = win::with_com(|| plan(&index, &programs));
            drop(index);
            ui(move |s| {
                if generation != s.dialog_gen || epoch != s.epoch {
                    return;
                }
                s.planning = false;
                match plan {
                    Ok(plan) => {
                        s.show_dialog(&plan.dialog);
                        s.pending = Some(Pending::Remove { plan: Box::new(plan), epoch });
                    }
                    Err(why) => s.fail(&why),
                }
            });
        });
    }

    pub fn show_dialog(&mut self, dialog: &DialogText) {
        let app = self.win.global::<App>();
        app.set_dialog_title(dialog.title.as_str().into());
        app.set_dialog_text(dialog.text.as_str().into());
        app.set_dialog_path(dialog.path.as_str().into());
        app.set_dialog_button(dialog.button.into());
        app.set_dialog_danger(dialog.danger);
        app.set_dialog_wait(dialog.wait as i32);
        app.set_dialog_warning(dialog.wait > 0);
        app.set_dialog_open(true);
        self.dialog_turn += 1;
        if dialog.wait > 0 {
            count_down(self.dialog_turn);
        }
        sound::play(if dialog.wait > 0 { Sound::Alert } else { Sound::Notice });
    }

    pub fn dialog_done(&mut self, accepted: bool) {
        // The button is off until then, but this is what counts.
        if accepted && self.app().get_dialog_wait() > 0 {
            return;
        }
        self.app().set_dialog_open(false);
        self.win.invoke_focus_content();
        let pending = self.pending.take();
        match pending.filter(|_| accepted) {
            Some(Pending::Remove { plan, epoch }) if epoch == self.epoch => self.run_removal(*plan),
            Some(Pending::Clean(id)) => self.run_clean(id),
            Some(Pending::Elevate) => self.restart_elevated(self.root.clone(), false),
            _ => {}
        }
    }

    fn run_removal(&mut self, plan: RemovalPlan) {
        self.removing = true;
        let (scan_id, owner) = (self.scan_id, win::hwnd());
        std::thread::spawn(move || {
            let result = ops::remove(&plan.items, plan.how, plan.careful, owner);
            ui(move |s| s.removed(scan_id, plan, result));
        });
    }

    fn removed(&mut self, scan_id: u64, plan: RemovalPlan, result: Result<ops::Removed, String>) {
        self.removing = false;
        let removed = match result {
            Ok(removed) => removed,
            Err(why) => return self.fail(&why),
        };
        let rest = plan_rest(&plan, &removed.failed);
        let locked = removed.failed.iter().any(|(_, why)| why == ops::NEEDS_ADMIN);
        // After this message, because changing the scan result closes the questions about the old one.
        slint::Timer::single_shot(Duration::ZERO, move || {
            with(|s| s.ask_about_rest(scan_id, rest, locked));
        });
        let index = self.index.as_ref().filter(|_| scan_id == self.scan_id);
        let planned: HashMap<&PathBuf, (Option<NodeId>, u64)> =
            plan.ids.iter().zip(&plan.items).map(|(&id, item)| (&item.path, (id, item.size))).collect();
        let (mut gone, mut items, mut nodes) = (Vec::new(), Vec::new(), Vec::new());
        for (path, bin) in removed.done.iter().zip(removed.bin) {
            let (id, size) = planned.get(path).copied().unwrap_or_default();
            let id = id.filter(|_| index.is_some());
            gone.extend(id);
            if let (Some(id), Some(bin)) = (id, &bin) {
                nodes.push((bin.original.clone(), id));
            }
            items.push(Item { size: id.zip(index).map_or(size, |(id, index)| index.on_disk(id)), bin });
        }
        let lost = items.iter().filter(|i| i.bin.is_none()).count();
        let mut message = match (removed.failed.first(), removed.failed.len()) {
            (None, _) => String::new(),
            (Some((_, why)), 1) => why.clone(),
            (Some((_, why)), n) => format!("{} were not removed: {why}", format::plural(n as u64, "item")),
        };
        if items.is_empty() {
            return self.fail(&message);
        }
        let batch = Batch::new(plan.name, plan.place, items);
        let (id, recycled, amount) = (batch.id, batch.recycled(), format::size(batch.size()));
        self.recent_nodes.insert(id, (scan_id, nodes));
        let unsaved = self.change_recent(|list| list.insert(0, batch));
        if message.is_empty() {
            message = match plan.how {
                Removal::Recycle if lost > 0 => {
                    format!("Windows deleted {} for good instead of using the Recycle Bin.", format::plural(lost as u64, "item"))
                }
                Removal::Recycle => format!("Moved {amount} to the Recycle Bin. Empty it to free the space."),
                Removal::Permanent => format!("Deleted {amount}. This cannot be undone."),
            };
        }
        let trouble = !removed.failed.is_empty() || unsaved.is_some() || plan.how == Removal::Recycle && lost > 0;
        sound::play(if trouble { Sound::Alert } else { Sound::Success });
        self.toast_undo(&unsaved.unwrap_or(message), id, recycled);
        if gone.is_empty() {
            return;
        }
        let row = self.app().get_focus_row();
        self.edit_index(|index| gone.into_iter().for_each(|id| index.remove(id)));
        // The keyboard goes on from the entry that took the place of the removed one.
        let next = match self.view() {
            View::Tree => self.tree.item(row.clamp(0, self.tree.len().saturating_sub(1) as i32) as usize).map(|i| i.id),
            _ => None,
        };
        if row >= 0 && self.selection.borrow().focus.is_none() {
            self.selection.borrow_mut().focus = next;
            self.refresh_focus();
        }
    }

    /// What can still be done about something that was not removed.
    fn ask_about_rest(&mut self, scan_id: u64, rest: Option<RemovalPlan>, locked: bool) {
        if scan_id != self.scan_id || self.index.is_none() || self.app().get_dialog_open() || self.scan.is_some() {
            return;
        }
        let (dialog, pending) = if locked && !self.elevated && self.rights_help(&self.root) {
            let dialog = DialogText {
                title: "Restart Loft as administrator?".into(),
                text: "Windows only lets an administrator delete this. Loft starts again with those rights and scans the same place, so you can delete it there.".into(),
                path: String::new(),
                button: "Restart",
                danger: false,
                wait: 0,
            };
            (dialog, Pending::Elevate)
        } else if let Some(mut plan) = rest {
            let dialog = std::mem::replace(&mut plan.dialog, DialogText::default());
            (dialog, Pending::Remove { plan: Box::new(plan), epoch: self.epoch })
        } else {
            return;
        };
        self.dialog_gen += 1;
        self.planning = false;
        // The question repeats why, but Undo for the part that did go must stay.
        if self.app().get_toast_undo() == 0 {
            self.app().set_toast(Default::default());
        }
        self.pending = Some(pending);
        self.show_dialog(&dialog);
    }

    /// Changes the scan result in place.
    pub fn edit_index(&mut self, change: impl FnOnce(&mut Index)) {
        self.cancel_files();
        self.tree.release();
        self.files.release();
        let Some(shared) = &mut self.index else { return };
        // Copies only if a worker that was just told to stop still holds it.
        change(Arc::make_mut(shared));
        self.tree.put_back(shared.clone());
        self.index_changed();
        self.load_volumes();
    }

    /// What can be done with the selection, for the menu.
    pub fn menu(&self) -> Vec<MenuItem> {
        let app = self.app();
        let (single, folder) = (app.get_selection_single(), app.get_selection_folder());
        if !app.get_selection_real() {
            return Vec::new();
        }
        let item = |text: &str, keys: &str, action| MenuItem { text: text.into(), keys: keys.into(), action, ..Default::default() };
        let mut items = Vec::new();
        if single {
            items.push(item("Open", if folder { "" } else { "Enter" }, Action::Open));
            items.push(item("Show in Explorer", "", Action::Reveal));
            if folder {
                items.push(item("Show on the map", "", Action::Zoom));
            }
            items.push(item("Open in Terminal", "", Action::Terminal));
        }
        items.push(item("Copy path", "Ctrl+C", Action::CopyPath));
        if folder {
            items.push(item("Export to CSV", "", Action::Export));
        }
        if single {
            items.push(item("Properties", "", Action::Properties));
        }
        if app.get_selection_locked().is_empty() {
            items.push(MenuItem { gap: true, ..item("Move to Recycle Bin", "Del", Action::Recycle) });
            if folder {
                items.push(item("Delete Contents", "", Action::DeleteContents));
            }
            items.push(MenuItem { danger: true, ..item("Delete permanently", "Shift+Del", Action::Delete) });
        }
        items
    }

    /// Returns true when the key was used.
    pub fn key(&mut self, text: &str, ctrl: bool, shift: bool) -> bool {
        let is = |key: Key| text == slint::SharedString::from(key).as_str();
        let has_scan = self.index.is_some() || self.scan.is_some();
        if ctrl {
            let page = match text {
                "1" => Some(Page::Folders),
                "2" => Some(Page::Map),
                "3" => Some(Page::Largest),
                "4" => Some(Page::Duplicates),
                "5" => Some(Page::Cleanup),
                _ => None,
            };
            if let Some(page) = page {
                if has_scan {
                    self.show(page);
                }
                return true;
            }
        }
        if is(Key::F5) {
            if has_scan {
                self.rescan();
            }
            return true;
        }
        if is(Key::Menu) || shift && is(Key::F10) {
            let app = self.app();
            app.set_menu_turn(app.get_menu_turn() + 1);
            return true;
        }
        if is(Key::Escape) {
            if !self.selection.borrow().set.is_empty() {
                self.selection_edit(|s| s.clear());
            } else if !self.app().get_query().is_empty() {
                self.search("");
            }
            return true;
        }
        let view = self.view();
        let Some(index) = self.index.clone().filter(|_| view != View::Other) else { return false };
        if ctrl && text.eq_ignore_ascii_case("c") {
            self.act(Action::CopyPath);
            return true;
        }
        if is(Key::Delete) {
            self.remove_selected(if shift { Removal::Permanent } else { Removal::Recycle });
            return true;
        }
        let focus = self.selection.borrow().focus;
        if ctrl && text.eq_ignore_ascii_case("a") && view != View::Map {
            let all = if view == View::Tree { self.tree.ids() } else { self.files.ids() };
            self.selection_edit(|s| s.set = all.into_iter().collect());
            return true;
        }
        if is(Key::Backspace) && view != View::Files {
            self.go_up();
            return true;
        }
        if view == View::Map {
            if is(Key::Return) {
                match focus {
                    Some(id) if tree_model::can_open(&index, id) => self.zoom_to(id),
                    Some(id) => self.shell(index.path(id), ops::open),
                    None => {}
                }
            } else {
                return false;
            }
            return true;
        }
        let len = if view == View::Tree { self.tree.len() } else { self.files.len() };
        let row = focus.and_then(|id| self.row_of(view, id));
        let last = len.saturating_sub(1);
        let step = |by: isize| row.map_or(0, |r| r.saturating_add_signed(by).min(last));
        let target = if is(Key::UpArrow) {
            Some(step(-1))
        } else if is(Key::DownArrow) {
            Some(step(1))
        } else if is(Key::PageUp) {
            Some(step(-15))
        } else if is(Key::PageDown) {
            Some(step(15))
        } else if is(Key::Home) {
            Some(0)
        } else if is(Key::End) {
            Some(last)
        } else {
            None
        };
        if let Some(target) = target {
            self.select_row(target, false, shift);
            return true;
        }
        if is(Key::Return) {
            if let Some(row) = row {
                self.row_opened(row);
            }
            return true;
        }
        if view != View::Tree {
            return false;
        }
        let (Some(row), Some(id)) = (row, focus) else { return false };
        if is(Key::RightArrow) {
            if tree_model::can_open(&index, id) {
                if !self.tree.is_open(id) {
                    self.toggle(row);
                } else if self.tree.item(row + 1).is_some_and(|i| index.parent(i.id) == id) {
                    self.select_row(row + 1, false, false);
                }
            }
        } else if is(Key::LeftArrow) && self.tree.is_open(id) {
            self.toggle(row);
        } else if is(Key::LeftArrow) {
            if let Some(up) = self.tree.position(index.parent(id)) {
                self.select_row(up, false, false);
            }
        } else {
            return false;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree_model::tests::sample;

    #[test]
    fn click_ctrl_and_shift() {
        let order = [10, 11, 12, 13, 14];
        let at = |row: usize| order.get(row).copied();
        let mut selection = Selection::default();
        let picked = |s: &Selection| {
            let mut ids: Vec<NodeId> = s.set.iter().copied().collect();
            ids.sort_unstable();
            ids
        };
        selection.click(5, at, 1, false, false);
        selection.click(5, at, 3, false, true);
        assert_eq!(picked(&selection), [11, 12, 13]);
        selection.click(5, at, 0, false, true);
        assert_eq!(picked(&selection), [10, 11]);
        selection.click(5, at, 4, true, false);
        assert_eq!(picked(&selection), [10, 11, 14]);
        selection.click(5, at, 4, true, false);
        assert_eq!(picked(&selection), [10, 11]);
        selection.click(5, at, 9, false, false);
        assert_eq!(picked(&selection), [10, 11]);
        selection.forget(|id| id == 10);
        assert_eq!(picked(&selection), [11]);
    }

    #[test]
    fn nested_entries_are_removed_once() {
        let (index, [b, x, _, a, _]) = sample();
        assert_eq!(top_level(&index, &HashSet::from([x, a, b])), [b, a]);
        assert_eq!(title(&index, &[a, b]), "2 items, 450 bytes");
        assert_eq!(title(&index, &[b]), "b");
    }

    #[test]
    fn delete_contents_keeps_the_folder() {
        use loft_core::index::{IndexBuilder, Meta};
        let root = std::env::temp_dir().join(format!("loft_contents_{}", std::process::id()));
        let folder = root.join("keep me");
        fs::create_dir_all(folder.join("sub")).unwrap();
        fs::write(folder.join("known.txt"), b"1").unwrap();
        fs::write(folder.join(r"sub\inner.txt"), b"1").unwrap();
        fs::write(root.join("beside.txt"), b"1").unwrap();
        let mut b = IndexBuilder::new(root.clone());
        let meta = |flags| Meta { flags, ..Meta::default() };
        let id = b.add(ROOT, "keep me".as_ref(), meta(flags::FOLDER));
        let known = b.add(id, "known.txt".as_ref(), meta(0));
        let beside = b.add(ROOT, "beside.txt".as_ref(), meta(0));
        let index = b.finish();
        let programs = Programs::default();
        assert!(plan_contents(&index, &programs, beside, Removal::Permanent).is_err(), "only for folders");

        let plan = plan_contents(&index, &programs, id, Removal::Permanent).unwrap();
        // The scan did not know "sub" yet.
        assert_eq!((plan.items.len(), plan.ids.iter().flatten().collect::<Vec<_>>()), (2, vec![&known]));
        assert!(plan.items.iter().all(|i| i.path.parent() == Some(&folder)));
        assert_eq!(plan.name, "Contents of keep me");
        assert!(plan.dialog.title.contains("everything in") && plan.dialog.text.ends_with("The folder itself stays."));
        let removed = ops::remove(&plan.items, plan.how, plan.careful, 0).unwrap();
        assert_eq!((removed.done.len(), removed.failed.len()), (2, 0));
        assert!(folder.is_dir() && fs::read_dir(&folder).unwrap().next().is_none() && root.join("beside.txt").exists());
        assert_eq!(plan_contents(&index, &programs, id, Removal::Recycle).err().unwrap(), "This folder is already empty");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_file_written_to_since_the_scan_can_go_unless_it_is_a_duplicate() {
        use loft_core::index::{IndexBuilder, Meta};
        let root = std::env::temp_dir().join(format!("loft_written_{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("app.log"), b"more than before").unwrap();
        let mut b = IndexBuilder::new(root.clone());
        let id = b.add(ROOT, "app.log".as_ref(), Meta { size: 1, on_disk: 1, ..Meta::default() });
        let index = b.finish();
        let remove = |scanned| {
            let plan = plan_removal(&index, &Programs::default(), vec![id], Removal::Permanent, scanned).unwrap();
            assert!(!plan.careful && plan.dialog.wait == 0);
            ops::remove(&plan.items, plan.how, plan.careful, 0).unwrap()
        };
        assert_eq!(remove(true).failed.len(), 1);
        assert_eq!(remove(false).failed, []);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn windows_files_need_a_warning_and_time() {
        use loft_core::index::{IndexBuilder, Meta};
        let windows = PathBuf::from(std::env::var("SystemRoot").unwrap());
        let mut b = IndexBuilder::new(windows.parent().unwrap().into());
        let folder = b.add(ROOT, windows.file_name().unwrap(), Meta { flags: flags::FOLDER, ..Meta::default() });
        let notepad = b.add(folder, "notepad.exe".as_ref(), Meta { size: 1, on_disk: 1, ..Meta::default() });
        let index = b.finish();
        // Only asks. Nothing here is ever given to `remove`.
        let plan = |id| plan_removal(&index, &Programs::default(), vec![id], Removal::Permanent, false);
        let asked = plan(notepad).unwrap();
        assert!(asked.careful && asked.dialog.danger && asked.dialog.wait == 10);
        assert!(asked.dialog.text.starts_with("Windows needs this."));
        assert_eq!(plan(folder).err().unwrap(), "Windows needs this");
    }

    #[test]
    fn offers_to_delete_what_the_bin_refused() {
        let item = |name: &str| Expect { path: PathBuf::from(r"D:\x").join(name), root: r"D:\x".into(), is_dir: false, size: 1, modified: 1 };
        let mut plan = RemovalPlan {
            how: Removal::Recycle,
            careful: true,
            ids: vec![Some(1), Some(2), Some(3)],
            items: vec![item("a"), item("b"), item("c")],
            name: "3 items".into(),
            place: r"D:\x".into(),
            dialog: DialogText::default(),
        };
        let failed = [
            (item("a").path, "It is in use by Discord. Close it and try again".to_string()),
            (item("c").path, "Windows does not allow it".to_string()),
        ];
        let rest = plan_rest(&plan, &failed).unwrap();
        assert_eq!((rest.how, rest.ids, rest.items, rest.dialog.wait), (Removal::Permanent, vec![Some(3)], vec![item("c")], 10));
        assert!(plan_rest(&plan, &failed[..1]).is_none());
        // Never asks twice.
        plan.how = Removal::Permanent;
        assert!(plan_rest(&plan, &failed).is_none());
    }

    #[test]
    fn reads_live_files() {
        let path = std::env::temp_dir().join(format!("loft_live_{}", std::process::id()));
        let other = path.with_extension("link");
        fs::write(&path, b"abc").unwrap();
        fs::hard_link(&path, &other).unwrap();
        let live = live_file(&path).unwrap();
        fs::remove_file(&other).unwrap();
        fs::remove_file(&path).unwrap();
        assert_eq!((live.size, live.links), (3, 2));
        assert!(live.modified > 0 && live_file(&path).is_none());
    }

    #[test]
    fn questions_say_what_happens() {
        let (index, [b, _, _, a, _]) = sample();
        let path = PathBuf::from(r"C:\t\b");
        let programs = Programs::default();
        let ask = removal_text(&index, &[b], std::slice::from_ref(&path), Removal::Recycle, false, &programs);
        assert_eq!(ask.title, "Move “b” to the Recycle Bin?");
        assert_eq!(ask.text, "400 bytes in 2 files. You can restore it from the Recycle Bin.");
        assert!(!ask.danger);
        let ask = removal_text(&index, &[b], std::slice::from_ref(&path), Removal::Permanent, false, &programs);
        assert_eq!((ask.title.as_str(), ask.button, ask.danger), ("Delete “b” permanently?", "Delete", true));
        assert_eq!(ask.text, "400 bytes in 2 files. This cannot be undone.");
        let many = vec![path; 5];
        let ask = removal_text(&index, &[b, a], &many, Removal::Permanent, true, &programs);
        assert!(ask.text.starts_with("The Recycle Bin cannot take this") && ask.text.ends_with("undone."));
        assert!(ask.path.ends_with("and 3 more"));
    }
}
