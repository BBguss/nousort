//! The app: a Win32 message loop on the main thread with the hidden
//! controller window (single instance, `nousortctl`), the tray icon, toasts and
//! the settings window (created on demand, one at a time). File work happens on
//! the engine thread and the duplicate-scan thread; the loop only forwards
//! commands and shows state, so it never blocks on them.
//!
//! Rules kept here:
//! - The engine owns `paused_until` and is the only writer of `config.toml`
//!   (after the first-run write, which happens before it starts). Settings
//!   saves go to it as `ConfigChanged`; the page gets its answer when the
//!   engine reports `ConfigSaved`.
//! - Anything that removes files asks first with a dialog in the settings
//!   window. The action waits here behind a one-time random nonce (see
//!   [`nousort_core::PendingConfirms`]); only the page echoing that nonce
//!   (once, within two minutes) releases it, and the engine still deletes
//!   permanently only when the command says it was confirmed.
//! - The engine is never joined on this thread: on quit (or Windows logging
//!   off) it gets `Quit` and a bounded wait on a helper thread.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use nousort_core::editor::{check_draft, test_name};
use nousort_core::lanes::{Done, Lanes};
use nousort_core::request::{self, Gather};
use nousort_core::thumbs::Cache;
use nousort_core::{
    i18n, scan_due, statefile, tr, Appearance, Category, Config, ConfirmError, KnownFolder, Opened, PathSpec,
    PendingConfirms, RemoveMode, ReviewQueue, Rule, ScanSchedule, ScanTries, Settings,
};
use serde_json::{json, Value};
use windows::core::{w, HSTRING};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Globalization::GetUserDefaultLocaleName;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::*;
use wry::WebContext;

use crate::engine::{self, EngineCmd, EngineEvent, EngineHandle, EngineOptions, PickedFile, StateSnapshot};
use crate::instance::{self, Command};
use crate::scan::{self, CachedFile, Phase, ScanEvent, ScanHandle};
use crate::settings::{self, SettingsWindow};
use crate::toast::{self, Toast, Toaster};
use crate::tray::{Tray, TrayAction, TrayView};
use crate::util::{random16, Hwnd};
use crate::{autostart, folders, known, look, paths, shellmenu, thumbnail, ui};

mod features;

/// Longest wait for window messages before the loop looks at the engine again.
const POLL: Duration = Duration::from_millis(100);
const TICK: Duration = Duration::from_secs(1);
/// How often removed files are taken out of the duplicate-scan result.
const PRUNE_EVERY: Duration = Duration::from_secs(1);
/// How long quitting waits for the engine to save its state.
const QUIT_WAIT: Duration = Duration::from_secs(3);
/// Largest rules file `rules_import` reads.
const RULES_FILE_MAX: u64 = 1024 * 1024;
/// Scheduled scans are looked at this often.
const SCHEDULE_EVERY: Duration = Duration::from_secs(600);
/// Files listed by name in a confirm dialog.
const DIALOG_FILES: usize = 4;

fn now_unix() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

// ---------------------------------------------------------------- controller window

thread_local! {
    static COMMANDS: RefCell<Vec<Command>> = const { RefCell::new(Vec::new()) };
    /// Files and folders to sort once, from another nousort process.
    static TO_SORT: RefCell<Gather> = RefCell::new(Gather::default());
    /// Nothing is taken from other processes any more ([`instance::hand_over`]).
    static QUITTING: Cell<bool> = const { Cell::new(false) };
    /// The `nousortctl status` reply, kept current by the loop.
    static STATUS: RefCell<String> = RefCell::new(tr!("nousort is starting", "nousort sedang dimulai"));
    /// The running engine. Kept here (not in [`App`]) so the window procedure
    /// can stop it during WM_ENDSESSION.
    static ENGINE: RefCell<Option<EngineHandle>> = const { RefCell::new(None) };
    /// A drive was added or removed (WM_DEVICECHANGE).
    static DRIVES_CHANGED: Cell<bool> = const { Cell::new(false) };
}

/// Sort these files and folders once, together with those other nousort
/// processes send at the same time.
pub fn sort_soon(paths: Vec<PathBuf>) {
    TO_SORT.with(|q| q.borrow_mut().add(paths, Instant::now()));
}

/// Files that came in just before nousort quits: a new one takes them as soon as
/// this one is gone.
fn pass_on(paths: Vec<PathBuf>) {
    for part in request::command_lines(paths) {
        let n = part.len();
        let started = std::env::current_exe().and_then(|exe| std::process::Command::new(exe).arg("sort").args(part).spawn());
        match started {
            Ok(_) => log::info!("sort once: {n} item(s) passed on to a new nousort"),
            Err(e) => log::error!("sort once: {n} item(s) left out, cannot start nousort again: {e}"),
        }
    }
}

/// Send `Quit` to the engine and wait at most [`QUIT_WAIT`] for it to save
/// its state, on a helper thread (never a join on this thread).
fn stop_engine_bounded() {
    let Some(engine) = ENGINE.with(|e| e.borrow_mut().take()) else { return };
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let spawned = std::thread::Builder::new().name("nousort-quit".into()).spawn(move || {
        drop(engine);
        let _ = done_tx.send(());
    });
    if spawned.is_ok() && done_rx.recv_timeout(QUIT_WAIT).is_err() {
        log::warn!("the engine did not stop within {} s; exiting anyway", QUIT_WAIT.as_secs());
    }
}

unsafe extern "system" fn controller_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_COPYDATA => match instance::decode(l) {
            Some(Command::Status) => {
                let line = STATUS.with(|s| s.borrow().clone());
                match instance::write_status(&line) {
                    Ok(()) => LRESULT(1),
                    Err(e) => {
                        log::warn!("cannot write status reply: {e}");
                        LRESULT(0)
                    }
                }
            }
            Some(c) if c == Command::Quit || !QUITTING.get() => {
                QUITTING.set(c == Command::Quit);
                COMMANDS.with(|q| q.borrow_mut().push(c));
                LRESULT(1)
            }
            _ if QUITTING.get() => LRESULT(0),
            _ => match instance::decode_paths(l) {
                Some(paths) => {
                    sort_soon(paths);
                    LRESULT(1)
                }
                None => LRESULT(0),
            },
        },
        WM_ENDSESSION if w.0 != 0 => {
            // Windows may end the process as soon as this returns: stop the
            // engine here (bounded), then let the loop finish normally.
            log::info!("session ending");
            QUITTING.set(true);
            let left = TO_SORT.with(|q| q.borrow_mut().rest()).len();
            if left > 0 {
                log::warn!("sort once: {left} item(s) left out");
            }
            stop_engine_bounded();
            toast::unregister_sandbox();
            log::logger().flush();
            COMMANDS.with(|q| q.borrow_mut().push(Command::Quit));
            LRESULT(0)
        }
        WM_DEVICECHANGE => {
            DRIVES_CHANGED.with(|c| c.set(true));
            DefWindowProcW(hwnd, msg, w, l)
        }
        // Only wakes the loop; the clicks are queued in `toast`.
        toast::WM_TOAST => LRESULT(0),
        _ => DefWindowProcW(hwnd, msg, w, l),
    }
}

