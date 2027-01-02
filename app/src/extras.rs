//! Cleanup, settings, updates and the restart for the fast scan.

use std::path::PathBuf;
use std::sync::Arc;

use loft_core::cleanup::{self, PlaceId};
use loft_core::ops;
use loft_core::updater::{self, ChangelogNotes};
use slint::{ComponentHandle, ModelRc, VecModel};

use crate::actions::{DialogText, Pending};
use crate::state::{State, ui};
use crate::sound::{self, Sound};
use crate::{App, Change, Page, PlaceRow, Theme, format, single, win};

const IDLE: i32 = 0;
const CHECKING: i32 = 1;
const CURRENT: i32 = 2;
const AVAILABLE: i32 = 3;
const DOWNLOADING: i32 = 4;
const READY: i32 = 5;
const FAILED: i32 = 6;

impl State {
    pub fn load_places(&mut self) {
        if self.places_busy {
            return;
        }
        self.places_busy = true;
        self.app().set_places_busy(true);
        std::thread::spawn(|| {
            let places = win::with_com(cleanup::places);
            ui(move |s| {
                let rows: Vec<PlaceRow> = places
                    .iter()
                    .map(|p| PlaceRow {
                        name: p.name.into(),
                        detail: p.detail.into(),
                        size: format::size(p.bytes).into(),
                        empty: p.items == 0,
                    })
                    .collect();
                s.places = places;
                s.places_busy = false;
                let app = s.win.global::<App>();
                app.set_places(ModelRc::new(VecModel::from(rows)));
                app.set_places_busy(false);
            });
        });
    }

    pub fn clean_place(&mut self, place: usize) {
        let Some(place) = self.places.get(place).filter(|p| p.items > 0 && !self.places_busy) else { return };
        let title = match place.id {
            PlaceId::RecycleBin => "Empty the Recycle Bin?",
            PlaceId::Temp => "Delete old temporary files?",
        };
        let dialog = DialogText {
            title: title.into(),
            text: format!(
                "{} in {}. This cannot be undone.",
                format::size(place.bytes),
                format::plural(place.items, "item")
            ),
            path: String::new(),
            button: "Empty",
            danger: true,
            wait: 0,
        };
        // A question about files that is still on its way must not replace this one.
        self.dialog_gen += 1;
        self.planning = false;
        self.pending = Some(Pending::Clean(place.id));
        self.show_dialog(&dialog);
    }

    pub fn run_clean(&mut self, id: PlaceId) {
        self.places_busy = true;
        self.app().set_places_busy(true);
        std::thread::spawn(move || {
            let cleaned = win::with_com(|| cleanup::clean(id));
            let freed = cleaned.is_ok();
            let message = match cleaned {
                Ok(freed) => format!("Freed {}", format::size(freed)),
                Err(why) => why,
            };
            ui(move |s| {
                s.places_busy = false;
                sound::play(if freed { Sound::Done } else { Sound::Trouble });
                s.toast(&message);
                s.load_places();
                s.load_volumes();
            });
        });
    }

    pub fn set_on_disk(&mut self, on: bool) {
        self.settings.on_disk = on;
        self.app().set_on_disk(on);
        self.save_settings();
        self.resize_index();
    }

    /// Sorts a copy of the index by the size now shown, then takes it over.
    pub fn resize_index(&mut self) {
        let Some(index) = self.index.clone() else { return };
        let on = self.settings.on_disk;
        if index.by_disk() == on {
            return;
        }
        let epoch = self.epoch;
        std::thread::spawn(move || {
            let mut sorted = (*index).clone();
            drop(index);
            sorted.set_by_disk(on);
            let sorted = Arc::new(sorted);
            ui(move |s| {
                if epoch != s.epoch {
                    // Something was removed meanwhile, so sort the new one.
                    return s.resize_index();
                }
                if on != s.settings.on_disk {
                    return;
                }
                s.tree.put_back(sorted.clone());
                s.index = Some(sorted);
                s.index_changed();
            });
        });
    }

    pub fn set_always_fast(&mut self, on: bool) {
        self.settings.always_fast = on;
        self.app().set_always_fast(on);
        self.save_settings();
    }

    pub fn set_keep_deleted(&mut self, hours: u32) {
        self.settings.keep_deleted = hours;
        self.app().set_keep_deleted(hours as i32);
        self.save_settings();
        self.prune_recent();
    }

    pub fn set_effects(&mut self, on: bool) {
        self.settings.effects = on;
        self.app().set_effects(on);
        self.win.global::<Theme>().set_motion(on && win::animations_on());
        self.save_settings();
    }

    pub fn set_sounds(&mut self, on: bool) {
        self.settings.sounds = on;
        self.app().set_sounds(on);
        sound::set_enabled(on);
        self.save_settings();
    }

