//! Loft: startup, the window and the wiring between the interface and the rest.

#![windows_subsystem = "windows"]

mod actions;
mod extras;
mod format;
mod icons;
mod install;
mod lists;
mod map;
mod recent;
mod shelf;
mod shot;
mod single;
mod sound;
mod state;
mod tree_model;
mod win;

use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

use loft_core::{settings, updater};
use slint::{CloseRequestResponse, ModelRc, PhysicalPosition, PhysicalSize, Timer, TimerMode, VecModel};

use state::{State, with};

slint::include_modules!();

#[derive(Default)]
struct Args {
    scan: Option<PathBuf>,
    shot: Option<PathBuf>,
    page: String,
    /// Width and height of the picture.
    size: Option<(f32, f32)>,
}

impl Args {
    fn parse(mut words: impl Iterator<Item = OsString>) -> Self {
        let mut args = Self::default();
        while let Some(word) = words.next() {
            match word.to_str() {
                Some("--scan") => args.scan = words.next().map(PathBuf::from),
                Some("--shot") => args.shot = words.next().map(PathBuf::from),
                Some("--page") => args.page = words.next().unwrap_or_default().to_string_lossy().into_owned(),
                Some("--size") => args.size = words.next().and_then(|w| parse_size(w.to_str()?)),
                _ => {}
            }
        }
        args
    }
}

/// "820x520"
fn parse_size(text: &str) -> Option<(f32, f32)> {
    let (width, height) = text.split_once('x')?;
    Some((width.parse().ok()?, height.parse().ok()?))
}

fn main() {
    if updater::handle_update_cli_args() {
        return;
    }
    if std::env::args_os().any(|a| a == "--uninstall") {
        return install::uninstall();
    }
    let args = Args::parse(std::env::args_os().skip(1));
    if args.shot.is_some() {
        win::attach_console();
    } else if !single::claim() {
        return;
    }
    // The software renderer is the only one built in: no graphics driver to load, so it starts at once and stays small.
    let shown = MainWindow::new().and_then(|window| window.show().map(|()| window));
    let window = match shown {
        Ok(window) => window,
        Err(e) => return eprintln!("Loft could not open its window: {e}"),
    };
    if let Err(e) = run(window, args) {
        eprintln!("Loft stopped: {e}");
    }
    // A start while this copy is still closing opens its own window.
    single::release();
}

fn run(window: MainWindow, args: Args) -> Result<(), slint::PlatformError> {
    let shooting = args.shot.is_some();
    let mut settings = settings::load();
    if shooting {
        // A picture must look the same every time, ask for no rights and use no network.
        settings = settings::Settings::default();
        settings.check_updates = false;
    }
    window.global::<Theme>().set_motion(settings.effects && win::animations_on());
    if !shooting && settings.sounds {
        sound::set_enabled(true);
        sound::warm();
    }
    if shooting {
        let (width, height) = args.size.unwrap_or((1180.0, 760.0));
        window.window().set_size(slint::LogicalSize::new(width, height));
    } else {
        if let Some([x, y, width, height]) = settings.window.and_then(win::place) {
            window.window().set_size(PhysicalSize::new(width as u32, height as u32));
            window.window().set_position(PhysicalPosition::new(x, y));
        }
        window.window().set_maximized(settings.maximized);
    }

    wire(&window);
    let mut state = State::new(window.clone_strong(), settings, !shooting);
    let app = state.app();
    app.set_on_disk(settings.on_disk);
    app.set_always_fast(settings.always_fast);
    app.set_check_updates(settings.check_updates);
    app.set_keep_deleted(settings.keep_deleted as i32);
    app.set_effects(settings.effects);
    app.set_sounds(settings.sounds);
    app.set_version(updater::CURRENT_VERSION.into());
    app.set_update_text("Check for a newer version.".into());
    state.show_changes(&updater::current_version_changelog());
    state.load_volumes();
    state.load_programs();
    if !shooting {
        state.load_recent();
        install::register();
    }
    if settings.check_updates {
        state.check_updates(false);
    }
    if let Some(folder) = args.scan {
        state.start_scan(folder, true);
    }
    state::install(state);
    window.window().on_close_requested(|| {
        with(|s| s.save_window());
        CloseRequestResponse::HideWindow
    });
    window.invoke_focus_content();
    let _shot = args.shot.map(|out| shot::take(&window, out, args.page));

    frame(100);

    let watch = Timer::default();
    watch.start(TimerMode::Repeated, Duration::from_millis(1500), || {
        with(|s| {
            s.watch_drives();
            s.watch_recent();
        });
    });

    let result = window.run();
    state::uninstall();
    result
}

/// The window only exists once the event loop runs, so this tries until it does.
fn frame(tries: u32) {
    Timer::single_shot(Duration::from_millis(30), move || match win::hwnd() {
        0 if tries > 0 => frame(tries - 1),
        found => win::round_frame(found),
    });
}

