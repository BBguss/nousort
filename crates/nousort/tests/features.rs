//! The 0.2.0 features on real folders: new names, copies, where a file came
//! from, putting back, clean-up, empty folders, sorting once and the dry run.
//! nousort leaves everything below `AppData` alone, so these folders are not in
//! `%TEMP%` but in the public folder (`%PUBLIC%\nousort-test-*`), removed after
//! each test. No test touches the real profile or the registry.
#![cfg(windows)]

use std::cell::RefCell;
use std::fs::{self, File, OpenOptions};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{self, Receiver};
use std::sync::Once;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use nousort::core::hours::{HoldKind, Window};
use nousort::core::plan::Step;
use nousort::core::{
    Action, CleanUp, Config, Conflict, EntryRef, JobKind, JobState, Journal, KeptSet, Mode, PathSpec, RemoveMode, ReviewAction, ReviewQueue, Rule,
    RuleAction, WatchedFolder,
};
use nousort::engine::{self, ActivityResult, EngineCmd, EngineEvent, EngineHandle, EngineOptions, PickedFile, StateSnapshot, ToastKind};
use nousort::preview::{self, Limits};
use nousort::{folders, fsops, look, paths};

// ---------------------------------------------------------------- helpers

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> TempDir {
        static SANDBOX: Once = Once::new();
        SANDBOX.call_once(|| {
            let dir = std::env::temp_dir().join(format!("nousort-test-features-{}", std::process::id()));
            std::env::set_var(paths::SANDBOX_VAR, dir);
        });
        assert!(paths::is_sandbox());
        let public = std::env::var_os("PUBLIC").map(PathBuf::from).expect("PUBLIC");
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let p = public.join(format!("nousort-test-{tag}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&p).unwrap();
        TempDir(fsops::canonical(&p))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(fsops::verbatim(&self.0));
    }
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64
}

/// Text no other file on the drive has (the Recycle Bin is shared).
fn unique(text: &str) -> String {
    format!("{text} {}", SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos())
}

fn write(p: &Path, text: &str) {
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, text).unwrap();
}

fn read(p: &Path) -> String {
    fs::read_to_string(p).unwrap()
}

fn abs(p: &Path) -> PathSpec {
    PathSpec::Absolute(p.to_string_lossy().into_owned())
}

/// When to give up on what takes `secs` at most on a quiet PC. A busy one, or a
/// build server, gets more time; only a test that fails waits for all of it.
fn deadline(secs: u64) -> Instant {
    Instant::now() + Duration::from_secs(secs * 3)
}