    pub fn set_check_updates(&mut self, on: bool) {
        self.settings.check_updates = on;
        self.app().set_check_updates(on);
        self.save_settings();
    }

    /// Starts again as administrator. With `otherwise`, a refusal still scans the normal way.
    pub fn restart_elevated(&mut self, drive: PathBuf, otherwise: bool) {
        // The new copy must not hand over to this one, which is about to quit.
        single::release();
        std::thread::spawn(move || {
            let result = win::with_com(|| ops::restart_elevated(&drive));
            ui(move |s| match result {
                Ok(true) => s.quit(),
                other => {
                    single::retake();
                    if otherwise {
                        s.start_scan(drive, true);
                    }
                    if let Err(why) = other {
                        s.fail(&why);
                    }
                }
            });
        });
    }

    pub fn fast_scan(&mut self) {
        let system = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        let drive = if self.root.as_os_str().is_empty() {
            PathBuf::from(system + "\\")
        } else if self.app().get_page() != Page::Start {
            // From a result: the same folder again, now with the rights to see all of it.
            self.root.clone()
        } else {
            let top = self.root.ancestors().last().filter(|top| self.rights_help(top));
            top.map_or_else(|| PathBuf::from(system + "\\"), PathBuf::from)
        };
        self.restart_elevated(drive, false);
    }

    pub fn quit(&mut self) {
        self.save_window();
        let _ = slint::quit_event_loop();
    }

    pub fn save_window(&mut self) {
        let window = self.win.window();
        if window.is_minimized() {
            return;
        }
        self.settings.maximized = window.is_maximized();
        if !self.settings.maximized {
            let (at, size) = (window.position(), window.size());
            self.settings.window = Some([at.x, at.y, size.width as i32, size.height as i32]);
        }
        self.save_settings();
    }

    pub fn show_changes(&mut self, notes: &ChangelogNotes) {
        let changes: Vec<Change> = notes
            .entries
            .iter()
            .map(|e| Change {
                kind: if e.label.is_empty() { format!("{:?}", e.kind).into() } else { e.label.as_str().into() },
                text: e.detail.as_str().into(),
            })
            .collect();
        self.app().set_changes(ModelRc::new(VecModel::from(changes)));
    }

    fn update_state(&mut self, state: i32, text: &str) {
        let app = self.win.global::<App>();
        app.set_update_state(state);
        app.set_update_text(text.into());
    }

    /// A check the user did not ask for says nothing unless it finds something.
    pub fn check_updates(&mut self, asked: bool) {
        if asked {
            self.update_state(CHECKING, "Checking for updates");
        }
        std::thread::spawn(move || {
            let found = updater::check_latest_release();
            ui(move |s| {
                // Never takes over from a download the user started meanwhile.
                if matches!(s.app().get_update_state(), DOWNLOADING | READY) {
                    return;
                }
                match found {
                    Ok(Some(info)) => {
                        s.show_changes(&info.changelog);
                        s.update_state(AVAILABLE, &format!("Version {} is available.", info.tag.trim_start_matches('v')));
                        s.update = Some(info);
                    }
                    Ok(None) if asked => s.update_state(CURRENT, "You have the newest version."),
                    Err(why) if asked => s.update_state(FAILED, &format!("Could not connect. {why}")),
                    _ => s.update_state(IDLE, ""),
                }
            });
        });
    }

    pub fn update_action(&mut self) {
        // The new exe waits in a folder where any program could swap it, and it would start as administrator.
        if self.elevated && matches!(self.app().get_update_state(), AVAILABLE | READY) {
            return self.toast("Close this administrator window and open Loft again to update.");
        }
        match self.app().get_update_state() {
            AVAILABLE => self.download_update(),
            READY => {
                let Some(staged) = self.staged.clone() else { return };
                match updater::apply_staged_update_and_relaunch(&staged) {
                    Ok(()) => self.quit(),
                    Err(why) => self.update_state(FAILED, &why),
                }
            }
            CHECKING | DOWNLOADING => {}
            _ => self.check_updates(true),
        }
    }

    fn download_update(&mut self) {
        let Some(info) = self.update.clone() else { return };
        self.app().set_update_progress(0.0);
        self.update_state(DOWNLOADING, "Downloading");
        std::thread::spawn(move || {
            let staged = updater::download_and_stage_update(&info, |done, total| {
                if total > 0 {
                    ui(move |s| s.app().set_update_progress(done as f32 / total as f32));
                }
            });
            ui(move |s| match staged {
                Ok(path) => {
                    s.staged = Some(path);
                    s.update_state(READY, "Restart to finish the update.");
                }
                Err(why) => s.update_state(FAILED, &why),
            });
        });
    }
}
