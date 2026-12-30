//! The Recently Deleted page, and bringing things back.

use std::collections::HashSet;
use std::ffi::OsString;
use std::time::{Duration, Instant};

use loft_core::ops::{self, Binned};
use loft_core::recent::{self, Batch, Item};
use slint::{ComponentHandle, ModelRc, VecModel};

use crate::sound::{self, Sound};
use crate::state::{State, ui};
use crate::{App, DeletedRow, Page, format};

/// The line below an entry, and whether it can be restored. `live` is what the Recycle Bin still holds, once known.
fn status(batch: &Batch, live: Option<usize>, keep_hours: u32, bin_days: Option<u32>, now: u64) -> (String, bool) {
    let expiry = format!("App history expires in {}.", format::span(batch.left(keep_hours, now)));
    if !batch.recycled() {
        return (format!("Deleted for good, cannot be restored. {expiry}"), false);
    }
    let some = match live {
        None => return (format!("Checking the Recycle Bin. {expiry}"), false),
        Some(0) => return (format!("No longer in the Recycle Bin. {expiry}"), false),
        Some(n) if n < batch.items.len() => format!("{n} of {} can be restored. ", batch.items.len()),
        Some(_) => String::new(),
    };
    let windows = bin_days.map_or(String::new(), |days| {
        match (batch.at + u64::from(days) * 24 * 3600).saturating_sub(now) {
            0 => "Windows can clear it from the Recycle Bin any moment. ".into(),
            left => format!("Windows keeps it in the Recycle Bin for {}. ", format::span(left)),
        }
    });
    (format!("{some}{windows}{expiry}"), true)
}

impl State {
    pub fn load_recent(&mut self) {
        self.recent = recent::load();
        self.prune_recent();
    }

    /// Changes the history, on disk too. Returns what went wrong with saving it.
    pub fn change_recent(&mut self, change: impl FnOnce(&mut Vec<Batch>)) -> Option<String> {
        // Another window may have added something.
        let mut list = if self.persist { recent::load() } else { std::mem::take(&mut self.recent) };
        change(&mut list);
        recent::prune(&mut list, self.settings.keep_deleted, recent::now());
        let saved = if self.persist { recent::save(&list) } else { Ok(()) };
        self.recent = list;
        let kept: HashSet<u64> = self.recent.iter().map(|b| b.id).collect();
        self.recent_nodes.retain(|id, _| kept.contains(id));
        self.show_recent();
        self.check_recent();
        saved.err().map(|e| format!("Recently Deleted could not be saved: {e}"))
    }

    /// Lets go of entries whose time is over.
    pub fn prune_recent(&mut self) {
        let (keep, now) = (self.settings.keep_deleted, recent::now());
        if self.recent.iter().any(|b| b.left(keep, now) == 0) {
            if let Some(why) = self.change_recent(|_| {}) {
                self.fail(&why);
            }
        } else {
            self.show_recent();
        }
    }

    /// Keeps the times right, and sees when the Recycle Bin was emptied elsewhere.
    pub fn watch_recent(&mut self) {
        let shown = self.app().get_page() == Page::Deleted;
        if self.recent_checked.elapsed() < Duration::from_secs(if shown { 5 } else { 60 }) {
            return;
        }
        self.recent_checked = Instant::now();
        self.prune_recent();
        if shown {
            self.check_recent();
        }
    }

    /// Asks the Recycle Bin what it still holds.
    pub fn check_recent(&mut self) {
        if self.recent_busy {
            return;
        }
        self.recent_busy = true;
        let list = self.recent.clone();
        std::thread::spawn(move || {
            let live = list.iter().map(|b| (b.id, b.in_bin())).collect();
            let days = ops::bin_days();
            ui(move |s| {
                s.recent_busy = false;
                (s.recent_live, s.bin_days) = (live, days);
                s.show_recent();
                // Something was deleted during the check.
                if s.recent.iter().any(|b| !s.recent_live.contains_key(&b.id)) {
                    s.check_recent();
                }
            });
        });
    }