fn wait_for(secs: u64, what: &str, mut cond: impl FnMut() -> bool) {
    let end = deadline(secs);
    while !cond() {
        assert!(Instant::now() < end, "timed out after {secs}s waiting for: {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn stays(secs: u64, what: &str, mut cond: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < end {
        assert!(cond(), "no longer true: {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Everything below `dir`, for "nothing was changed".
fn tree(dir: &Path) -> Vec<(PathBuf, u64)> {
    let mut out = Vec::new();
    for e in fs::read_dir(dir).unwrap().filter_map(|e| e.ok()) {
        let m = e.metadata().unwrap();
        out.push((e.path(), if m.is_dir() { 0 } else { m.len() }));
        if m.is_dir() {
            out.extend(tree(&e.path()));
        }
    }
    out.sort();
    out
}

struct Rig {
    tmp: TempDir,
    inbox: PathBuf,
    sorted: PathBuf,
    events: Receiver<EngineEvent>,
    /// The Review list, kept up with the changes in the states.
    list: RefCell<ReviewQueue>,
    last: Option<StateSnapshot>,
    engine: Option<EngineHandle>,
}

impl Rig {
    /// The inbox is watched in Automatic mode; `txt` files go to `sorted\Text`.
    fn start(tag: &str, change: impl FnOnce(&Rig, &mut Config)) -> Rig {
        let tmp = TempDir::new(tag);
        let (inbox, sorted) = (tmp.0.join("inbox"), tmp.0.join("sorted"));
        fs::create_dir_all(&inbox).unwrap();
        let (tx, events) = mpsc::channel();
        let mut rig = Rig { tmp, inbox, sorted, events, list: RefCell::default(), last: None, engine: None };
        let c = rig.config(change);
        rig.engine = Some(engine::start(c, rig.opts(), tx));
        rig
    }

    fn config(&self, change: impl FnOnce(&Rig, &mut Config)) -> Config {
        let mut c = Config::default();
        c.settings.stable_secs = 1;
        c.folders = vec![WatchedFolder { path: abs(&self.inbox), mode: Mode::Automatic, subfolders: false, added_at: now() - 5 }];
        c.rules = vec![Rule { id: 1, exts: vec!["txt".into()], dest: Some(abs(&self.sorted.join("Text"))), ..Rule::default() }];
        change(self, &mut c);
        c
    }

    fn opts(&self) -> EngineOptions {
        let data = self.tmp.0.join("data");
        EngineOptions {
            config_file: None,
            review_file: data.join("review.json"),
            journal_file: data.join("journal.jsonl"),
            kept_file: data.join("kept.json"),
            copied_file: data.join("copied.json"),
            stats_file: data.join("stats.json"),
            known: |_| -> PathBuf { panic!("tests use absolute paths only") },
        }
    }

    fn send(&self, cmd: EngineCmd) {
        assert!(self.engine.as_ref().unwrap().send(cmd));
    }

    /// The next event, if one comes in time. A state has the whole Review list
    /// in `review.added`, not only what changed.
    fn next(&self, wait: Duration) -> Option<EngineEvent> {
        let mut ev = self.events.recv_timeout(wait).ok()?;
        if let EngineEvent::State(s) = &mut ev {
            let mut list = self.list.borrow_mut();
            list.apply(std::mem::take(&mut s.review));
            assert_eq!((list.len(), list.rev()), (s.review_count, s.review_rev), "the changes add up");
            s.review = list.changes_since(0);
        }
        Some(ev)
    }

    fn wait_state(&mut self, secs: u64, what: &str, pred: impl Fn(&StateSnapshot) -> bool) -> StateSnapshot {
        let end = deadline(secs);
        loop {
            if let Some(s) = self.last.as_ref().filter(|s| pred(s)) {
                return s.clone();
            }
            assert!(Instant::now() < end, "timed out after {secs}s waiting for: {what}; last = {:?}", self.last);
            if let Some(EngineEvent::State(s)) = self.next(Duration::from_millis(200)) {
                self.last = Some(s);
            }
        }
    }

    /// Wait for the result of the file at `from`.
    fn result(&mut self, from: &Path) -> ActivityResult {
        self.result_that(from, "any result", |_| true)
    }

    /// Wait until the latest result of the file at `from` is one that `fits`:
    /// the last state may still have the one before.
    fn result_that(&mut self, from: &Path, what: &str, fits: impl Fn(&ActivityResult) -> bool) -> ActivityResult {
        let of = |s: &StateSnapshot| s.recent.iter().find(|a| a.from == from).map(|a| a.result.clone());
        let s = self.wait_state(20, &format!("{what} for {}", from.display()), |s| of(s).is_some_and(|r| fits(&r)));
        of(&s).unwrap()
    }

    /// (restored, failed) of the next undo. Windows alone can take 20 s to bring
    /// the first folder back from the Recycle Bin.
    fn undone(&self) -> (u32, u32) {
        let end = deadline(40);
        while Instant::now() < end {
            if let Some(EngineEvent::Toast(ToastKind::Undone { restored, failed, .. })) = self.next(Duration::from_millis(200)) {
                return (restored, failed);
            }
        }
        panic!("no undo toast");
    }

    fn stop(&mut self) {
        if let Some(e) = self.engine.take() {
            e.shutdown();
        }
    }

    fn journal(&self) -> Journal {
        Journal::load(&self.opts().journal_file).unwrap()
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Left where it is after the user said yes, not because nobody asked.
fn stays_anyway(r: &ActivityResult) -> bool {
    matches!(r, ActivityResult::Skipped(why) if !why.contains("confirmation"))
}

fn process(paths: &[&Path]) -> EngineCmd {
    let paths: Vec<PathBuf> = paths.iter().map(|p| p.to_path_buf()).collect();
    EngineCmd::ReviewProcess { delete: vec![], clean_up: paths.clone(), paths, recycle_instead: false }
}

/// The file as a list would show it now.
fn picked(p: &Path) -> PickedFile {
    let seen = fsops::observe(p).unwrap();
    PickedFile { path: p.to_path_buf(), size: seen.size, modified: seen.modified }
}

fn unmounted_drive() -> Option<PathBuf> {
    (b'D'..=b'Z').rev().map(|c| PathBuf::from(format!("{}:\\", c as char))).find(|p| fsops::drive_missing(p))
}

// ---------------------------------------------------------------- new names

#[test]
fn a_new_name_never_replaces_a_file() {
    let mut rig = Rig::start("rename", |_, c| c.rules[0].rename = Some("report {name}".into()));
    let taken = rig.sorted.join("Text").join("report a.txt");
    write(&taken, "was here first");
    let src = rig.inbox.join("a.txt");
    write(&src, "new one");
    let to = rig.sorted.join("Text").join("report a (2).txt");
    wait_for(20, "moved under a free name", || to.exists());
    assert_eq!((read(&taken).as_str(), read(&to).as_str()), ("was here first", "new one"));

    rig.send(EngineCmd::Undo);
    wait_for(20, "back under the old name", || src.exists());
    assert_eq!(read(&src), "new one");
    assert!(!to.exists());
    assert_eq!(read(&taken), "was here first");
    rig.stop();
}

#[test]
fn a_taken_new_name_can_mean_leave_it() {
    let mut rig = Rig::start("renameskip", |_, c| {
        c.rules[0].rename = Some("fixed".into());
        c.rules[0].conflict = Conflict::Skip;
    });
    let taken = rig.sorted.join("Text").join("fixed.txt");
    write(&taken, "was here first");
    let src = rig.inbox.join("a.txt");
    write(&src, "new one");
    assert!(matches!(rig.result(&src), ActivityResult::Skipped(_)));
    assert_eq!((read(&src).as_str(), read(&taken).as_str()), ("new one", "was here first"));
    rig.stop();
}

#[test]
fn a_renamed_file_waits_while_busy_and_stays_without_the_drive() {
    let Some(drive) = unmounted_drive() else {
        println!("every drive letter is in use; skipped");
        return;
    };
    let mut rig = Rig::start("renamebusy", |_, c| {
        c.rules[0].rename = Some("report {name}".into());
        let lost = Rule { id: 2, exts: vec!["dat".into()], dest: Some(abs(&drive.join("nousort-missing"))), ..c.rules[0].clone() };
        let copy = Rule { id: 3, exts: vec!["log".into()], action: RuleAction::Copy, ..lost.clone() };
        c.rules.extend([lost, copy]);
    });
    let [busy, lost, copy] = ["a.txt", "b.dat", "c.log"].map(|n| rig.inbox.join(n));
    write(&busy, "in use");
    let lock = OpenOptions::new().read(true).write(true).share_mode(0).open(&busy).unwrap();
    write(&lost, "no drive");
    write(&copy, "no drive either");
    stays(6, "all three are still there", || busy.exists() && lost.exists() && copy.exists());
    drop(lock);
    let to = rig.sorted.join("Text").join("report a.txt");
    wait_for(60, "moved once it is free", || to.exists() && !busy.exists());
    assert_eq!(read(&to), "in use");
    assert_eq!((read(&lost).as_str(), read(&copy).as_str()), ("no drive", "no drive either"));
    rig.stop();
}

// ---------------------------------------------------------------- copies

fn copies(c: &mut Config) {
    c.rules[0].action = RuleAction::Copy;
}

#[test]
fn a_copy_rule_copies_once_and_undo_removes_only_the_copy() {
    let mut rig = Rig::start("copy", |_, c| copies(c));
    let src = rig.inbox.join("a.txt");
    let text = unique("copied");
    write(&src, &text);
    let to = rig.sorted.join("Text").join("a.txt");
    wait_for(20, "copied", || to.exists());
    assert_eq!(rig.result(&src), ActivityResult::Copied);
    assert_eq!((read(&src), read(&to)), (text.clone(), text.clone()));
    // Looking at the folder again does not copy it again.
    rig.send(EngineCmd::Tidy);
    stays(4, "one copy", || fs::read_dir(rig.sorted.join("Text")).unwrap().count() == 1);

    rig.send(EngineCmd::Undo);
    assert_eq!(rig.undone(), (1, 0));
    assert!(!to.exists());
    assert_eq!(read(&src), text);
    rig.stop();
    assert_eq!(rig.journal().entries()[0].action, Action::Copied);
}

#[test]
fn the_last_copy_of_a_file_is_never_undone() {
    let mut rig = Rig::start("copylast", |_, c| copies(c));
    let [gone, changed] = ["gone.txt", "changed.txt"].map(|n| rig.inbox.join(n));
    write(&gone, &unique("one"));
    write(&changed, &unique("two"));
    let to = |p: &Path| rig.sorted.join("Text").join(p.file_name().unwrap());
    let (gone_copy, changed_copy) = (to(&gone), to(&changed));
    wait_for(20, "both copied", || gone_copy.exists() && changed_copy.exists());
    let _ = (rig.result(&gone), rig.result(&changed));
    fs::remove_file(&gone).unwrap();
    write(&changed, "edited after the copy was made");
    rig.send(EngineCmd::Undo);
    assert_eq!(rig.undone(), (0, 2));
    assert!(gone_copy.exists() && changed_copy.exists(), "both copies stay");
    rig.stop();
}

#[test]
fn a_copy_never_replaces_a_file() {
    let mut rig = Rig::start("copytaken", |_, c| copies(c));
    let taken = rig.sorted.join("Text").join("a.txt");
    write(&taken, "was here first");
    let src = rig.inbox.join("a.txt");
    let text = unique("new one");
    write(&src, &text);
    let to = rig.sorted.join("Text").join("a (2).txt");
    wait_for(20, "copied under a free name", || to.exists());
    assert_eq!(rig.result(&src), ActivityResult::Copied);
    assert_eq!((read(&taken), read(&to), read(&src)), ("was here first".into(), text.clone(), text.clone()));

    rig.send(EngineCmd::Undo);
    assert_eq!(rig.undone(), (1, 0));
    assert!(!to.exists());
    assert_eq!((read(&taken), read(&src)), ("was here first".into(), text));
    rig.stop();
}

#[test]
fn a_copy_waits_for_a_busy_file() {
    let mut rig = Rig::start("copybusy", |_, c| copies(c));
    let src = rig.inbox.join("a.txt");
    write(&src, "in use");
    let lock = OpenOptions::new().read(true).write(true).share_mode(0).open(&src).unwrap();
    let to = rig.sorted.join("Text").join("a.txt");
    stays(5, "nothing is copied yet", || !to.exists());
    drop(lock);
    wait_for(60, "copied once it is free", || to.exists());
    assert_eq!((read(&src).as_str(), read(&to).as_str()), ("in use", "in use"));
    rig.stop();
}

// ---------------------------------------------------------------- conditions

#[test]
fn rules_know_the_site_a_file_came_from() {
    let mut rig = Rig::start("source", |r, c| {
        c.rules[0].sources = vec!["example.com".into()];
        c.rules[0].dest = Some(abs(&r.sorted.join("{source}")));
    });
    let [from, other] = ["from.txt", "other.txt"].map(|n| rig.inbox.join(n));
    let note = |host: &str| format!("[ZoneTransfer]\r\nZoneId=3\r\nHostUrl=https://{host}/a/b.txt?key=1\r\n");
    for (p, host) in [(&from, "files.example.com"), (&other, "elsewhere.test")] {
        write(p, "x");
        fs::write(format!("{}:Zone.Identifier", p.display()), note(host)).unwrap();
    }
    let sorted = rig.sorted.clone();
    wait_for(20, "sorted by site", || !from.exists());
    let names: Vec<PathBuf> = tree(&sorted).into_iter().map(|(p, _)| p).collect();
    assert!(names.iter().any(|p| p.ends_with("from.txt") && p.to_string_lossy().contains("example.com")), "{names:?}");
    stays(3, "another site: no rule", || other.exists());
    rig.stop();
}

#[test]
fn a_rule_can_be_for_one_folder_only() {
    let mut rig = Rig::start("onefolder", |r, c| {
        let second = r.tmp.0.join("second");
        fs::create_dir_all(&second).unwrap();
        c.folders.push(WatchedFolder { path: abs(&second), ..c.folders[0].clone() });
        c.rules[0].folders = vec![abs(&second)];
    });
    let (here, there) = (rig.inbox.join("a.txt"), rig.tmp.0.join("second").join("b.txt"));
    write(&here, "a");
    write(&there, "b");
    wait_for(20, "moved from the second folder", || rig.sorted.join("Text").join("b.txt").exists());
    stays(3, "not from the first", || here.exists());
    rig.stop();
}

// ---------------------------------------------------------------- putting back

#[test]
fn one_file_of_a_session_goes_back_and_undo_does_the_rest() {
    let mut rig = Rig::start("putback", |_, _| {});
    let files = ["a.txt", "b.txt", "c.txt"].map(|n| rig.inbox.join(n));
    files.iter().for_each(|p| write(p, &p.display().to_string()));
    let to = files.clone().map(|p| rig.sorted.join("Text").join(p.file_name().unwrap()));
    wait_for(20, "all moved", || to.iter().all(|p| p.exists()));
    rig.wait_state(5, "all counted", |s| s.moved_today == 3);

    let entry = rig.journal().entries().iter().find(|e| e.from == files[1]).map(EntryRef::of).unwrap();
    rig.send(EngineCmd::PutBack(vec![entry.clone()]));
    assert_eq!(rig.undone(), (1, 0));
    assert!(files[1].exists() && to[0].exists() && to[2].exists());
    stays(4, "it is not sorted again", || files[1].exists());

    rig.send(EngineCmd::PutBackSession(entry.session));
    assert_eq!(rig.undone(), (2, 0));
    assert!(files.iter().all(|p| read(p) == p.display().to_string()));
    rig.stop();
    assert!(rig.journal().is_undone(entry.session));
}

#[test]
fn putting_back_never_replaces_a_newer_file() {
    let mut rig = Rig::start("putbacktaken", |_, _| {});
    let src = rig.inbox.join("a.txt");
    write(&src, "first");
    let to = rig.sorted.join("Text").join("a.txt");
    wait_for(20, "moved", || to.exists());
    rig.wait_state(5, "counted", |s| s.moved_today == 1);
    let entry = EntryRef::of(&rig.journal().entries()[0]);
    // The rule is gone and another file has the old name.
    let none = rig.config(|_, c| c.rules.clear());
    rig.send(EngineCmd::ConfigChanged(none, 1));
    write(&src, "second");
    rig.send(EngineCmd::PutBack(vec![entry]));
    assert_eq!(rig.undone(), (1, 0));
    assert_eq!(read(&src), "second");
    assert_eq!(read(&rig.inbox.join("a (2).txt")), "first");
    rig.stop();
}

// ---------------------------------------------------------------- waiting

#[test]
fn quiet_hours_hold_sorting_but_not_what_the_user_asks_for() {
    let day = |c: &mut Config| {
        let all: Window = serde_json::from_str(r#"{ "from": "00:00", "to": "00:00" }"#).unwrap();
        c.settings.schedule.quiet = vec![all];
    };
    let mut rig = Rig::start("quiet", |_, c| day(c));
    let src = rig.inbox.join("a.txt");
    write(&src, "x");
    rig.wait_state(10, "sorting waits", |s| s.hold.as_ref().is_some_and(|h| h.kind == HoldKind::QuietHours));
    stays(5, "nothing moves", || src.exists());
    rig.send(EngineCmd::Tidy);
    wait_for(20, "moved when asked", || !src.exists());

    let next = rig.inbox.join("b.txt");
    write(&next, "y");
    stays(4, "the next one waits", || next.exists());
    let c = rig.config(|_, _| {});
    rig.send(EngineCmd::ConfigChanged(c, 1));
    wait_for(20, "moved when the hours are over", || !next.exists());
    rig.stop();
}

// ---------------------------------------------------------------- clean-up

/// A file that nobody touched for `days`.
fn write_old(p: &Path, text: &str, days: u64) {
    write(p, text);
    let then = SystemTime::now() - Duration::from_secs(days * 86_400);
    let times = std::os::windows::fs::FileTimesExt::set_created(fs::FileTimes::new().set_modified(then), then);
    File::options().write(true).open(p).unwrap().set_times(times).unwrap();
}

#[test]
fn old_installers_are_only_suggested() {
    let (path, text) = (|r: &Rig| r.inbox.join("setup-1.0.exe"), unique("installer"));
    let mut rig = Rig::start("cleanup", |r, c| {
        c.settings.cleanup = CleanUp { enabled: true, installers: true, archives: true, days: 30 };
        write_old(&path(r), &text, 90);
        write(&r.inbox.join("setup-2.0.exe"), "new");
    });
    let old = path(&rig);
    let s = rig.wait_state(20, "suggested", |s| s.review.added.iter().any(|i| i.path == old));
    let item = s.review.added.iter().find(|i| i.path == old).unwrap();
    assert_eq!((item.action, item.checked), (ReviewAction::CleanUp, false));
    assert_eq!(s.review.added.len(), 1, "the new one is not suggested");
    stays(3, "nothing is removed", || old.exists());

    let other = vec![rig.inbox.join("setup-2.0.exe")];
    rig.send(EngineCmd::ReviewProcess { paths: vec![old.clone()], delete: vec![old.clone()], clean_up: other, recycle_instead: true });
    let asks = |s: &StateSnapshot| s.review.added.iter().any(|i| i.reason.as_ref().is_some_and(|r| r.contains("confirmation")));
    rig.wait_state(10, "it asks first", asks);
    assert!(old.exists());

    rig.send(process(&[&old]));
    wait_for(20, "in the Recycle Bin", || !old.exists());
    rig.result_that(&old, "removal", |r| *r == ActivityResult::CleanedUp);
    rig.send(EngineCmd::Undo);
    assert_eq!(rig.undone(), (1, 0));
    assert_eq!(read(&old), text);
    rig.stop();
    assert!(ReviewQueue::load(&rig.opts().review_file).unwrap().0.is_empty());
}

/// Switched on while nousort runs: the old files are suggested then, not on the
/// next day. A file a rule takes is that rule's business.
#[test]
fn old_files_are_suggested_when_that_is_switched_on() {
    let mut rig = Rig::start("cleanupon", |r, _| write_old(&r.inbox.join("old.zip"), "old", 90));
    let (old, moved) = (rig.inbox.join("old.zip"), rig.inbox.join("notes.zip"));
    rig.wait_state(20, "started", |_| true);
    let c = rig.config(|r, c| {
        c.settings.cleanup = CleanUp { enabled: true, installers: true, archives: true, days: 30 };
        let notes = Rule { id: 2, name_glob: Some("notes*".into()), dest: Some(abs(&r.sorted.join("Notes"))), ..Rule::default() };
        c.rules.push(notes);
        write_old(&r.inbox.join("notes.zip"), "notes", 90);
    });
    rig.send(EngineCmd::ConfigChanged(c, 1));
    let s = rig.wait_state(20, "suggested", |s| s.review.added.iter().any(|i| i.path == old));
    assert_eq!(s.review.added.iter().find(|i| i.path == old).unwrap().action, ReviewAction::CleanUp);
    let s = rig.wait_state(20, "both looked at", |s| s.review_count == 2 || !moved.exists());
    let other = s.review.added.iter().find(|i| i.path == moved);
    assert!(other.is_none_or(|i| i.action == ReviewAction::Move), "{other:?}");
    assert!(old.exists());
    rig.stop();
}

#[test]
fn a_suggested_file_in_use_or_changed_is_not_removed() {
    let mut rig = Rig::start("cleanupbusy", |r, c| {
        c.settings.cleanup = CleanUp { enabled: true, installers: true, archives: true, days: 30 };
        for name in ["busy-setup.exe", "changed-setup.exe"] {
            write_old(&r.inbox.join(name), name, 90);
        }
    });
    let [busy, changed] = ["busy-setup.exe", "changed-setup.exe"].map(|n| rig.inbox.join(n));
    rig.wait_state(20, "both suggested", |s| s.review.added.len() == 2);
    let lock = OpenOptions::new().read(true).share_mode(0).open(&busy).unwrap();
    write(&changed, "a new version");
    rig.send(process(&[&busy, &changed]));
    let in_use = |s: &StateSnapshot| s.review.added[0].reason.as_ref().is_some_and(|r| r.contains("in use"));
    let s = rig.wait_state(20, "the busy one is left in the list", |s| s.review.added.len() == 1 && in_use(s));
    assert_eq!(s.review.added[0].path, busy);
    stays(2, "both are still there", || busy.exists() && changed.exists());
    drop(lock);
    assert_eq!((read(&busy).as_str(), read(&changed).as_str()), ("busy-setup.exe", "a new version"));
    rig.stop();
    assert!(rig.journal().entries().is_empty(), "nothing was removed");
}

#[test]
fn only_empty_folders_are_removed_and_undo_brings_them_back() {
    let mut rig = Rig::start("empty", |_, _| {});
    let root = rig.tmp.0.join("old");
    let (empty, nested) = (root.join("nothing"), root.join("outer").join("inner"));
    for d in [&empty, &nested, &root.join("repo").join(".git"), &root.join("full")] {
        fs::create_dir_all(d).unwrap();
    }
    write(&root.join("full").join("a.txt"), "x");
    let c = rig.config(|_, _| {});
    let found: Vec<PathBuf> = folders::empty(&root, &c, &|| false).folders.into_iter().map(|f| f.path).collect();
    assert_eq!(found.len(), 2, "{found:?}");
    assert!(found.contains(&empty) && found.contains(&root.join("outer")));
    assert!(folders::empty(&rig.tmp.0, &c, &|| false).folders.iter().all(|f| f.path != rig.inbox), "a watched folder stays");

    // One gets a file after the search, and one was never empty.
    write(&nested.join("late.txt"), "late");
    let all = vec![empty.clone(), root.join("outer"), root.join("full"), rig.inbox.clone()];
    rig.send(EngineCmd::CleanUp { files: vec![], folders: all.clone(), confirmed: false });
    assert!(matches!(rig.result(&empty), ActivityResult::Skipped(_)));
    assert!(empty.exists(), "nothing goes without a confirmation");
    rig.send(EngineCmd::CleanUp { files: vec![], folders: all, confirmed: true });
    wait_for(20, "the empty one is gone", || !empty.exists());
    rig.result_that(&root.join("outer"), "a refusal", stays_anyway);
    assert_eq!(read(&nested.join("late.txt")), "late");
    assert!(root.join("full").join("a.txt").exists() && rig.inbox.exists());

    rig.send(EngineCmd::Undo);
    assert_eq!(rig.undone(), (1, 0));
    assert!(empty.is_dir());
    rig.stop();
}

#[test]
fn picked_files_go_to_the_recycle_bin_only_as_they_were_listed() {
    // Permanent mode is for duplicates; it changes nothing here.
    let mut rig = Rig::start("pickedfiles", |_, c| c.settings.remove = RemoveMode::Permanent);
    let dir = rig.tmp.0.join("old");
    let project = dir.join("app").join("big.bin");
    let [big, changed, busy, hidden, extra] = ["big.bin", "changed.bin", "busy.bin", "hidden.bin", "extra"].map(|n| dir.join(n));
    let text = unique("big");
    write(&big, &text);
    for p in [&changed, &busy, &hidden, &project] {
        write(p, "stays");
    }
    write(&dir.join("app").join("package.json"), "{}");
    fs::create_dir_all(&extra).unwrap();
    assert!(std::process::Command::new("attrib").arg("+h").arg(&hidden).status().unwrap().success());
    let files: Vec<PickedFile> = [&big, &changed, &busy, &hidden, &project].map(|p| picked(p)).to_vec();
    let clean_up = |confirmed| EngineCmd::CleanUp { files: files.clone(), folders: vec![extra.clone()], confirmed };
    let before = tree(&dir);
    rig.send(clean_up(false));
    assert!(matches!(rig.result(&extra), ActivityResult::Skipped(_)));
    assert_eq!(tree(&dir), before, "nothing goes without a confirmation");

    write(&changed, "stays, but is longer now");
    let lock = OpenOptions::new().read(true).share_mode(0).open(&busy).unwrap();
    rig.send(clean_up(true));
    wait_for(20, "both removed", || !big.exists() && !extra.exists());
    rig.result_that(&big, "removal", |r| *r == ActivityResult::CleanedUp);
    for p in [&changed, &busy, &hidden, &project] {
        rig.result_that(p, "a refusal", stays_anyway);
        assert!(p.exists());
    }
    drop(lock);

    rig.send(EngineCmd::Undo);
    assert_eq!(rig.undone(), (2, 0));
    assert_eq!(read(&big), text);
    assert!(extra.is_dir());
    rig.stop();
    assert!(rig.journal().entries().iter().all(|e| e.action != Action::Deleted));
}

// ---------------------------------------------------------------- once

/// Too many files to be done in one go, all waiting in Review. Each move is
/// written to the journal and out to the disk, which takes a few milliseconds.
const MANY: usize = 2_000;

fn many_in_review(tag: &str) -> (Rig, EngineCmd) {
    let mut rig = Rig::start(tag, |r, c| {
        c.folders[0].mode = Mode::Manual;
        for i in 0..MANY {
            write(&r.inbox.join(format!("{i}.txt")), &i.to_string());
        }
    });
    rig.wait_state(120, "all in Review", |s| s.review_count == MANY);
    let paths = tree(&rig.inbox);
    let all = process(&paths.iter().map(|(p, _)| p.as_path()).collect::<Vec<_>>());
    (rig, all)
}

/// Start with the list, and wait until a part of it is done.
fn under_way(rig: &mut Rig, all: EngineCmd) {
    rig.send(all);
    let some = |j: &JobState| (j.kind, j.total) == (JobKind::Review, MANY) && j.done > 0 && j.done < MANY;
    rig.wait_state(20, "under way", |s| s.job.as_ref().is_some_and(some));
}

#[test]
fn a_file_kept_while_a_long_list_is_processed_stays() {
    let (mut rig, all) = many_in_review("stopkeep");
    let last = match &all {
        EngineCmd::ReviewProcess { paths, .. } => paths.last().unwrap().clone(),
        _ => unreachable!(),
    };
    under_way(&mut rig, all);
    rig.send(EngineCmd::ReviewSkip(vec![last.clone()]));
    rig.wait_state(60, "all others are done", |s| s.job.is_none() && s.review_count == 0);
    assert_eq!(tree(&rig.inbox), [(last.clone(), read(&last).len() as u64)]);
    assert_eq!(tree(&rig.sorted.join("Text")).len(), MANY - 1);
    rig.send(EngineCmd::Tidy);
    stays(3, "it is not listed again", || last.exists());
    rig.stop();
    assert!(KeptSet::read_only(&rig.opts().kept_file).contains(&last));
}

#[test]
fn processing_a_long_list_can_be_stopped() {
    let (mut rig, all) = many_in_review("stop");
    under_way(&mut rig, all);
    rig.send(EngineCmd::Stop);
    let left = rig.wait_state(20, "stopped", |s| s.job.is_none()).review_count;
    let moved = tree(&rig.sorted.join("Text")).len();
    assert!(left > 0 && moved > 0, "{left} left, {moved} moved");
    assert_eq!((left + moved, tree(&rig.inbox).len()), (MANY, left));
    stays(2, "nothing more is moved", || tree(&rig.inbox).len() == left);
    rig.stop();
    assert_eq!(rig.journal().entries().len(), moved);
}

#[test]
fn undo_stops_a_long_list_and_takes_it_back() {
    let (mut rig, all) = many_in_review("stopundo");
    under_way(&mut rig, all);
    rig.send(EngineCmd::Undo);
    let (restored, failed) = rig.undone();
    assert!(restored > 0 && (restored as usize) < MANY && failed == 0, "{restored} restored, {failed} failed");
    assert_eq!(tree(&rig.inbox).len(), MANY);
    rig.stop();
}

#[test]
fn a_long_undo_can_be_stopped_and_finished_later() {
    let (mut rig, all) = many_in_review("stopback");
    rig.send(all);
    wait_for(120, "all are moved", || tree(&rig.inbox).is_empty());
    rig.send(EngineCmd::Undo);
    let some = |j: &JobState| (j.kind, j.total) == (JobKind::Undo, MANY) && j.done > 0 && j.done < MANY;
    rig.wait_state(20, "under way", |s| s.job.as_ref().is_some_and(some));
    // Everything else keeps answering.
    rig.send(EngineCmd::Pause(None));
    rig.wait_state(20, "paused meanwhile", |s| s.paused_until.is_some() && s.job.as_ref().is_some_and(some));
    rig.send(EngineCmd::Stop);
    let (restored, failed) = rig.undone();
    let back = tree(&rig.inbox).len();
    assert!(back > 0 && back < MANY && failed == 0, "{restored} restored, {failed} failed");
    assert_eq!(back, restored as usize);
    stays(2, "nothing more is put back", || tree(&rig.inbox).len() == back);
    assert!(rig.journal().last_session().is_some(), "it is not undone yet");
    // The next one takes what is left.
    rig.send(EngineCmd::Undo);
    wait_for(120, "all are back", || tree(&rig.inbox).len() == MANY);
    rig.stop();
    assert_eq!(rig.journal().last_session(), None);
}

#[test]
fn undo_pressed_twice_is_one_undo() {
    let (mut rig, all) = many_in_review("undotwice");
    let before = rig.inbox.join("0.txt");
    rig.send(process(&[&before]));
    wait_for(20, "an earlier session", || !before.exists());
    rig.send(all);
    wait_for(120, "all are moved", || tree(&rig.inbox).is_empty());
    rig.send(EngineCmd::Undo);
    rig.send(EngineCmd::Undo); // before the first one began
    rig.wait_state(20, "under way", |s| s.job.as_ref().is_some_and(|j| j.kind == JobKind::Undo && j.done > 0));
    rig.send(EngineCmd::Undo);
    wait_for(120, "the last session is back", || tree(&rig.inbox).len() == MANY - 1);
    stays(3, "the one before is not touched", || !before.exists());
    rig.stop();
    let left = rig.journal().last_session().expect("it can still be undone");
    assert_eq!(rig.journal().left_to_undo(left).len(), 1);
}

#[test]
fn clean_up_removes_nothing_without_a_journal() {
    let mut rig = Rig::start("cleannojournal", |r, _| {
        let journal = r.opts().journal_file;
        write(&journal, "");
        read_only(&journal, true);
    });
    let (file, folder) = (rig.tmp.0.join("large.bin"), rig.tmp.0.join("empty"));
    write(&file, "large");
    fs::create_dir(&folder).unwrap();
    let remove = |file: &Path| EngineCmd::CleanUp { files: vec![picked(file)], folders: vec![folder.clone()], confirmed: true };
    rig.send(remove(&file));
    for p in [&file, &folder] {
        let ActivityResult::Skipped(why) = rig.result(p) else { panic!("{} was not skipped", p.display()) };
        assert!(why.contains("journal"), "{why}");
        assert!(p.exists());
    }
    // It works again as soon as the journal does.
    read_only(&rig.opts().journal_file, false);
    rig.send(remove(&file));
    wait_for(20, "both in the Recycle Bin", || !file.exists() && !folder.exists());
    rig.send(EngineCmd::Undo);
    assert_eq!(rig.undone(), (2, 0));
    assert!(file.exists() && folder.exists());
    rig.stop();
}

fn read_only(p: &Path, on: bool) {
    let mut rights = fs::metadata(p).unwrap().permissions();
    rights.set_readonly(on);
    fs::set_permissions(p, rights).unwrap();
}

#[test]
fn chosen_files_and_folders_are_sorted_once() {
    let mut rig = Rig::start("once", |_, c| c.folders.clear());
    let dir = rig.tmp.0.join("anywhere");
    let (a, b, deep, other) = (dir.join("a.txt"), dir.join("b.txt"), dir.join("sub").join("c.txt"), rig.tmp.0.join("d.bin"));
    for p in [&a, &b, &deep, &other] {
        write(p, &p.display().to_string());
    }
    let c = rig.config(|_, c| c.folders.clear());
    let p = preview::chosen(&c, &[dir.clone(), other.clone(), a.clone()], Limits::ALL, &AtomicBool::new(false));
    let steps: Vec<_> = p.files.iter().map(|f| (f.path.clone(), f.step)).collect();
    assert_eq!(steps, [(a.clone(), Step::Move), (b.clone(), Step::Move), (other.clone(), Step::Stay)], "each file once");
    assert_eq!(p.unmatched, std::slice::from_ref(&other), "a rule could be made for it");
    rig.send(EngineCmd::SortOnce(vec![dir.clone(), other.clone()]));
    let to = rig.sorted.join("Text");
    wait_for(20, "both moved", || to.join("a.txt").exists() && to.join("b.txt").exists());
    assert!(matches!(rig.result(&other), ActivityResult::Skipped(_)), "no rule: it says so");
    assert!(deep.exists() && other.exists(), "folders inside are not looked into");

    // The folder is not watched afterwards.
    let later = dir.join("later.txt");
    write(&later, "x");
    stays(4, "a new file stays", || later.exists());
    rig.send(EngineCmd::Undo);
    assert_eq!(rig.undone(), (2, 0));
    assert_eq!(read(&a), a.display().to_string());
    rig.stop();
}

#[test]
fn a_busy_chosen_file_waits_and_a_missing_drive_leaves_it() {
    let Some(drive) = unmounted_drive() else {
        println!("every drive letter is in use; skipped");
        return;
    };
    let mut rig = Rig::start("oncebusy", |_, c| {
        c.folders.clear();
        let rule = Rule { id: 2, exts: vec!["dat".into()], dest: Some(abs(&drive.join("nousort-missing"))), ..Rule::default() };
        c.rules.push(rule);
    });
    let (busy, lost) = (rig.tmp.0.join("busy.txt"), rig.tmp.0.join("usb.dat"));
    write(&busy, "in use");
    write(&lost, "no drive");
    let lock = OpenOptions::new().read(true).write(true).share_mode(0).open(&busy).unwrap();
    rig.send(EngineCmd::SortOnce(vec![busy.clone(), lost.clone()]));
    assert!(matches!(rig.result(&lost), ActivityResult::Skipped(_)));
    stays(3, "both are still there", || busy.exists() && lost.exists());
    drop(lock);
    wait_for(60, "moved once it is free", || !busy.exists());
    assert_eq!(read(&rig.sorted.join("Text").join("busy.txt")), "in use");
    assert_eq!(read(&lost), "no drive");
    rig.stop();
}

#[test]
fn chosen_files_in_projects_stay() {
    let mut rig = Rig::start("onceproject", |_, c| c.folders.clear());
    let src = rig.tmp.0.join("app").join("notes.txt");
    write(&src, "x");
    write(&rig.tmp.0.join("app").join("package.json"), "{}");
    let p = preview::chosen(&rig.config(|_, _| {}), std::slice::from_ref(&src), Limits::ALL, &AtomicBool::new(false));
    assert_eq!(p.files[0].step, Step::Stay);
    rig.send(EngineCmd::SortOnce(vec![src.clone()]));
    assert!(matches!(rig.result(&src), ActivityResult::Skipped(_)));
    stays(2, "it stays", || src.exists());
    rig.stop();
}

// ---------------------------------------------------------------- the dry run

#[test]
fn the_dry_run_says_what_the_engine_then_does() {
    let mut rig = Rig::start("preview", |_, c| c.folders.clear());
    let same = unique("same");
    write(&rig.sorted.join("Text").join("taken.txt"), "older");
    write(&rig.sorted.join("Text").join("twin.txt"), &same);
    for (name, text) in [("new.txt", "n"), ("taken.txt", "newer"), ("twin.txt", same.as_str()), ("other.bin", "b")] {
        write(&rig.inbox.join(name), text);
    }
    let c = rig.config(|_, _| {});
    rig.wait_state(20, "the engine has made its own files", |_| true);
    let before = tree(&rig.tmp.0);
    let p = preview::run(&c, &c.rules, Limits::ALL, &AtomicBool::new(false));
    assert_eq!(tree(&rig.tmp.0), before, "nothing was changed");
    let step = |name: &str| p.files.iter().find(|f| f.path == rig.inbox.join(name)).map(|f| (f.step, f.to.clone())).unwrap();
    let text = |name: &str| Some(rig.sorted.join("Text").join(name));
    assert_eq!(step("new.txt"), (Step::Move, text("new.txt")));
    assert_eq!(step("taken.txt"), (Step::Move, text("taken (2).txt")));
    assert_eq!(step("twin.txt").0, Step::RemoveDuplicate);
    assert_eq!(step("other.bin").0, Step::Stay);
    assert!(!p.partial);

    // The same, summed up for each rule.
    let all = look::try_all(&c, &c.rules, &[], &AtomicBool::new(false));
    assert_eq!(tree(&rig.tmp.0), before, "nothing was changed");
    let r = &all.rules[0];
    assert_eq!((all.files, r.total, r.renamed, r.duplicates, all.unmatched.total), (4, 3, 1, 1, 1));
    assert_eq!((r.groups.len(), &r.groups[0].dir), (1, &rig.sorted.join("Text")));

    // Rules that are not saved, and the engine doing the same as announced.
    let none = preview::run(&c, &[], Limits::ALL, &AtomicBool::new(false));
    assert!(none.files.iter().all(|f| f.step == Step::Stay));
    rig.send(EngineCmd::ConfigChanged(c, 1));
    wait_for(30, "sorted as announced", || ["new.txt", "taken.txt", "twin.txt"].iter().all(|n| !rig.inbox.join(n).exists()));
    assert_eq!(read(&rig.sorted.join("Text").join("taken (2).txt")), "newer");
    assert!(rig.inbox.join("other.bin").exists());
    rig.stop();
}