fn create_controller() -> windows::core::Result<HWND> {
    unsafe {
        let hinstance: HINSTANCE = GetModuleHandleW(None)?.into();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(controller_proc),
            hInstance: hinstance,
            lpszClassName: instance::controller_class(),
            ..Default::default()
        };
        RegisterClassExW(&wc);
        // A hidden top-level window (not message-only) so WM_ENDSESSION reaches it.
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            instance::controller_class(),
            w!("nousort controller"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinstance),
            None,
        )
    }
}

// ---------------------------------------------------------------- config

fn system_locale() -> String {
    let mut buf = [0u16; 85];
    let n = unsafe { GetUserDefaultLocaleName(&mut buf) };
    if n <= 1 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..(n - 1) as usize])
}

pub fn apply_language(config: &Config) {
    i18n::set(config.settings.language.resolve(&system_locale()));
}

/// Load `config.toml`; first run (or an unreadable file with no usable
/// backup) writes the first-run defaults. Notes for the user go to `notes`.
pub fn load_config(notes: &mut Vec<String>) -> Config {
    let path = paths::config_file();
    let (config, how, failed) = Config::open(&path, || ui::first_run_config(now_unix(), paths::is_sandbox()));
    match how {
        Opened::Main => {}
        Opened::FirstRun => log::info!("first run: writing default config to {}", path.display()),
        Opened::Backup { aside } => {
            log::warn!("config.toml unreadable, using config.toml.bak");
            notes.push(tr!(
                "config.toml could not be read; the previous settings (config.toml.bak) are in use",
                "config.toml tidak dapat dibaca; pengaturan sebelumnya (config.toml.bak) dipakai"
            ));
            notes.extend(aside.map(|p| kept_as(&p)));
        }
        Opened::Defaults { aside, error } => {
            log::error!("config unreadable ({error}); starting with defaults");
            notes.push(tr!(
                "config.toml could not be read; default settings are in use",
                "config.toml tidak dapat dibaca; pengaturan bawaan dipakai"
            ));
            notes.extend(aside.map(|p| kept_as(&p)));
        }
    }
    if let Some(e) = failed {
        log::error!("cannot write config: {e}");
    }
    config
}

fn kept_as(p: &Path) -> String {
    tr!("The file that could not be read is kept as {}", "File yang tidak dapat dibaca disimpan sebagai {}", p.display())
}

/// `{Downloads}\x` when `path` is inside a known folder, else the literal path.
fn spec_for(path: &Path) -> PathSpec {
    let text = path.to_string_lossy().to_string();
    let lower = text.to_lowercase();
    // Most specific known folder first (Profile contains all the others).
    for k in KnownFolder::ALL {
        let root = known::folder(k).to_string_lossy().trim_end_matches('\\').to_string();
        if root.is_empty() {
            continue;
        }
        let root_l = root.to_lowercase();
        if lower == root_l {
            return PathSpec::known(k, "");
        }
        if lower.starts_with(&format!("{root_l}\\")) {
            return PathSpec::known(k, &text[root.len() + 1..]);
        }
    }
    PathSpec::Absolute(text)
}

// ---------------------------------------------------------------- scan state

#[derive(Default)]
struct ScanView {
    running: bool,
    files: usize,
    phase: Option<Phase>,
    /// Overall progress 0..=100 (100 once a scan has finished).
    percent: u8,
    /// When the running scan started (unix seconds).
    started: Option<i64>,
    groups: Vec<Vec<CachedFile>>,
    time: Option<i64>,
    drives: Vec<PathBuf>,
    error: Option<String>,
}

impl ScanView {
    fn json(&self) -> Value {
        json!({
            "running": self.running,
            "files": self.files,
            "phase": self.phase,
            "step": self.phase.map(|p| p.step()),
            "percent": self.percent,
            "started": self.started,
            "groups": self.groups,
            "time": self.time,
            "drives": self.drives,
            "reclaimable": ui::reclaimable(&self.groups),
            "error": self.error,
        })
    }
}

// ---------------------------------------------------------------- confirmations

/// A removal waiting for the user's answer in the settings window.
#[derive(Debug, Clone)]
enum PendingAction {
    /// Process these Review items: the duplicates in `delete` go permanently,
    /// the old files in `clean_up` to the Recycle Bin.
    Review { paths: Vec<PathBuf>, delete: Vec<PathBuf>, clean_up: Vec<PathBuf> },
    /// Remove these duplicate-scan copies (Recycle Bin or permanent).
    Dupes { pairs: Vec<(PathBuf, PathBuf)>, permanent: bool },
    /// Send these files and empty folders to the Recycle Bin.
    CleanUp { files: Vec<PickedFile>, folders: Vec<PathBuf> },
}

// ---------------------------------------------------------------- app

pub struct App {
    controller: HWND,
    config: Config,
    notes: Vec<String>,
    /// The Review list, kept up with the engine's changes to it.
    review: ReviewQueue,
    /// Revision of the Review list the page has.
    review_pushed: Cell<u64>,
    engine_tx: Sender<EngineCmd>,
    /// Settings saves sent to the engine and not answered yet: number → the
    /// page request to answer (if any).
    saves: HashMap<u64, Option<u64>>,
    next_save: u64,
    /// Slow answers for the page; each knows the request it answers.
    background: Lanes<Result<Value, String>>,
    /// Pictures for Review, shared with the thread that loads them.
    thumbnails: Arc<Mutex<Cache>>,
    /// Something was put back from the History page: say there how it went,
    /// not in a Windows notification.
    answer_in_page: bool,
    /// Drives for the Duplicates screen (refreshed when it opens or a drive
    /// comes or goes, not on every state reply).
    drives: Vec<scan::DriveInfo>,
    events: Receiver<EngineEvent>,
    snapshot: StateSnapshot,
    web_ctx: Rc<RefCell<WebContext>>,
    settings: Option<SettingsWindow>,
    ipc: Rc<RefCell<Vec<String>>>,
    /// Section to show once the page asks for its state.
    pending_section: Option<String>,
    tray: Option<Tray>,
    toaster: Toaster,
    scan: Option<ScanHandle>,
    scan_rx: Option<Receiver<ScanEvent>>,
    scan_view: ScanView,
    /// Files that are gone (see [`ui::removed_path`]) and may still be in `scan_view`.
    removed: HashSet<String>,
    pruned: Instant,
    scan_tries: ScanTries,
    /// The scan was started by the schedule or the CLI (toast when done).
    scan_toast: bool,
    /// Open Review when the current Tidy up finds files waiting.
    tidy_opens_review: bool,
    /// Removals waiting for the page to echo their nonce.
    confirms: PendingConfirms<PendingAction>,
    /// A confirm dialog to show once the settings page asks for its state.
    pending_dialog: Option<Value>,
    /// Start of the monotonic clock the confirmations use.
    started: Instant,
    quit: bool,
    next_tick: Instant,
    next_schedule: Instant,
}

