//! What the app is showing: the scan, its index, and everything that follows from them.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use loft_core::cleanup::Place;
use loft_core::dupes::DupeScan;
use loft_core::index::{Index, NodeId, ROOT, flags};
use loft_core::history::{self, Grown};
use loft_core::ops;
use loft_core::recent::Batch;
use loft_core::kinds::{KINDS, Kind};
use loft_core::known::Fact;
use loft_core::{identify, known, shape};
use loft_core::programs::Programs;
use loft_core::treemap::Highlight;
use loft_core::scan::{self, Event, Progress, Scan, ScanError, ScanResult, Volume, VolumeKind};
use loft_core::settings::{self, Settings};
use loft_core::updater::ReleaseInfo;
use slint::{ComponentHandle, Model, ModelRc, Timer, TimerMode, VecModel};

use crate::actions::{self, Pending, Selection};
use crate::lists::{Dupes, FilesModel};
use crate::map::MapState;
use crate::shelf::Shelf;
use crate::sound::{self, Sound};
use crate::tree_model::{self, Order, TreeModel};
use crate::{App, Drive, DriveKind, DupeRow, FactRow, GrownRow, MainWindow, Page, SortBy, SpareRow, TypeRow, format, icons, win};

/// Sorting more entries than this in one go could be felt, so a worker does it.
const SORT_HERE: usize = 20_000;
/// Keys of file types start here, below are the kinds.
const TYPE_KEYS: i32 = 100;
const TOAST_TIME: Duration = Duration::from_secs(5);
/// The Cleanup page points out places from this size on, and not more than this many.
const SPARE_LEAST: u64 = 100 << 20;
const SPARE_MOST: usize = 30;
const MISSING_SPACE: &str = "Space that Windows counts as used, but that no file here explains: folders without access, restore points and the bookkeeping of the drive.";

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

/// Runs `f` on the state, on the interface thread. Skipped if the state is already in use.
pub fn with<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|cell| cell.try_borrow_mut().ok().and_then(|mut state| state.as_mut().map(f)))
}

/// How a worker reports back.
pub fn ui(f: impl FnOnce(&mut State) + Send + 'static) {
    // Fails only when the app is closing.
    let _ = slint::invoke_from_event_loop(move || {
        with(f);
    });
}

pub fn install(state: State) {
    STATE.with(|cell| *cell.borrow_mut() = Some(state));
}

pub fn uninstall() {
    let state = STATE.with(|cell| cell.borrow_mut().take());
    drop(state);
}

/// Which list or picture keys and actions apply to.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum View {
    Tree,
    Files,
    Map,
    Other,
}

pub struct State {
    pub win: MainWindow,
    pub settings: Settings,
    /// Off for screenshots, which must leave nothing behind.
    pub persist: bool,
    pub elevated: bool,
    pub volumes: Vec<Volume>,
    pub volumes_busy: bool,
    letters: u32,

    pub scan: Option<Scan>,
    scan_started: Instant,
    scan_gen: u64,
    pub scan_name: String,
    /// The folder being scanned or shown.
    pub root: PathBuf,
    allow_fast: bool,

    pub index: Option<Arc<Index>>,
    /// Changes whenever the index does, so late answers about the old one are dropped.
    pub epoch: u64,
    /// Changes only with a new scan, while node ids keep their meaning.
    pub scan_id: u64,

    pub tree: Rc<TreeModel>,
    tree_gen: u64,
    pub files: Rc<FilesModel>,
    pub files_gen: u64,
    pub files_cancel: Arc<AtomicBool>,
    pub files_key: Option<(u64, String, Option<Highlight>)>,
    pub files_busy: bool,
    pub selection: Rc<RefCell<Selection>>,
    pub map: MapState,
    pub shelf: Shelf,

    pub dupes: Dupes,
    pub dupe_rows: Rc<VecModel<DupeRow>>,
    pub dupe_scan: Option<DupeScan>,
    pub dupe_gen: u64,

    pub places: Vec<Place>,
    pub places_busy: bool,

    pub pending: Option<Pending>,
    pub planning: bool,
    pub removing: bool,
    pub dialog_gen: u64,
    /// Changes with every question that is shown.
    pub dialog_turn: u64,

    /// What is installed on this PC, empty until it is read.
    pub programs: Arc<Programs>,
    look_gen: u64,

    pub update: Option<ReleaseInfo>,
    pub staged: Option<PathBuf>,

    /// Recently Deleted, newest first.
    pub recent: Vec<Batch>,
    /// How many items of each batch the Recycle Bin still holds.
    pub recent_live: HashMap<u64, usize>,
    /// The scan each batch was in, and the entries it took out of it, to show them again after a restore.
    pub recent_nodes: HashMap<u64, (u64, Vec<(OsString, NodeId)>)>,
    pub recent_busy: bool,
    pub recent_checked: Instant,
    /// After how many days Windows clears the Recycle Bin by itself.
    pub bin_days: Option<u32>,