    fn show_recent(&mut self) {
        let now = recent::now();
        let rows: Vec<DeletedRow> = self
            .recent
            .iter()
            .map(|b| {
                let live = self.recent_live.get(&b.id).copied();
                let (status, ready) = status(b, live, self.settings.keep_deleted, self.bin_days, now);
                DeletedRow {
                    name: b.name.as_str().into(),
                    place: b.place.as_str().into(),
                    size: format::size(b.size()).into(),
                    status: status.into(),
                    ready,
                }
            })
            .collect();
        let note = match self.bin_days {
            Some(days) => format!(
                "Windows is set to clear things from the Recycle Bin after {}. A full bin, or emptying it, can remove them earlier.",
                format::plural(days.into(), "day")
            ),
            None => "Windows has no schedule for clearing the Recycle Bin, so the time is that of this list. A full bin, or emptying it, can remove things earlier.".into(),
        };
        let app = self.win.global::<App>();
        app.set_deleted_note(note.into());
        app.set_deleted(ModelRc::new(VecModel::from(rows)));
    }

    pub fn restore_row(&mut self, row: usize) {
        if let Some(id) = self.recent.get(row).map(|b| b.id) {
            self.restore_batch(id);
        }
    }

    pub fn restore_batch(&mut self, id: u64) {
        if self.removing {
            return self.toast("Still working on the last one. Try again in a moment.");
        }
        let Some(batch) = self.recent.iter().find(|b| b.id == id).cloned() else {
            return self.fail("This is no longer in Recently Deleted.");
        };
        self.removing = true;
        // Only this run of the app is sure about what it deleted itself.
        let own = self.recent_nodes.contains_key(&id);
        std::thread::spawn(move || {
            let (done, failed) = recent::restore(&batch, own);
            ui(move |s| s.restored(&batch, &done, &failed));
        });
    }

    fn restored(&mut self, batch: &Batch, done: &[Binned], failed: &[String]) {
        self.removing = false;
        let nodes = self.recent_nodes.get(&batch.id).filter(|(scan, _)| *scan == self.scan_id);
        let back: HashSet<&OsString> = done.iter().map(|b| &b.original).collect();
        let ids: Vec<_> =
            nodes.iter().flat_map(|(_, nodes)| nodes).filter(|(path, _)| back.contains(path)).map(|&(_, id)| id).collect();
        let mut shown = 0;
        if !ids.is_empty() {
            self.edit_index(|index| shown = ids.into_iter().filter(|&id| index.restore(id)).count());
        }
        let unsaved = self.change_recent(|list| recent::forget(list, batch.id, done));
        if let Some(why) = failed.first() {
            return self.fail(&match failed.len() {
                1 => why.clone(),
                n => format!("{why} The same goes for {} more.", format::count(n as u64 - 1)),
            });
        }
        if let Some(why) = unsaved {
            return self.fail(&why);
        }
        sound::play(Sound::Success);
        if shown < done.len() && self.index.is_some() {
            self.toast(&format!("Restored {}. Scan again to see it here.", batch.name));
        } else if self.app().get_page() == Page::Deleted {
            self.toast(&format!("Restored {}", batch.name));
        }
    }

    /// Made-up entries for a picture, in memory only.
    pub fn sample_recent(&mut self) {
        let batch = |id: u64, hours: u64, name: &str, size: u64| Batch {
            id,
            at: recent::now() - hours * 3600,
            name: name.into(),
            place: r"D:\Videos".into(),
            items: vec![Item { size, bin: None }],
        };
        self.recent = vec![batch(1, 1, "Contents of Old exports", 5 << 30), batch(2, 20, "holiday.mp4", 900 << 20)];
        self.recent[0].items[0].bin = Some(Binned { original: r"D:\a".into(), stored: r"D:\b".into() });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_how_long_and_whether() {
        let bin = Some(Binned { original: "a".into(), stored: "b".into() });
        let mut batch = Batch { id: 1, at: 1000, name: "a".into(), place: String::new(), items: vec![Item { size: 1, bin }] };
        let now = 1000 + 3600;
        let ask = |b: &Batch, live, days| status(b, live, 24, days, now);
        assert_eq!(ask(&batch, Some(1), None), ("App history expires in 23 hours.".into(), true));
        let (text, ready) = ask(&batch, Some(1), Some(30));
        assert!(ready && text.starts_with("Windows keeps it in the Recycle Bin for 30 days. App history"), "{text}");
        assert!(!ask(&batch, None, None).1 && !ask(&batch, Some(0), Some(30)).1);
        batch.items.push(Item { size: 1, bin: None });
        assert!(ask(&batch, Some(1), None).0.starts_with("1 of 2 can be restored."));
        batch.items.remove(0);
        let (text, ready) = ask(&batch, Some(0), None);
        assert!(!ready && text.starts_with("Deleted for good"));
    }
}