impl App {
    pub fn new() -> Result<App, String> {
        let controller = create_controller().map_err(|e| format!("controller window: {e}"))?;
        let mut notes = Vec::new();
        let config = load_config(&mut notes);
        apply_language(&config);
        // Folders from an older version (or edited by hand) stay watched, but
        // the user should know.
        for f in &config.folders {
            if let Some(problem) = Self::folder_problem(&f.path.resolve(&known::folder), &config.settings) {
                log::warn!("unsafe watched folder: {problem}");
                notes.push(tr!(
                    "Please remove this watched folder: {problem}",
                    "Sebaiknya hapus folder yang dipantau ini: {problem}"
                ));
            }
        }
        // Keep the Run key in line with the setting (never written in the sandbox).
        if let Err(e) = autostart::sync(config.settings.autostart) {
            log::warn!("autostart: {e}");
        }
        if let Err(e) = shellmenu::sync(config.settings.explorer_menu) {
            log::warn!("Explorer menu: {e}");
        }
        let (tx, events) = mpsc::channel();
        let engine = engine::start(config.clone(), EngineOptions::default(), tx);
        let engine_tx = engine.sender();
        ENGINE.with(|e| *e.borrow_mut() = Some(engine));
        let _ = std::fs::create_dir_all(paths::webview_dir());
        let web_ctx = Rc::new(RefCell::new(WebContext::new(Some(paths::webview_dir()))));
        let icon = paths::local_dir().join("nousort.png");
        if std::fs::metadata(&icon).map(|m| m.len() as usize != crate::ui_server::LOGO_PNG.len()).unwrap_or(true) {
            let _ = std::fs::create_dir_all(paths::local_dir());
            let _ = std::fs::write(&icon, crate::ui_server::LOGO_PNG);
        }
        let toaster = Toaster::new(controller, &icon);
        let mut scan_view = ScanView::default();
        if let Some(cache) = scan::load_cache() {
            // An older result may list copies in system, hidden or project
            // folders, which the scan now skips: drop those groups.
            scan_view.groups = scan::safe_groups(&cache.drives, cache.groups);
            scan_view.time = Some(cache.time);
            scan_view.drives = cache.drives;
        }
        let snapshot = StateSnapshot { paused_until: config.paused_until, ..StateSnapshot::default() };
        let mut app = App {
            controller,
            config,
            notes,
            review: ReviewQueue::new(),
            review_pushed: Cell::new(0),
            engine_tx,
            saves: HashMap::new(),
            next_save: 1,
            background: Lanes::new(),
            thumbnails: Arc::new(Mutex::new(thumbnail::cache())),
            answer_in_page: false,
            drives: scan::list_drives(),
            events,
            snapshot,
            web_ctx,
            settings: None,
            ipc: Rc::new(RefCell::new(Vec::new())),
            pending_section: None,
            tray: None,
            toaster,
            scan: None,
            scan_rx: None,
            scan_view,
            removed: HashSet::new(),
            pruned: Instant::now(),
            scan_tries: std::fs::read(paths::schedule_file())
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok())
                .unwrap_or_default(),
            scan_toast: false,
            tidy_opens_review: false,
            confirms: PendingConfirms::new(),
            pending_dialog: None,
            started: Instant::now(),
            quit: false,
            next_tick: Instant::now(),
            next_schedule: Instant::now() + SCHEDULE_EVERY,
        };
        app.tray = match Tray::new(app.tray_view()) {
            Ok(t) => Some(t),
            Err(e) => {
                log::error!("tray: {e}");
                None
            }
        };
        app.update_status();
        Ok(app)
    }

    // ------------------------------------------------------------ helpers

    fn send_engine(&self, cmd: EngineCmd) {
        if self.engine_tx.send(cmd).is_err() {
            log::error!("the engine has stopped");
        }
    }

    fn pause(&mut self, minutes: Option<u32>) {
        // Show the pause right away (the engine's next state confirms it).
        // Saves never carry it: the engine keeps and writes its own value.
        self.snapshot.paused_until = Some(minutes.map_or(i64::MAX, |m| now_unix() + i64::from(m) * 60));
        self.send_engine(EngineCmd::Pause(minutes));
        self.after_local_change();
    }

    fn resume(&mut self) {
        self.snapshot.paused_until = None;
        self.send_engine(EngineCmd::Resume);
        self.after_local_change();
    }

    fn after_local_change(&mut self) {
        self.update_status();
        self.refresh_tray(true);
        self.push_engine();
    }

    fn tray_view(&self) -> TrayView {
        let now = now_unix();
        TrayView {
            status: ui::tray_status(&self.snapshot, now),
            review: self.snapshot.review_count,
            paused_until: self.snapshot.paused_until.filter(|&t| t > now),
            autostart: self.config.settings.autostart,
        }
    }

    fn refresh_tray(&mut self, force: bool) {
        let view = self.tray_view();
        if let Some(t) = self.tray.as_mut() {
            t.update(view, force);
        }
    }

    fn update_status(&self) {
        let line = ui::status_line(&self.snapshot, now_unix());
        STATUS.with(|s| *s.borrow_mut() = line);
    }

    fn parent(&self) -> HWND {
        self.settings.as_ref().map_or(self.controller, |s| s.hwnd)
    }

    /// Seconds on a clock that never goes back (for confirmation expiry).
    fn mono_now(&self) -> i64 {
        self.started.elapsed().as_secs() as i64
    }

    /// Park `action` behind a fresh nonce and return the dialog for the page
    /// (`dialog` plus the nonce).
    fn ask(&mut self, action: PendingAction, mut dialog: Value) -> Result<Value, String> {
        let random = random16().ok_or_else(|| tr!("Could not prepare the confirmation", "Konfirmasi tidak dapat disiapkan"))?;
        let now = self.mono_now();
        let nonce = self.confirms.issue(random, action, now);
        dialog["nonce"] = json!(nonce);
        Ok(dialog)
    }

    /// Show a confirm dialog in the settings window, opening it (at
    /// `section`) if needed: for actions started from a toast or the tray.
    fn show_dialog(&mut self, dialog: Value, section: &str) {
        if let Some(s) = &self.settings {
            s.send(&format!("window.nousort && window.nousort.show({})", json!(section)));
            s.send(&format!("window.nousort && window.nousort.confirm({dialog})"));
            s.focus();
        } else {
            self.pending_dialog = Some(dialog);
            self.open_settings(Some(section));
        }
    }

    /// The page's answer to a confirm dialog: `nonce` must be the one issued
    /// for the action, unused and not expired. `recycle` = "Use the Recycle
    /// Bin instead" (permanent mode only).
    fn confirm_action(&mut self, nonce: &str, recycle: bool) -> Result<Value, String> {
        let now = self.mono_now();
        let action = self.confirms.consume(nonce, now).map_err(|e| match e {
            ConfirmError::Expired => tr!(
                "This confirmation has expired. Nothing was removed; please try again.",
                "Konfirmasi ini sudah kedaluwarsa. Tidak ada yang dihapus; silakan coba lagi."
            ),
            ConfirmError::Unknown => tr!(
                "This confirmation is no longer valid. Nothing was removed.",
                "Konfirmasi ini sudah tidak berlaku. Tidak ada yang dihapus."
            ),
        })?;
        match action {
            PendingAction::Review { paths, delete, clean_up } => {
                log::info!("review: {} items confirmed{}", paths.len(), if recycle { " (Recycle Bin instead)" } else { "" });
                let delete = if recycle { Vec::new() } else { delete };
                self.send_engine(EngineCmd::ReviewProcess { paths, delete, clean_up, recycle_instead: recycle });
            }
            PendingAction::CleanUp { files, folders } => {
                log::info!("clean-up of {} file(s) and {} folder(s) confirmed", files.len(), folders.len());
                self.send_engine(EngineCmd::CleanUp { files, folders, confirmed: true });
            }
            PendingAction::Dupes { pairs, permanent } => {
                // The groups may have changed while the dialog was open.
                let pairs = ui::filter_dupe_pairs(&self.scan_view.groups, pairs);
                if pairs.is_empty() {
                    return Err(tr!("These copies are not in the current scan result", "Salinan ini tidak ada di hasil pindai saat ini"));
                }
                log::info!("duplicate removal of {} copies confirmed{}", pairs.len(), if recycle { " (Recycle Bin instead)" } else { "" });
                let delete = if permanent && !recycle { pairs.iter().map(|(p, _)| p.clone()).collect() } else { Vec::new() };
                self.send_engine(EngineCmd::RemoveDuplicates { pairs, delete, recycle_instead: recycle });
            }
        }
        Ok(json!(true))
    }

    /// Why a folder must not be watched (drive root, user folder, system or
    /// project folder), under the settings `s`.
    fn folder_problem(path: &Path, s: &Settings) -> Option<String> {
        folders::watch_problem(path, s).map(|p| ui::watch_problem_text(path, &p))
    }

    fn shell_open(&self, target: &str, params: Option<&str>) {
        unsafe {
            let params = params.map(HSTRING::from);
            ShellExecuteW(
                None,
                w!("open"),
                &HSTRING::from(target),
                params.as_ref().map_or(windows::core::PCWSTR::null(), |p| windows::core::PCWSTR(p.as_ptr())),
                None,
                SW_SHOWNORMAL,
            );
        }
    }

    /// Open a folder, or show a file selected in Explorer. Only local
    /// absolute paths; always `%WINDIR%\explorer.exe`, never a search of PATH.
    fn open_path(&self, path: &Path) -> Result<(), String> {
        if !ui::is_local_absolute(path) {
            return Err(tr!("Not a local path: {}", "Bukan path lokal: {}", path.display()));
        }
        let windir = std::env::var_os("WINDIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        let explorer = windir.join("explorer.exe");
        let explorer = explorer.to_string_lossy();
        if path.is_dir() {
            self.shell_open(&explorer, Some(&format!("\"{}\"", path.display())));
        } else if path.exists() {
            self.shell_open(&explorer, Some(&format!("/select,\"{}\"", path.display())));
        } else if let Some(dir) = path.parent().filter(|d| d.is_dir()) {
            self.shell_open(&explorer, Some(&format!("\"{}\"", dir.display())));
        }
        Ok(())
    }

    // ------------------------------------------------------------ settings window

    fn open_settings(&mut self, section: Option<&str>) {
        if let Some(s) = &self.settings {
            if let Some(sec) = section {
                s.send(&format!("window.nousort && window.nousort.show({})", json!(sec)));
            }
            s.focus();
            return;
        }
        self.pending_section = section.map(str::to_string);
        match SettingsWindow::open(&self.web_ctx, self.ipc.clone(), self.light()) {
            Ok(s) => self.settings = Some(s),
            Err(e) => log::error!("settings window: {e}"),
        }
    }

    fn light(&self) -> bool {
        self.config.settings.appearance.is_light(settings::windows_light())
    }

    fn known_json() -> Value {
        let mut m = serde_json::Map::new();
        for k in KnownFolder::ALL {
            m.insert(k.name().to_string(), json!(known::folder(k)));
        }
        Value::Object(m)
    }

    /// Everything the page shows. `full`: a page that has nothing yet asks.
    fn state_json(&mut self, full: bool) -> Value {
        let resolve = |s: &PathSpec| s.resolve(&known::folder);
        let folders: Vec<PathBuf> = self.config.folders.iter().map(|f| resolve(&f.path)).collect();
        let dests: Vec<Option<PathBuf>> = self.config.rules.iter().map(|r| r.dest.as_ref().map(resolve)).collect();
        // One-click suggestions for "Add folder" (spec): Screenshots and Captures, if they exist.
        let suggestions: Vec<Value> = [(KnownFolder::Pictures, "Screenshots"), (KnownFolder::Videos, "Captures")]
            .into_iter()
            .map(|(k, rest)| (PathSpec::known(k, rest), known::folder(k).join(rest)))
            .filter(|(_, p)| p.is_dir() && !folders.iter().any(|f| ui::same_path(f, p)))
            .map(|(s, p)| json!({ "spec": s, "path": p }))
            .collect();
        json!({
            "version": env!("CARGO_PKG_VERSION"),
            "lang": i18n::current(),
            "section": self.pending_section.take(),
            "config": self.config,
            "resolved": { "folders": folders, "dests": dests },
            "known": Self::known_json(),
            "engine": self.engine_json(full),
            "notes": self.notes,
            "tokens": nousort_core::KNOWN_TOKENS,
            "sandbox": paths::is_sandbox(),
            "paths": { "config": paths::config_file(), "log": paths::log_file() },
            "suggestions": suggestions,
            "drives": self.drives,
            "scan": self.scan_view.json(),
            "dialog": self.pending_dialog.take(),
            "categories": Category::ALL.iter().map(|c| json!({ "id": c, "exts": c.extensions() })).collect::<Vec<_>>(),
        })
    }

    fn push(&self, script: String) {
        if let Some(s) = &self.settings {
            s.send(&script);
        }
    }

    /// The engine state for the page: with the whole Review list when `full`,
    /// else with what changed in it since the page last got it.
    fn engine_json(&self, full: bool) -> Value {
        let mut v = json!(self.snapshot);
        let has = self.review_pushed.replace(self.review.rev());
        self.review.add_to(&mut v, if full { 0 } else { has });
        v
    }

    fn push_engine(&self) {
        if self.settings.is_some() {
            self.push(format!("window.nousort && window.nousort.onState({})", json!({ "engine": self.engine_json(false) })));
        }
    }

    fn push_full_state(&mut self) {
        if self.settings.is_some() {
            let state = self.state_json(false);
            self.push(format!("window.nousort && window.nousort.onState({state})"));
        }
    }

    fn push_scan(&self) {
        if self.settings.is_some() {
            self.push(format!("window.nousort && window.nousort.onScan({})", self.scan_view.json()));
        }
    }

    // ------------------------------------------------------------ settings and commands

    /// Settings from the page (or the tray): checked here, then handed to the
    /// engine, which saves them (it is the only writer of `config.toml`) and
    /// answers with `ConfigSaved`; `reply` is the page request to answer then.
    fn save_config(&mut self, incoming: Config, reply: Option<u64>) -> Result<(), String> {
        nousort_core::check_rules(&incoming.rules, &self.config.rules).map_err(ui::rule_problem_text)?;
        // The pause in the merged copy only feeds the page; the engine keeps its own.
        let merged = ui::merge_settings(incoming, &self.config, self.snapshot.paused_until, now_unix());
        for f in ui::folders_to_check(&merged, &self.config) {
            if let Some(problem) = Self::folder_problem(&f.path.resolve(&known::folder), &merged.settings) {
                return Err(problem);
            }
        }
        if merged.settings.autostart != self.config.settings.autostart {
            autostart::set(merged.settings.autostart)?;
        }
        if merged.settings.explorer_menu != self.config.settings.explorer_menu {
            shellmenu::sync(merged.settings.explorer_menu)?;
        }
        let seq = self.next_save;
        self.next_save += 1;
        if self.engine_tx.send(EngineCmd::ConfigChanged(merged.clone(), seq)).is_err() {
            return Err(tr!("nousort is stopping; the settings were not saved", "nousort sedang berhenti; pengaturan tidak disimpan"));
        }
        self.saves.insert(seq, reply);
        let language_changed = merged.settings.language != self.config.settings.language;
        let appearance_changed = merged.settings.appearance != self.config.settings.appearance;
        self.config = merged;
        if let Some(s) = self.settings.as_ref().filter(|_| appearance_changed) {
            s.set_light(self.light());
        }
        if language_changed {
            apply_language(&self.config);
            if let Err(e) = shellmenu::sync(self.config.settings.explorer_menu) {
                log::warn!("Explorer menu: {e}");
            }
        }
        self.update_status();
        self.refresh_tray(language_changed);
        Ok(())
    }

    /// The engine's answer to a settings save.
    fn on_config_saved(&mut self, seq: u64, error: Option<String>) {
        let reply = self.saves.remove(&seq).flatten();
        if let Some(e) = &error {
            log::error!("settings not saved: {e}");
        }
        match (reply, error) {
            (Some(id), None) => {
                let state = self.state_json(false);
                self.push(format!("window.nousort && window.nousort.onReply({id}, true, {state})"));
            }
            (Some(id), Some(e)) => self.push(format!("window.nousort && window.nousort.onReply({id}, false, {})", json!(e))),
            (None, Some(e)) => self.push(format!(
                "window.nousort && window.nousort.onToast({})",
                json!(tr!("Settings could not be saved: {e}", "Pengaturan tidak dapat disimpan: {e}"))
            )),
            (None, None) => {}
        }
    }

    /// Process Review items. If any would be deleted permanently, or cleaned
    /// up, nothing happens yet: the answer is `{confirm: dialog}` and the page
    /// asks. `clean_up` in it: how many old files go to the Recycle Bin.
    fn review_process(&mut self, paths: Vec<PathBuf>) -> Result<Value, String> {
        let deleted = ui::permanent_delete_files(self.config.settings.remove, self.review.iter(), &paths);
        let old = ui::clean_up_files(self.review.iter(), &paths);
        if !deleted.is_empty() || !old.is_empty() {
            let only_paths = |files: &[(PathBuf, u64)]| files.iter().map(|f| f.0.clone()).collect::<Vec<_>>();
            let action = PendingAction::Review { paths, delete: only_paths(&deleted), clean_up: only_paths(&old) };
            let clean_up = old.len();
            let (kind, permanent, files) = if deleted.is_empty() { ("cleanup", false, old) } else { ("review", true, deleted) };
            let mut dialog = json!({
                "kind": kind,
                "permanent": permanent,
                "files": files.len(),
                "folders": 0,
                "clean_up": clean_up,
                "bytes": files.iter().map(|f| f.1).sum::<u64>(),
            });
            dialog["list"] = ui::dialog_files(&files, DIALOG_FILES);
            return Ok(json!({ "confirm": self.ask(action, dialog)? }));
        }
        if !paths.is_empty() {
            self.send_engine(EngineCmd::ReviewProcess { paths, delete: Vec::new(), clean_up: Vec::new(), recycle_instead: false });
        }
        Ok(json!(true))
    }

    /// "Move all" on a toast: processes the checked Review items, showing
    /// the confirm dialog in the settings window when one is needed.
    fn move_all(&mut self) {
        let paths: Vec<PathBuf> = self.review.iter().filter(|i| i.checked).map(|i| i.path.clone()).collect();
        match self.review_process(paths) {
            Ok(v) => {
                if let Some(dialog) = v.get("confirm").cloned() {
                    self.show_dialog(dialog, "review");
                }
            }
            Err(e) => log::error!("move all: {e}"),
        }
    }

    /// Remove copies picked on the Duplicates screen. Only pairs from the
    /// current scan result are accepted (see [`ui::filter_dupe_pairs`]).
    /// Always asks first: the answer is `{confirm: dialog}`.
    fn dupes_remove(&mut self, pairs: Vec<(PathBuf, PathBuf)>) -> Result<Value, String> {
        if pairs.is_empty() {
            return Ok(Value::Null);
        }
        let asked = pairs.len();
        let pairs = ui::filter_dupe_pairs(&self.scan_view.groups, pairs);
        if pairs.len() != asked {
            log::warn!("dupes_remove: {} of {asked} pairs dropped (not from the current scan)", asked - pairs.len());
        }
        if pairs.is_empty() {
            return Err(tr!("These copies are not in the current scan result", "Salinan ini tidak ada di hasil pindai saat ini"));
        }
        let permanent = self.config.settings.remove == RemoveMode::Permanent;
        let (groups, files, bytes) = ui::dupe_summary(&self.scan_view.groups, &pairs);
        let mut dialog = json!({ "kind": "dupes", "permanent": permanent, "groups": groups, "files": files, "bytes": bytes });
        dialog["list"] = ui::dialog_files(&ui::dupe_files(&self.scan_view.groups, &pairs), DIALOG_FILES);
        Ok(json!({ "confirm": self.ask(PendingAction::Dupes { pairs, permanent }, dialog)? }))
    }

    fn tidy(&mut self, open_review: bool) {
        self.tidy_opens_review = open_review;
        self.send_engine(EngineCmd::Tidy);
    }

    /// Sort these files and folders once, without watching them.
    fn sort_once(&self, paths: Vec<PathBuf>) {
        if !paths.is_empty() {
            log::info!("sort {} item(s) once", paths.len());
            self.send_engine(EngineCmd::SortOnce(paths));
        }
    }

    fn start_scan(&mut self, drives: Vec<PathBuf>, toast: bool) {
        if self.scan_view.running {
            return;
        }
        let drives = if drives.is_empty() {
            scan::list_drives().into_iter().filter(|d| d.kind == scan::DriveKind::Fixed).map(|d| d.root).collect()
        } else {
            drives
        };
        log::info!("duplicate scan of {drives:?}");
        let (tx, rx) = mpsc::channel();
        let opts = scan::ScanOptions::from_settings(&self.config.settings);
        self.scan = Some(scan::start(drives.clone(), opts, tx));
        self.scan_rx = Some(rx);
        self.scan_toast = toast;
        self.scan_view.running = true;
        self.scan_view.files = 0;
        self.scan_view.phase = Some(Phase::Walking { dirs_done: 0, dirs_left: 0 });
        self.scan_view.percent = 0;
        self.scan_view.started = Some(now_unix());
        self.scan_view.drives = drives;
        self.scan_view.error = None;
        self.push_scan();
    }

    fn cancel_scan(&mut self) {
        if let Some(s) = &self.scan {
            s.cancel();
        }
    }

    fn rules_export(&self, rules: Vec<Rule>) -> Result<Value, String> {
        let dialog = rfd::FileDialog::new()
            .set_title(tr!("Export rules", "Ekspor aturan"))
            .set_file_name("nousort-rules.json")
            .add_filter("JSON", &["json"])
            .set_parent(&Hwnd(self.parent()));
        let Some(path) = dialog.save_file() else { return Ok(Value::Null) };
        let text = serde_json::to_string_pretty(&json!({ "rules": rules })).map_err(|e| e.to_string())?;
        std::fs::write(&path, text).map_err(|e| e.to_string())?;
        Ok(json!(path))
    }

    fn rules_import(&self) -> Result<Value, String> {
        let dialog = rfd::FileDialog::new()
            .set_title(tr!("Import rules", "Impor aturan"))
            .add_filter("JSON", &["json"])
            .set_parent(&Hwnd(self.parent()));
        let Some(path) = dialog.pick_file() else { return Ok(Value::Null) };
        let len = std::fs::metadata(&path).map_err(|e| e.to_string())?.len();
        if len > RULES_FILE_MAX {
            return Err(tr!("The file is too large for a rules file (over 1 MB)", "File terlalu besar untuk file aturan (lebih dari 1 MB)"));
        }
        let text = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
        let v: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        let rules = v.get("rules").cloned().unwrap_or(v);
        let rules: Vec<Rule> = serde_json::from_value(rules).map_err(|e| e.to_string())?;
        Ok(json!(ui::validate_imported_rules(rules, &self.config)?))
    }

    fn handle_ipc(&mut self, raw: &str) {
        let req: Value = match serde_json::from_str(raw) {
            Ok(v) => v,
            Err(e) => {
                log::warn!("ipc: {e}");
                return;
            }
        };
        let id = req.get("id").and_then(Value::as_u64);
        let cmd = req.get("cmd").and_then(Value::as_str).unwrap_or("").to_string();
        if cmd == "save_config" {
            // Answered when the engine reports the save (see `on_config_saved`).
            let result = serde_json::from_value::<Config>(req.get("config").cloned().unwrap_or_default())
                .map_err(|e| e.to_string())
                .and_then(|c| self.save_config(c, id));
            if let Err(e) = result {
                log::warn!("ipc save_config: {e}");
                if let Some(id) = id {
                    self.push(format!("window.nousort && window.nousort.onReply({id}, false, {})", json!(e)));
                }
            }
            return;
        }
        if self.background_command(&cmd, &req, id.unwrap_or_default()) {
            return; // answered from `drain`
        }
        let result = match self.feature_in_background(&cmd, &req, id.unwrap_or_default()) {
            Some(Ok(())) => return,
            Some(Err(e)) => Err(e),
            None => self.feature_command(&cmd, &req).unwrap_or_else(|| self.ipc_command(&cmd, &req)),
        };
        if let Some(id) = id {
            let (ok, payload) = match result {
                Ok(v) => (true, v),
                Err(e) => {
                    log::warn!("ipc {cmd}: {e}");
                    (false, json!(e))
                }
            };
            self.push(format!("window.nousort && window.nousort.onReply({id}, {ok}, {payload})"));
        } else if let Err(e) = result {
            log::warn!("ipc {cmd}: {e}");
        }
    }

    fn review_paths(&self) -> Vec<PathBuf> {
        self.review.iter().map(|i| i.path.clone()).collect()
    }

    /// Commands that take a while: they run on another thread, and the page
    /// gets its answer when they are done. `null` when a newer request of the
    /// same kind took over.
    fn background_command(&mut self, cmd: &str, args: &Value, id: u64) -> bool {
        match cmd {
            "rule_plan" => {
                let config = self.config.clone();
                let review = self.review_paths();
                let (rules, index) = (args["rules"].clone(), args["index"].as_u64().unwrap_or(0) as usize);
                self.background.replace("plan", id, move |stop| {
                    let rules: Vec<Rule> = serde_json::from_value(rules).map_err(|e| e.to_string())?;
                    Ok(json!(look::try_rule(&config, &rules, index, &review, stop)))
                });
            }
            _ => return false,
        }
        true
    }

    fn background_done(&mut self) {
        for Done { tag, answer } in self.background.done() {
            let (ok, payload) = match answer {
                Some(Ok(v)) => (true, v),
                Some(Err(e)) => (false, json!(e)),
                None => (true, Value::Null),
            };
            self.push(format!("window.nousort && window.nousort.onReply({tag}, {ok}, {payload})"));
        }
    }

    fn ipc_command(&mut self, cmd: &str, args: &Value) -> Result<Value, String> {
        let path_arg = |k: &str| args.get(k).and_then(Value::as_str).map(PathBuf::from);
        let paths_arg = |k: &str| -> Vec<PathBuf> {
            args.get(k)
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).map(PathBuf::from).collect())
                .unwrap_or_default()
        };
        match cmd {
            "get_state" => Ok(self.state_json(true)),
            "drives" => {
                self.drives = scan::list_drives();
                Ok(json!(self.drives))
            }
            "pick_folder" => {
                let dialog = rfd::FileDialog::new()
                    .set_title(tr!("Choose a folder", "Pilih folder"))
                    .set_parent(&Hwnd(self.parent()));
                // "Add folder" asks with purpose = watch: refuse unsafe folders right away.
                let watch = args.get("purpose").and_then(Value::as_str) == Some("watch");
                Ok(match dialog.pick_folder() {
                    Some(p) => {
                        if let Some(problem) = Self::folder_problem(&p, &self.config.settings).filter(|_| watch) {
                            return Err(problem);
                        }
                        json!({ "path": p, "spec": spec_for(&p) })
                    }
                    None => Value::Null,
                })
            }
            "test_rule" => {
                let name = args.get("name").and_then(Value::as_str).unwrap_or("").trim().to_string();
                let rules: Vec<Rule> = match args.get("rules") {
                    Some(r) if !r.is_null() => serde_json::from_value(r.clone()).map_err(|e| e.to_string())?,
                    _ => self.config.rules.clone(),
                };
                if name.is_empty() {
                    return Ok(Value::Null);
                }
                let test = test_name(&rules, &name, now_unix(), &look::NameOnly);
                let resolved = test.hit.as_ref().and_then(|h| h.dest.as_ref()).map(|d| d.resolve(&known::folder));
                Ok(json!({ "maybe": test.maybe, "hit": test.hit, "resolved": resolved }))
            }
            // `null`: the rule may be saved as it is.
            "rule_check" => Ok(json!(check_draft(&args["rule"], &self.config.rules).err())),
            "review_skip" => {
                self.send_engine(EngineCmd::ReviewSkip(paths_arg("paths")));
                Ok(Value::Null)
            }
            "review_set_dest" => {
                let dest = path_arg("dest").unwrap_or_default();
                if !ui::is_local_absolute(&dest) {
                    return Err(tr!("The destination must be a full local folder path", "Tujuan harus path folder lokal yang lengkap"));
                }
                for path in paths_arg("paths") {
                    self.send_engine(EngineCmd::ReviewSetDest(path, dest.clone()));
                }
                Ok(Value::Null)
            }
            "scan_start" => {
                let drives = paths_arg("drives");
                if drives.is_empty() {
                    return Err(tr!("Choose at least one drive", "Pilih minimal satu drive"));
                }
                self.start_scan(drives, false);
                Ok(Value::Null)
            }
            "scan_cancel" => {
                self.cancel_scan();
                Ok(Value::Null)
            }
            "dupes_remove" => self.dupes_remove(ui::parse_pairs(args)),
            "confirm_action" => {
                let nonce = args.get("nonce").and_then(Value::as_str).unwrap_or("");
                let recycle = args.get("recycle").and_then(Value::as_bool).unwrap_or(false);
                self.confirm_action(nonce, recycle)
            }
            "confirm_cancel" => {
                if let Some(nonce) = args.get("nonce").and_then(Value::as_str) {
                    self.confirms.cancel(nonce);
                }
                Ok(Value::Null)
            }
            "undo" => {
                self.send_engine(EngineCmd::Undo);
                Ok(Value::Null)
            }
            "job_stop" => {
                self.send_engine(EngineCmd::Stop);
                Ok(Value::Null)
            }
            "tidy" => {
                self.tidy(true);
                Ok(Value::Null)
            }
            "pause" => {
                let minutes = args.get("minutes").and_then(Value::as_u64).map(|m| m.min(u64::from(u32::MAX)) as u32);
                self.pause(minutes);
                Ok(Value::Null)
            }
            "resume" => {
                self.resume();
                Ok(Value::Null)
            }
            "open_log" => {
                let log = paths::log_file();
                if log.exists() {
                    self.shell_open(&log.to_string_lossy(), None);
                } else {
                    self.open_path(&paths::log_dir())?;
                }
                Ok(Value::Null)
            }
            "open_path" => {
                if let Some(p) = path_arg("path") {
                    self.open_path(&p)?;
                }
                Ok(Value::Null)
            }
            "rules_export" => {
                let rules: Vec<Rule> = match args.get("rules") {
                    Some(r) if !r.is_null() => serde_json::from_value(r.clone()).map_err(|e| e.to_string())?,
                    _ => self.config.rules.clone(),
                };
                self.rules_export(rules)
            }
            "rules_import" => self.rules_import(),
            other => Err(format!("unknown command: {other}")),
        }
    }

    fn handle_command(&mut self, c: Command) {
        log::info!("command: {}", c.encode());
        match c {
            Command::Settings => self.open_settings(None),
            Command::Tidy => self.tidy(false),
            Command::Pause(m) => self.pause(m),
            Command::Resume => self.resume(),
            Command::Scan => self.start_scan(Vec::new(), true),
            Command::Undo(None) => self.send_engine(EngineCmd::Undo),
            Command::Undo(Some(session)) => self.send_engine(EngineCmd::PutBackSession(session)),
            Command::Quit => self.quit = true,
            Command::Status => {}
        }
    }

    fn handle_tray(&mut self, a: TrayAction) {
        let paused = self.snapshot.paused_until.filter(|&t| t > now_unix());
        match a {
            TrayAction::Open => self.open_settings(None),
            TrayAction::Review => self.open_settings(Some("review")),
            TrayAction::Tidy => self.tidy(true),
            TrayAction::Scan => self.open_settings(Some("dupes")),
            TrayAction::Undo => self.send_engine(EngineCmd::Undo),
            TrayAction::Pause1h => match paused {
                Some(t) if t != i64::MAX => self.resume(),
                _ => self.pause(Some(60)),
            },
            TrayAction::PauseUntilResumed => match paused {
                Some(i64::MAX) => self.resume(),
                _ => self.pause(None),
            },
            TrayAction::ToggleAutostart => {
                let mut c = self.config.clone();
                c.settings.autostart = !c.settings.autostart;
                if let Err(e) = self.save_config(c, None) {
                    log::error!("autostart: {e}");
                }
                self.push_full_state();
            }
            TrayAction::Quit => self.quit = true,
        }
        self.refresh_tray(true);
    }

    fn handle_toast_click(&mut self, arg: &str) {
        log::info!("toast click: {arg}");
        if let Some(id) = arg.strip_prefix("undo:") {
            match id.parse() {
                Ok(id) => self.send_engine(EngineCmd::UndoSession(id)),
                Err(_) => log::warn!("bad toast argument {arg}"),
            }
            return;
        }
        match arg {
            "undo" => self.send_engine(EngineCmd::Undo),
            "move_all" => self.move_all(),
            "review" => self.open_settings(Some("review")),
            "dupes" => self.open_settings(Some("dupes")),
            _ => self.open_settings(Some("home")),
        }
    }

    /// Say something the user is waiting for: in the settings window if it is
    /// open, else as a Windows notification.
    fn tell(&mut self, toast: &Toast) {
        if self.settings.is_some() {
            self.push(format!(
                "window.nousort && window.nousort.onToast({})",
                json!({ "title": toast.title, "body": toast.body })
            ));
        } else {
            self.toaster.show(toast);
        }
    }

    fn on_engine_event(&mut self, ev: EngineEvent) {
        match ev {
            EngineEvent::State(mut s) => {
                self.review.apply(std::mem::take(&mut s.review));
                self.snapshot = s;
                self.update_status();
                self.refresh_tray(false);
                self.push_engine();
            }
            EngineEvent::Activity(a) => self.removed.extend(ui::removed_path(&a)),
            EngineEvent::Toast(kind) => {
                if let engine::ToastKind::TidyDone { review, .. } = kind {
                    if std::mem::take(&mut self.tidy_opens_review) && review > 0 {
                        self.open_settings(Some("review"));
                    }
                }
                let undone = matches!(kind, engine::ToastKind::Undone { .. });
                let in_page = undone && std::mem::take(&mut self.answer_in_page) && self.settings.is_some();
                let toast = ui::toast_for(&kind);
                if in_page {
                    self.tell(&toast);
                } else if self.config.settings.notify != nousort_core::Notify::Off {
                    self.toaster.show(&toast);
                }
            }
            EngineEvent::ConfigSaved { seq, error } => self.on_config_saved(seq, error),
        }
    }

    fn on_scan_event(&mut self, ev: ScanEvent) {
        match ev {
            ScanEvent::Progress { files, phase } => {
                self.scan_view.files = files;
                self.scan_view.percent = ui::next_percent(self.scan_view.percent, &phase);
                self.scan_view.phase = Some(phase);
            }
            ScanEvent::Done(groups) => {
                self.scan_view.running = false;
                // Already without groups in skipped folders (the scan drops them).
                self.scan_view.groups = groups
                    .iter()
                    .map(|g| g.iter().map(|c| CachedFile { path: c.path.clone(), size: c.size, modified: c.modified }).collect())
                    .collect();
                self.scan_view.time = Some(now_unix());
                self.scan_view.phase = None;
                self.scan_view.percent = 100;
                self.scan_view.started = None;
                if std::mem::take(&mut self.scan_toast) && self.config.settings.notify != nousort_core::Notify::Off {
                    self.toaster.show(&ui::scan_toast(self.scan_view.groups.len(), ui::reclaimable(&self.scan_view.groups)));
                }
                self.scan = None;
                self.scan_rx = None;
            }
            ScanEvent::Cancelled => {
                self.scan_view.running = false;
                self.scan_view.phase = None;
                self.scan_view.percent = 0;
                self.scan_view.started = None;
                self.scan_toast = false;
                self.scan = None;
                self.scan_rx = None;
            }
        }
        self.push_scan();
    }

    /// Weekly / monthly scans: report only, never remove anything.
    fn scheduled_scan(&mut self) {
        let days = match self.config.settings.scan_schedule {
            ScanSchedule::Off => 0,
            ScanSchedule::Weekly => 7,
            ScanSchedule::Monthly => 30,
        };
        // Before the first scan, count from when nousort started watching.
        let first_watch = self.config.folders.iter().map(|f| f.added_at).filter(|&t| t > 0).min().unwrap_or_else(now_unix);
        let last = self.scan_view.time.unwrap_or(first_watch);
        if self.scan_view.running || !scan_due(last, self.scan_tries.last_try, days, now_unix()) {
            return;
        }
        if crate::power::on_battery() {
            log::debug!("scheduled duplicate scan waits for mains power");
            return;
        }
        log::info!("scheduled duplicate scan");
        // Noted before it starts: a scan that is cancelled or cut off is not
        // started again at once.
        self.scan_tries.last_try = Some(now_unix());
        let saved = serde_json::to_vec(&self.scan_tries)
            .map_err(std::io::Error::other)
            .and_then(|b| statefile::write_atomic(&paths::schedule_file(), &b));
        if let Err(e) = saved {
            log::warn!("cannot save {}: {e}", paths::schedule_file().display());
        }
        self.start_scan(Vec::new(), true);
    }

    fn drain(&mut self) {
        for c in COMMANDS.with(|q| std::mem::take(&mut *q.borrow_mut())) {
            self.handle_command(c);
        }
        if let Some(part) = TO_SORT.with(|q| q.borrow_mut().take(Instant::now())) {
            self.sort_once(part.paths);
            if let Some(why) = part.too_many {
                log::warn!("sort once: {why}");
                self.tell(&ui::too_many_toast(why));
            }
        }
        for ev in settings::take_events() {
            match ev {
                settings::WindowEvent::Resized => {
                    if let Some(s) = &self.settings {
                        s.fit();
                    }
                }
                settings::WindowEvent::SettingsChanged => {
                    if let Some(s) = self.settings.as_ref().filter(|_| self.config.settings.appearance == Appearance::System) {
                        s.set_light(self.light());
                    }
                }
                settings::WindowEvent::Closed => {
                    self.settings = None;
                    self.background = Lanes::new(); // nobody waits for the answers
                    self.thumbnails = Arc::new(Mutex::new(thumbnail::cache()));
                }
            }
        }
        for drag in settings::take_drags() {
            self.push(format!("window.nousort && window.nousort.onFiles({})", json!(drag)));
        }
        let pending: Vec<String> = std::mem::take(&mut *self.ipc.borrow_mut());
        for raw in pending {
            self.handle_ipc(&raw);
        }
        self.background_done();
        let actions = self.tray.as_ref().map(|t| t.poll()).unwrap_or_default();
        for a in actions {
            self.handle_tray(a);
        }
        if DRIVES_CHANGED.with(|c| c.replace(false)) {
            self.drives = scan::list_drives();
            let _ = self.engine_tx.send(EngineCmd::DrivesChanged);
            if self.settings.is_some() {
                self.push(format!("window.nousort && window.nousort.onState({})", json!({ "drives": self.drives })));
            }
        }
        for arg in toast::take_activations() {
            self.handle_toast_click(&arg);
        }
        for _ in 0..1000 {
            match self.events.try_recv() {
                Ok(ev) => self.on_engine_event(ev),
                Err(_) => break,
            }
        }
        // Not for each file: thousands of duplicates can be on their way out.
        if !self.removed.is_empty() && self.pruned.elapsed() >= PRUNE_EVERY {
            self.pruned = Instant::now();
            if ui::prune_groups(&mut self.scan_view.groups, &std::mem::take(&mut self.removed)) {
                self.push_scan();
            }
        }
        let mut scan_events = Vec::new();
        if let Some(rx) = &self.scan_rx {
            while let Ok(ev) = rx.try_recv() {
                scan_events.push(ev);
            }
        }
        // Progress is throttled by the scan; only the latest one matters.
        let n = scan_events.len();
        for (i, ev) in scan_events.into_iter().enumerate() {
            if i + 1 < n && matches!(ev, ScanEvent::Progress { .. }) {
                continue;
            }
            self.on_scan_event(ev);
        }
    }

    fn pump(&mut self) {
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    self.quit = true;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    pub fn run(mut self, open_settings: bool) -> i32 {
        if open_settings {
            self.open_settings(None);
        }
        while !self.quit {
            unsafe {
                MsgWaitForMultipleObjectsEx(None, POLL.as_millis() as u32, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
            }
            self.pump();
            self.drain();
            let now = Instant::now();
            if now >= self.next_tick {
                self.next_tick = now + TICK;
                // Pause expiry shows up in the status line without an engine event.
                self.update_status();
                let mono = self.mono_now();
                self.confirms.prune(mono);
                self.refresh_tray(false);
            }
            if now >= self.next_schedule {
                self.next_schedule = now + SCHEDULE_EVERY;
                self.scheduled_scan();
            }
        }
        self.shutdown();
        0
    }

    fn shutdown(&mut self) {
        log::info!("quitting");
        QUITTING.set(true);
        if let Some(s) = self.settings.take() {
            s.close();
        }
        self.tray = None;
        self.cancel_scan();
        // Never join the engine here: it may be in the middle of hashing a big
        // file. A helper thread drops the handle (Quit + join); wait a bounded time.
        stop_engine_bounded();
        toast::unregister_sandbox();
        unsafe {
            let _ = DestroyWindow(self.controller);
        }
        pass_on(TO_SORT.with(|q| q.borrow_mut().rest()));
        log::logger().flush();
    }
}