    toast_timer: Timer,
    /// What Undo in the message restores.
    toast_batch: u64,
    pub resize_timer: Timer,
}

impl State {
    pub fn new(win: MainWindow, settings: Settings, persist: bool) -> Self {
        let selection = Rc::new(RefCell::new(Selection::default()));
        let tree = Rc::new(TreeModel::new(selection.clone()));
        let files = Rc::new(FilesModel::new(selection.clone()));
        let dupe_rows = Rc::new(VecModel::default());
        let app = win.global::<App>();
        app.set_rows(ModelRc::from(tree.clone()));
        app.set_files(ModelRc::from(files.clone()));
        app.set_dupes(ModelRc::from(dupe_rows.clone()));
        let elevated = scan::is_elevated();
        app.set_elevated(elevated);
        app.set_kind_icons(ModelRc::new(VecModel::from(KINDS.map(icons::kind).to_vec())));
        Self {
            win,
            settings,
            persist,
            elevated,
            volumes: Vec::new(),
            volumes_busy: false,
            letters: 0,
            scan: None,
            scan_started: Instant::now(),
            scan_gen: 0,
            scan_name: String::new(),
            root: PathBuf::new(),
            allow_fast: false,
            index: None,
            epoch: 0,
            scan_id: 0,
            tree,
            tree_gen: 0,
            files,
            files_gen: 0,
            files_cancel: Arc::default(),
            files_key: None,
            files_busy: false,
            selection,
            map: MapState::default(),
            shelf: Shelf::default(),
            dupes: Dupes::default(),
            dupe_rows,
            dupe_scan: None,
            dupe_gen: 0,
            places: Vec::new(),
            places_busy: false,
            pending: None,
            planning: false,
            removing: false,
            dialog_gen: 0,
            dialog_turn: 0,
            programs: Arc::default(),
            look_gen: 0,
            update: None,
            staged: None,
            recent: Vec::new(),
            recent_live: HashMap::new(),
            recent_nodes: HashMap::new(),
            recent_busy: false,
            recent_checked: Instant::now(),
            bin_days: None,
            toast_timer: Timer::default(),
            toast_batch: 0,
            resize_timer: Timer::default(),
        }
    }