fn wire(window: &MainWindow) {
    let app = window.global::<App>();
    // Each callback hands straight over to the state.
    macro_rules! on {
        ($setter:ident, |$s:ident $(, $a:ident)*| $body:expr) => {
            app.$setter(move |$($a),*| {
                with(|$s| $body);
            })
        };
    }
    app.on_tap(|| sound::play(sound::Sound::Tap));
    on!(on_show, |s, page| s.show(page));
    on!(on_cancel_scan, |s| s.cancel_scan());
    on!(on_rescan, |s| s.rescan());
    on!(on_scan_drive, |s, drive| s.scan_drive(drive.max(0) as usize));
    on!(on_scan_folder, |_s| pick_folder());
    on!(on_fast_scan, |s| s.fast_scan());
    on!(on_go_to, |s, id| s.zoom_to(id.max(0) as u32));
    on!(on_go_up, |s| s.go_up());
    on!(on_open_box, |s, id| s.open_box(id));
    on!(on_row_clicked, |s, row, ctrl, shift| s.select_row(row.max(0) as usize, ctrl, shift));
    on!(on_row_toggled, |s, row| s.toggle(row.max(0) as usize));
    on!(on_row_opened, |s, row| s.row_opened(row.max(0) as usize));
    on!(on_sort_by, |s, by| s.sort_by(by));
    on!(on_sort_files, |s, by| s.sort_files(by));
    on!(on_pick_entry, |s, id| s.selection_edit(|x| x.only(id.max(0) as u32)));
    on!(on_pick_type, |s, ext| s.pick_type(ext));
    on!(on_show_entry, |s, id| s.show_entry(id.max(0) as u32));
    on!(on_map_resized, |s, width, height| s.map_resized(width, height));
    on!(on_map_moved, |s, x, y| s.map_moved(x, y));
    on!(on_map_left, |s| s.map_left());
    on!(on_map_clicked, |s, x, y| s.map_clicked(x, y));
    on!(on_map_zoomed, |s, x, y| s.map_zoomed(x, y));
    on!(on_search, |s, text| s.search(&text));
    on!(on_find_dupes, |s| s.find_dupes());
    on!(on_stop_dupes, |s| s.reset_dupes());
    on!(on_toggle_dupe, |s, id| s.toggle_dupe(id));
    on!(on_pick_dupes, |s| s.pick_dupes());
    on!(on_clear_dupes, |s| s.clear_dupes());
    on!(on_remove_dupes, |s| s.remove_dupes());
    on!(on_clean_place, |s, place| s.clean_place(place.max(0) as usize));
    on!(on_open_storage, |_s| loft_core::cleanup::open_storage_settings());
    on!(on_open_bin, |_s| loft_core::cleanup::open_recycle_bin());
    app.on_menu(|| ModelRc::new(VecModel::from(with(|s| s.menu()).unwrap_or_default())));
    on!(on_act, |s, action| s.act(action));
    on!(on_undo, |s| s.undo());
    on!(on_restore_deleted, |s, row| s.restore_row(row.max(0) as usize));
    on!(on_set_keep_deleted, |s, hours| s.set_keep_deleted(hours.max(1) as u32));
    on!(on_dialog_done, |s, accepted| s.dialog_done(accepted));
    on!(on_set_on_disk, |s, on| s.set_on_disk(on));
    on!(on_set_always_fast, |s, on| s.set_always_fast(on));
    on!(on_set_check_updates, |s, on| s.set_check_updates(on));
    on!(on_set_effects, |s, on| s.set_effects(on));
    on!(on_set_sounds, |s, on| s.set_sounds(on));
    on!(on_update_action, |s| s.update_action());
    on!(on_open_link, |_s, which| open_link(&which));
    let weak = window.as_weak();
    app.on_close_window(move || {
        // Not inside `with`: closing saves the window through the state.
        if let Some(window) = weak.upgrade() {
            window.window().dispatch_event(slint::platform::WindowEvent::CloseRequested);
        }
    });
    app.on_key(|text, ctrl, shift| with(|s| s.key(&text, ctrl, shift)).unwrap_or(false));
}

fn pick_folder() {
    let owner = win::hwnd();
    // The dialog disables the window, so it cannot be asked for twice.
    std::thread::spawn(move || {
        if let Some(folder) = win::pick_folder(owner) {
            state::ui(move |s| {
                if s.wants_restart(&folder) {
                    s.restart_elevated(folder, true);
                } else {
                    s.start_scan(folder, true);
                }
            });
        }
    });
}

/// Where the buttons in Settings lead.
const LINKS: [(&str, &str); 3] = [
    ("discord", "https://discord.gg/AxVB3JEEbJ"),
    ("github", "https://github.com/SanderNL10/Loft"),
    ("sourceforge", "https://sourceforge.net/projects/loft/"),
];

fn open_link(which: &str) {
    let Some((_, url)) = LINKS.iter().find(|link| link.0 == which) else { return };
    // Explorer opens it as the signed-in user, also from an elevated window.
    let explorer = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into())).join("explorer.exe");
    let _ = std::process::Command::new(explorer).arg(url).spawn();
}