    pub fn app(&self) -> App<'_> {
        self.win.global::<App>()
    }

    /// Nothing is still being worked out.
    pub fn idle(&self) -> bool {
        !(self.volumes_busy
            || self.scan.is_some()
            || self.map.busy
            || self.files_busy
            || self.dupe_scan.is_some()
            || self.places_busy
            || self.recent_busy
            || self.planning)
    }

    pub fn save_settings(&mut self) {
        if self.persist {
            if let Err(e) = settings::save(&self.settings) {
                self.toast(&format!("Could not save the settings: {e}"));
            }
        }
    }

    /// A message about something that did not work.
    pub fn fail(&mut self, text: &str) {
        sound::play(Sound::Alert);
        self.toast(text);
    }

    pub fn toast(&mut self, text: &str) {
        self.show_toast(text, 0);
    }

    /// A message about something deleted, with Undo. Without `can` the button is there, but off.
    pub fn toast_undo(&mut self, text: &str, batch: u64, can: bool) {
        self.toast_batch = batch;
        self.show_toast(text, if can { 1 } else { 2 });
    }

    pub fn undo(&mut self) {
        self.app().set_toast(Default::default());
        self.restore_batch(self.toast_batch);
    }

    fn show_toast(&mut self, text: &str, undo: i32) {
        self.app().set_toast_undo(undo);
        self.app().set_toast(text.into());
        self.toast_timer.start(TimerMode::SingleShot, TOAST_TIME, || {
            with(|s| s.app().set_toast(Default::default()));
        });
    }

    pub fn load_volumes(&mut self) {
        if self.volumes_busy {
            return;
        }
        self.volumes_busy = true;
        self.letters = scan::letters();
        self.app().set_drives_loading(self.volumes.is_empty());
        std::thread::spawn(|| {
            let volumes = scan::volumes();
            ui(move |s| {
                s.volumes_busy = false;
                let drives: Vec<Drive> = volumes.iter().map(drive).collect();
                s.volumes = volumes;
                let app = s.win.global::<App>();
                app.set_drives(ModelRc::new(VecModel::from(drives)));
                app.set_drives_loading(false);
                // A scan given on the command line starts before the names are known.
                if !s.root.as_os_str().is_empty() {
                    s.name_scan();
                }
            });
        });
    }

    /// Shows a drive that was just plugged in, and drops one that is gone.
    pub fn watch_drives(&mut self) {
        if self.app().get_page() == Page::Start && scan::letters() != self.letters {
            self.load_volumes();
        }
    }

    fn name_scan(&mut self) {
        let volume = self.volumes.iter().find(|v| same_folder(&v.mount, &self.root));
        self.scan_name = match volume {
            Some(v) => volume_title(v),
            None => match self.root.file_name() {
                Some(name) => name.to_string_lossy().into_owned(),
                None => self.root.to_string_lossy().trim_end_matches('\\').to_string(),
            },
        };
        self.app().set_scan_name(self.scan_name.as_str().into());
        if self.scan.is_none() {
            self.crumbs();
        }
    }

    /// Whether the fast scan can be had for `mount` by restarting as administrator.
    pub fn wants_restart(&self, mount: &Path) -> bool {
        self.settings.always_fast
            && !self.elevated
            && self.volumes.iter().any(|v| same_folder(&v.mount, mount) && can_be_fast(v))
    }

    /// Whether `folder` is on a drive that administrator rights help with.
    pub fn rights_help(&self, folder: &Path) -> bool {
        self.volumes.iter().any(|v| folder.starts_with(&v.mount) && can_be_fast(v))
    }

    pub fn scan_drive(&mut self, drive: usize) {
        let Some(mount) = self.volumes.get(drive).map(|v| v.mount.clone()) else { return };
        // Already there. "Scan again" is on that page.
        if same_folder(&mount, &self.root) && (self.index.is_some() || self.scan.is_some()) {
            return self.show(Page::Folders);
        }
        if self.wants_restart(&mount) {
            self.restart_elevated(mount, true);
        } else {
            self.start_scan(mount, true);
        }
    }

    pub fn rescan(&mut self) {
        if !self.root.as_os_str().is_empty() {
            self.start_scan(self.root.clone(), self.allow_fast);
        }
    }

    pub fn start_scan(&mut self, root: PathBuf, allow_fast: bool) {
        // Only a scan of the same place keeps the old result to come back to.
        if !same_folder(&root, &self.root) {
            self.forget_scan();
        }
        self.scan = None;
        self.scan_gen += 1;
        self.tree_gen += 1;
        self.dialog_gen += 1;
        self.planning = false;
        self.pending = None;
        self.cancel_files();
        self.reset_dupes();
        self.root = root.clone();
        self.allow_fast = allow_fast;

        sound::play(Sound::Start);
        let mut scan = scan::start(root, allow_fast);
        let events = std::mem::replace(&mut scan.events, mpsc::channel().1);
        self.scan = Some(scan);
        self.scan_started = Instant::now();
        self.name_scan();
        self.selection_edit(|s| s.clear());
        self.tree.preview(&[], 0);
        let app = self.win.global::<App>();
        app.set_dialog_open(false);
        app.set_query(Default::default());
        app.set_types(Default::default());
        app.set_picked_type(-1);
        app.set_picked_name(Default::default());
        app.set_grown(Default::default());
        app.set_spare(Default::default());
        app.set_has_scan(true);
        app.set_scanning(true);
        app.set_progress(-1.0);
        app.set_scan_status("0 files, 0 bytes".into());
        app.set_scan_note(Default::default());
        app.set_scan_locked(Default::default());
        app.set_total_size("Scanning".into());
        app.set_total_text(Default::default());
        app.set_crumbs(Default::default());
        app.set_shelf(Default::default());
        app.set_page(Page::Folders);

        let generation = self.scan_gen;
        let (by_disk, persist) = (self.settings.on_disk, self.persist);
        std::thread::spawn(move || {
            for event in events {
                match event {
                    Event::Progress(progress) => ui(move |s| {
                        if generation == s.scan_gen {
                            s.scan_progress(&progress);
                        }
                    }),
                    Event::Done(mut result) => {
                        let mut grown = None;
                        if let Ok(result) = &mut result {
                            result.index.set_by_disk(by_disk);
                            grown = history::update(&result.index, result.fast, persist);
                        }
                        ui(move |s| {
                            if generation == s.scan_gen {
                                s.scan_done(result);
                                s.show_grown(grown);
                            }
                        });
                        return;
                    }
                }
            }
            ui(move |s| {
                if generation == s.scan_gen {
                    s.scan_done(Err(ScanError::Other("The scan stopped unexpectedly.".into())));
                }
            });
        });
    }

    fn scan_progress(&mut self, progress: &Progress) {
        self.tree.preview(&progress.top, progress.bytes);
        let app = self.win.global::<App>();
        app.set_progress(progress.fraction.unwrap_or(-1.0));
        let status = format!("{}, {}", format::plural(progress.files, "file"), format::size(progress.bytes));
        app.set_scan_status(status.into());
        app.set_total_size(format::size(progress.bytes).into());
        let time = format::clock(self.scan_started.elapsed().as_secs());
        app.set_total_text(format!("in {} so far, {time}", format::plural(progress.files, "file")).into());
        win::taskbar(Some(progress.fraction));
        self.preview_shelf(&progress.top);
    }

    /// Drops the current result and everything made from it.
    fn forget_scan(&mut self) {
        self.index = None;
        self.epoch += 1;
        self.tree.set_index(None);
        self.files.set(None, Vec::new());
        self.clear_map();
    }

    pub fn cancel_scan(&mut self) {
        if self.scan.take().is_some() {
            sound::play(Sound::Stop);
            self.scan_gen += 1;
            self.scan_stopped();
        }
    }

    /// Goes back to the old result, or to the drives when there is none.
    fn scan_stopped(&mut self) {
        win::taskbar(None);
        self.app().set_scanning(false);
        if self.index.is_some() {
            self.tree.end_preview();
            self.types();
            self.crumbs();
        } else {
            self.tree.set_index(None);
            self.root = PathBuf::new();
            self.scan_name.clear();
            let app = self.win.global::<App>();
            app.set_scan_name(Default::default());
            app.set_has_scan(false);
            app.set_page(Page::Start);
        }
    }

    fn scan_done(&mut self, result: Result<ScanResult, ScanError>) {
        self.scan = None;
        win::taskbar(None);
        let result = match result {
            Ok(result) => result,
            Err(why) => {
                if why != ScanError::Cancelled {
                    self.fail(&why.to_string());
                }
                return self.scan_stopped();
            }
        };
        sound::play(Sound::Success);
        self.forget_scan();
        let mut note = if result.fast {
            format!("Fast scan, {}", format::seconds(result.elapsed.as_secs_f64()))
        } else {
            format!("Scanned in {}", format::seconds(result.elapsed.as_secs_f64()))
        };
        let locked = format::plural(u64::from(result.denied), "locked folder");
        let can_help = !self.elevated && self.rights_help(&self.root);
        let locked = if result.denied > 0 && can_help { format!("Include {locked}") } else { String::new() };
        if result.denied > 0 && locked.is_empty() {
            note += &format!(", {} without access", format::plural(u64::from(result.denied), "folder"));
        }
        let index = Arc::new(result.index);
        self.scan_id += 1;
        self.index = Some(index.clone());
        self.tree.set_order(Order::default());
        self.tree.set_index(Some(index));
        let app = self.win.global::<App>();
        app.set_sort(SortBy::Size);
        app.set_sort_up(false);
        app.set_scanning(false);
        app.set_scan_note(note.into());
        app.set_scan_locked(locked.into());
        self.types();
        self.crumbs();
        // The free space may be from before this scan.
        self.load_volumes();
        if let Some(note) = result.note {
            self.toast(&note);
        }
        self.run_files();
        self.paint_map();
        // The setting may have changed during the scan.
        self.resize_index();
    }

    /// What grew since an earlier scan of the same drive.
    fn show_grown(&mut self, grown: Option<Grown>) {
        let (Some(index), Some(grown)) = (&self.index, grown) else { return };
        let rows: Vec<GrownRow> = grown
            .folders
            .iter()
            .map(|&(id, more)| GrownRow {
                id: id as i32,
                name: index.name(id).into(),
                more: format!("+{}", format::size(more)).into(),
                icon: icons::of(index, id, false),
            })
            .collect();
        let app = self.app();
        app.set_grown_title(format!("Grew since {}", format::date(grown.since)).into());
        app.set_grown(ModelRc::new(VecModel::from(rows)));
    }

    /// Goes to an entry in the folder list.
    pub fn show_entry(&mut self, id: NodeId) {
        if self.index.as_ref().is_some_and(|i| !i.has(id, flags::REMOVED)) {
            self.selection_edit(|s| s.only(id));
            self.show(Page::Folders);
        }
    }

    /// The headline: how much the shown folder takes.
    pub fn totals(&mut self) {
        let Some(index) = &self.index else { return };
        let id = self.map.root;
        let drive = self.volumes.iter().find(|v| id == ROOT && v.total > 0 && same_folder(&v.mount, &self.root));
        let free = drive.map_or(String::new(), |v| format!(", {} free", format::size(v.free)));
        let app = self.win.global::<App>();
        app.set_total_size(format::size(index.weight(id)).into());
        app.set_total_text(format!("in {}{free}", format::plural(u64::from(index.files(id)), "file")).into());
    }

    /// The kinds of files by size. The picked kind also lists its biggest file types.
    fn types(&mut self) {
        let Some(index) = &self.index else { return };
        let picked = self.picked_kind();
        let mut rows = Vec::new();
        for (kind, stat) in index.kinds_by_weight() {
            let bytes = if index.by_disk() { stat.on_disk } else { stat.size };
            rows.push(TypeRow {
                key: kind as i32,
                name: kind.name().into(),
                size: format::size(bytes).into(),
                icon: icons::kind(kind),
                inside: false,
            });
            if picked != Some(kind) {
                continue;
            }
            let inside = index.types_by_weight().into_iter().filter(|&ext| index.type_slot(ext) == kind as usize);
            rows.extend(inside.take(8).map(|ext| {
                let name = &index.types()[usize::from(ext)].name;
                TypeRow {
                    key: TYPE_KEYS + i32::from(ext),
                    name: if name.is_empty() { "No extension".into() } else { format!(".{name}").into() },
                    size: format::size(index.type_weight(ext)).into(),
                    icon: icons::file(index, ext),
                    inside: true,
                }
            }));
        }
        self.app().set_types(ModelRc::new(VecModel::from(rows)));
    }

    /// What the picked line stands for: a kind, or a file type inside one.
    pub fn highlight(&self) -> Option<Highlight> {
        let key = self.app().get_picked_type();
        if key >= TYPE_KEYS {
            return u16::try_from(key - TYPE_KEYS).ok().map(Highlight::Type);
        }
        KINDS.get(usize::try_from(key).ok()?).copied().map(Highlight::Kind)
    }

    fn picked_kind(&self) -> Option<Kind> {
        match self.highlight()? {
            Highlight::Kind(kind) => Some(kind),
            Highlight::Type(ext) => KINDS.get(self.index.as_ref()?.type_slot(ext)).copied(),
        }
    }

    pub fn pick_type(&mut self, key: i32) {
        let before = self.app().get_picked_type();
        let from_tree = self.view() == View::Tree;
        // A second click on a file type goes back to its kind, a second click on a kind to everything.
        let next = match self.picked_kind() {
            // From the folder list a kind always leads to its largest files.
            _ if before != key || from_tree => key,
            Some(kind) if key >= TYPE_KEYS => kind as i32,
            _ => -1,
        };
        self.app().set_picked_type(next);
        let name = match (self.highlight(), &self.index) {
            (Some(Highlight::Kind(kind)), _) => kind.name().to_string(),
            (Some(Highlight::Type(ext)), Some(index)) => match index.types()[usize::from(ext)].name.as_str() {
                "" => "No extension".into(),
                name => format!(".{name}"),
            },
            _ => String::new(),
        };
        self.app().set_picked_name(name.into());
        self.types();
        if from_tree {
            self.show(Page::Largest);
        }
        if self.view() == View::Files {
            // The list changes, and nothing may stay chosen out of sight.
            self.selection_edit(|s| s.clear());
        }
        self.run_files();
        self.paint_map();
    }

    /// The index changed in place: after a removal or a switch of the size shown.
    pub fn index_changed(&mut self) {
        let Some(index) = self.index.clone() else { return };
        self.epoch += 1;
        self.dialog_gen += 1;
        self.planning = false;
        self.selection_edit(|s| s.forget(|id| index.has(id, flags::REMOVED)));
        while self.map.root != ROOT && index.has(self.map.root, flags::REMOVED) {
            self.map.root = index.parent(self.map.root);
        }
        self.rebuild_tree(false);
        if self.scan.is_none() {
            self.types();
            self.crumbs();
        }
        self.cancel_files();
        if self.view() == View::Files {
            self.run_files();
        } else {
            self.files.set(None, Vec::new());
        }
        self.dupes_after_removal();
        self.paint_map();
        if self.app().get_page() == Page::Cleanup {
            self.find_spare();
        }
    }

    /// Recomputes the visible rows, on a worker when there is much to sort.
    pub fn rebuild_tree(&mut self, reveal: bool) {
        let Some(index) = self.tree.index() else { return };
        self.tree_gen += 1;
        let (open, order) = (self.tree.open_set(), self.tree.order());
        let top = self.map.root;
        if tree_model::sort_cost(&index, top, &open, order) <= SORT_HERE {
            self.tree.replace(tree_model::flatten(&index, top, 0, &open, order));
            self.rows_replaced(reveal);
            return;
        }
        let (generation, epoch) = (self.tree_gen, self.epoch);
        std::thread::spawn(move || {
            let items = tree_model::flatten(&index, top, 0, &open, order);
            drop(index);
            ui(move |s| {
                if generation != s.tree_gen || epoch != s.epoch {
                    return;
                }
                // A folder was opened or closed meanwhile.
                if s.tree.open_set() != open || s.map.root != top {
                    return s.rebuild_tree(reveal);
                }
                s.tree.replace(items);
                s.rows_replaced(reveal);
            });
        });
    }

    fn rows_replaced(&mut self, reveal: bool) {
        self.refresh_focus();
        if reveal {
            // The list has to exist and have its height before it can scroll.
            Timer::single_shot(Duration::from_millis(60), || {
                with(|s| {
                    let app = s.win.global::<App>();
                    app.set_reveal(app.get_reveal() + 1);
                });
            });
        }
    }

    pub fn view(&self) -> View {
        let app = self.win.global::<App>();
        match app.get_page() {
            Page::Start | Page::Settings | Page::Deleted => View::Other,
            _ if app.get_scanning() => View::Other,
            _ if !app.get_query().is_empty() => View::Files,
            Page::Folders => View::Tree,
            Page::Largest => View::Files,
            Page::Map => View::Map,
            _ => View::Other,
        }
    }

    pub fn show(&mut self, page: Page) {
        if self.scan.is_some() && !matches!(page, Page::Start | Page::Folders | Page::Settings | Page::Deleted) {
            return;
        }
        let app = self.win.global::<App>();
        app.set_query(Default::default());
        app.set_page(page);
        match page {
            Page::Start => self.load_volumes(),
            Page::Folders => self.reveal_selection(),
            Page::Map => {
                self.crumbs();
                self.paint_map();
                self.outline();
            }
            Page::Largest => {
                if self.files_key.as_ref().is_none_or(|key| !key.1.is_empty()) {
                    self.files.set(None, Vec::new());
                }
                self.run_files();
            }
            Page::Cleanup => {
                self.load_places();
                self.find_spare();
            }
            Page::Deleted => self.check_recent(),
            _ => {}
        }
        self.refresh_focus();
        self.win.invoke_focus_content();
    }

    /// Opens the folders above the selected entry and scrolls to it.
    pub fn reveal_selection(&mut self) {
        let focus = self.selection.borrow().focus;
        let (Some(id), Some(index)) = (focus, &self.index) else { return };
        if self.scan.is_some() {
            return;
        }
        let above = crate::map::chain(index, id);
        if id == self.map.root || !index.is_inside(id, self.map.root) {
            self.map.root = ROOT;
            self.crumbs();
        }
        self.tree.mark_open(above.into_iter().filter(|&a| a != ROOT && a != id));
        self.rebuild_tree(true);
    }

    pub fn row_of(&self, view: View, id: NodeId) -> Option<usize> {
        match view {
            View::Tree => self.tree.position(id),
            View::Files => self.files.position(id),
            _ => None,
        }
    }

    pub fn refresh_focus(&mut self) {
        let focus = self.selection.borrow().focus;
        let row = focus.and_then(|id| self.row_of(self.view(), id));
        self.app().set_focus_row(row.map_or(-1, |r| r as i32));
    }

    pub fn load_programs(&mut self) {
        std::thread::spawn(|| {
            let programs = Arc::new(Programs::load());
            ui(move |s| {
                s.programs = programs;
                s.selection_edit(|_| {});
                if s.app().get_page() == Page::Cleanup {
                    s.find_spare();
                }
            });
        });
    }

    /// Adds what a single file says about itself, once it is read.
    fn look_inside(&mut self, path: PathBuf) {
        let turn = self.look_gen;
        std::thread::spawn(move || {
            let (found, facts) = identify::look_inside(&path);
            ui(move |s| {
                if turn == s.look_gen {
                    let app = s.app();
                    let known = app.get_known_text();
                    if let Some(found) = found {
                        app.set_known_text(if known.is_empty() { found } else { format!("{found} {known}") }.into());
                    }
                    let rows: Vec<_> = facts.iter().map(fact_row).chain(app.get_known_facts().iter()).collect();
                    app.set_known_facts(ModelRc::new(VecModel::from(rows)));
                }
            });
        });
    }

    /// Changes the selection and updates everything that shows it.
    pub fn selection_edit(&mut self, change: impl FnOnce(&mut Selection)) {
        let before = self.selection.borrow().set.clone();
        change(&mut self.selection.borrow_mut());
        let (ids, changed): (Vec<NodeId>, HashSet<NodeId>) = {
            let selection = self.selection.borrow();
            (selection.set.iter().copied().collect(), before.symmetric_difference(&selection.set).copied().collect())
        };
        if !changed.is_empty() {
            self.tree.refresh(&changed);
            self.files.refresh(&changed);
        }
        let app = self.win.global::<App>();
        let index = self.index.as_deref();
        app.set_selection_title(index.map_or_else(String::new, |i| actions::title(i, &ids)).into());
        let real = index.is_some_and(|i| !ids.is_empty() && ids.iter().all(|&id| !i.has(id, flags::SYNTHETIC)));
        app.set_selection_real(real);
        app.set_selection_single(ids.len() == 1);
        let folder = ids.len() == 1 && index.is_some_and(|i| i.is_folder(ids[0]) && !i.has(ids[0], flags::LINK));
        app.set_selection_folder(folder);
        let known = match (&ids[..], index) {
            ([id], Some(i)) => {
                let known = known::explain(i, *id, &self.programs);
                let plain = i.is_folder(*id) && !i.has(*id, flags::LINK | flags::SYNTHETIC);
                known.or_else(|| shape::mostly(i, *id).filter(|_| plain))
            }
            _ => None,
        };
        let mut facts = match (&ids[..], index) {
            ([id], Some(i)) => known::facts(i, *id, &self.programs),
            _ => Vec::new(),
        };
        if let Some(known) = &known {
            facts.extend(known.facts.iter().cloned());
            facts.push(Fact::new("Known from", known.from));
        }
        app.set_known_facts(ModelRc::new(VecModel::from_iter(facts.iter().map(fact_row))));
        let missing = index.is_some_and(|i| ids.len() == 1 && i.has(ids[0], flags::SYNTHETIC));
        let one = index.filter(|_| ids.len() == 1);
        app.set_selection_detail(one.map_or_else(String::new, |i| crate::map::describe(i, ids[0])).into());
        let path = one.and_then(|i| i.path(ids[0]));
        let guard = path.as_deref().and_then(ops::guard_by_name());
        let locked = guard.filter(|g| g.0 == ops::Guard::Never).map_or("", |g| g.1);
        app.set_selection_locked(locked.into());
        let careful = guard.is_some_and(|g| g.0 == ops::Guard::Careful);
        let title = known.as_ref().map_or("", |k| actions::advice(k.verdict));
        app.set_known_title(if careful && title.is_empty() { "Windows needs this" } else { title }.into());
        let text = match &known {
            _ if missing => MISSING_SPACE.to_string(),
            Some(known) => known.text.clone(),
            None if careful => "You can delete it, but Windows or your apps may stop working.".to_string(),
            None => String::new(),
        };
        app.set_known_text(text.into());
        self.look_gen += 1;
        let file = one.filter(|i| !i.is_folder(ids[0]) && !i.has(ids[0], flags::LINK | flags::CLOUD | flags::SYNTHETIC));
        let look = path.clone().filter(|_| file.is_some());
        app.set_selection_path(path.map_or_else(String::new, |p| p.to_string_lossy().into_owned()).into());
        app.set_selection_icon(one.map_or_else(Default::default, |i| icons::of(i, ids[0], false)));
        app.set_known_keep(careful || known.is_some_and(|k| k.verdict == known::Verdict::Leave));
        if let Some(path) = look {
            self.look_inside(path);
        }
        self.refresh_focus();
        self.outline();
    }

    pub fn select_row(&mut self, row: usize, ctrl: bool, shift: bool) {
        match self.view() {
            View::Tree => {
                let tree = self.tree.clone();
                self.selection_edit(|s| s.click(tree.len(), |r| tree.item(r).map(|i| i.id), row, ctrl, shift));
            }
            View::Files => {
                let files = self.files.clone();
                self.selection_edit(|s| s.click(files.len(), |r| files.id(r), row, ctrl, shift));
            }
            _ => {}
        }
    }

    /// Opens or closes the folder at `row` of the tree.
    pub fn toggle(&mut self, row: usize) {
        let (Some(item), Some(index)) = (self.tree.item(row), self.tree.index()) else { return };
        if self.scan.is_some() {
            return;
        }
        if self.tree.is_open(item.id) {
            self.tree.close(row);
            // Nothing stays selected out of sight.
            self.selection_edit(|s| s.forget(|id| id != item.id && index.is_inside(id, item.id)));
            self.refresh_focus();
            return;
        }
        if !tree_model::can_open(&index, item.id) {
            return;
        }
        self.tree.mark_open([item.id]);
        let (open, order, id, depth) = (self.tree.open_set(), self.tree.order(), item.id, item.depth.saturating_add(1));
        if tree_model::sort_cost(&index, id, &open, order) <= SORT_HERE {
            self.tree.insert(id, tree_model::flatten(&index, id, depth, &open, order));
            self.refresh_focus();
            return;
        }
        let (generation, epoch) = (self.tree_gen, self.epoch);
        std::thread::spawn(move || {
            let below = tree_model::flatten(&index, id, depth, &open, order);
            drop(index);
            ui(move |s| {
                if generation == s.tree_gen && epoch == s.epoch {
                    s.tree.insert(id, below);
                    s.refresh_focus();
                }
            });
        });
    }

    pub fn row_opened(&mut self, row: usize) {
        let Some(index) = self.index.clone() else { return };
        let view = self.view();
        let id = match view {
            View::Tree => self.tree.item(row).map(|i| i.id),
            View::Files => self.files.id(row),
            _ => None,
        };
        let Some(id) = id else { return };
        if index.is_folder(id) && !index.has(id, flags::LINK) {
            if view == View::Tree {
                self.toggle(row);
            } else {
                self.selection_edit(|s| s.only(id));
                self.tree.mark_open([id]);
                self.show(Page::Folders);
            }
        } else if let Some(path) = index.path(id) {
            std::thread::spawn(move || {
                if let Err(why) = win::with_com(|| ops::open(&path)) {
                    ui(move |s| s.fail(&why));
                }
            });
        }
    }

    pub fn sort_by(&mut self, by: SortBy) {
        if self.scan.is_some() || self.index.is_none() {
            return;
        }
        let order = self.tree.order().click(by);
        self.tree.set_order(order);
        let app = self.win.global::<App>();
        app.set_sort(order.by);
        app.set_sort_up(order.up);
        self.rebuild_tree(false);
    }

    pub fn sort_files(&mut self, by: SortBy) {
        let order = self.files.order().click(by);
        self.files.sort(order);
        let app = self.win.global::<App>();
        app.set_files_sort(order.by);
        app.set_files_up(order.up);
        self.refresh_focus();
    }

    /// Lists what can usually go, for the Cleanup page.
    pub fn find_spare(&mut self) {
        let Some(index) = self.index.clone().filter(|_| self.scan.is_none()) else { return };
        let (epoch, programs) = (self.epoch, self.programs.clone());
        std::thread::spawn(move || {
            let found = known::find(&index, &programs, SPARE_LEAST);
            drop(index);
            ui(move |s| {
                let Some(index) = s.index.as_ref().filter(|_| epoch == s.epoch) else { return };
                let rows: Vec<SpareRow> = found
                    .iter()
                    .take(SPARE_MOST)
                    .map(|&(id, ref known)| {
                        let parent = index.parent(id);
                        let name = index.name(id);
                        SpareRow {
                            id: id as i32,
                            // Many projects have the same folder, so the name alone says little.
                            name: if parent == ROOT { name } else { format!("{}\\{name}", index.name(parent)) }.into(),
                            detail: known.text.as_str().into(),
                            size: format::size(index.weight(id)).into(),
                            icon: icons::of(index, id, false),
                        }
                    })
                    .collect();
                s.app().set_spare(ModelRc::new(VecModel::from(rows)));
            });
        });
    }
}

fn fact_row(fact: &Fact) -> FactRow {
    FactRow { label: fact.label.into(), value: fact.value.as_str().into() }
}

/// A network drive also calls itself NTFS, but its file list cannot be read, and as administrator it is not even there.
fn can_be_fast(v: &Volume) -> bool {
    v.fs.eq_ignore_ascii_case("NTFS") && v.kind != VolumeKind::Network
}

fn same_folder(a: &Path, b: &Path) -> bool {
    let plain = |p: &Path| p.to_string_lossy().trim_end_matches('\\').to_lowercase();
    plain(a) == plain(b)
}

/// "Windows (C:)", or the label and the folder a drive is mounted in.
fn volume_title(v: &Volume) -> String {
    let mount = v.mount.to_string_lossy();
    let mount = mount.trim_end_matches('\\');
    let label = if !v.label.is_empty() {
        v.label.as_str()
    } else {
        match v.kind {
            VolumeKind::Removable => "USB drive",
            VolumeKind::Network => "Network drive",
            VolumeKind::Optical => "Disc",
            _ => "Local disk",
        }
    };
    format!("{label} ({mount})")
}

fn drive(v: &Volume) -> Drive {
    let detail = match v.style {
        Some(style) => format!("{}, {style}", v.fs),
        None => v.fs.clone(),
    };
    let free = if v.total > 0 {
        format!("{} free of {}", format::size(v.free), format::size(v.total))
    } else {
        String::new()
    };
    Drive {
        name: volume_title(v).into(),
        detail: detail.into(),
        free: free.into(),
        used: if v.total > 0 { (v.total.saturating_sub(v.free) as f64 / v.total as f64) as f32 } else { 0.0 },
        kind: match v.kind {
            VolumeKind::Removable => DriveKind::Removable,
            VolumeKind::Network => DriveKind::Network,
            VolumeKind::Optical => DriveKind::Optical,
            _ => DriveKind::Fixed,
        },
    }
}
