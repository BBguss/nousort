//! Engine, watcher and duplicate-scan tests against real temp folders
//! (`%TEMP%\nousort-test-*`). Every engine gets its own review/journal files
//! inside its temp folder and never writes a config; `NOUSORT_CONFIG_DIR`
//! additionally points at a sandbox folder so nothing can reach the real
//! profile. Rules point into the temp folder only.
#![cfg(windows)]

use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use nousort::core::{Action, Category, Config, Entry, Journal, KeptSet, Mode, PathSpec, RemoveMode, ReviewAction, ReviewItem, ReviewQueue, Rule, WatchedFolder};
use nousort::engine::{self, ActivityResult, EngineCmd, EngineEvent, EngineHandle, EngineOptions, NotBack, StateSnapshot};
use nousort::scan::{self, ScanEvent};
use nousort::{fsops, paths};
use windows::core::PCWSTR;
use windows::Win32::Storage::FileSystem::GetShortPathNameW;

// ---------------------------------------------------------------- sandbox

/// Live sandboxes; the shared `NOUSORT_CONFIG_DIR` folder goes when the last one drops.
static SANDBOX_USERS: Mutex<usize> = Mutex::new(0);

fn sandbox_dir() -> PathBuf {
    std::env::temp_dir().join(format!("nousort-test-sandbox-{}", std::process::id()))
}

/// A temp folder removed on drop (also when the test panics), plus the
/// process-wide `NOUSORT_CONFIG_DIR` sandbox.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> TempDir {
        {
            let mut users = SANDBOX_USERS.lock().unwrap_or_else(|e| e.into_inner());
            if *users == 0 {
                fs::create_dir_all(sandbox_dir()).unwrap();
                std::env::set_var(paths::SANDBOX_VAR, sandbox_dir());
            }
            *users += 1;
        }
        assert!(paths::is_sandbox());
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let p = std::env::temp_dir().join(format!("nousort-test-{tag}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&p).unwrap();
        TempDir(fsops::canonical(&p))
    }
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(fsops::verbatim(&self.0));
        let mut users = SANDBOX_USERS.lock().unwrap_or_else(|e| e.into_inner());
        *users -= 1;
        if *users == 0 {
            let _ = fs::remove_dir_all(sandbox_dir());
        }
    }
}

// ---------------------------------------------------------------- helpers

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64
}

fn write(p: &Path, text: &str) {
    fs::create_dir_all(fsops::verbatim(p.parent().unwrap())).unwrap();
    fs::write(fsops::verbatim(p), text).unwrap();
}

fn read(p: &Path) -> String {
    fs::read_to_string(fsops::verbatim(p)).unwrap()
}

fn exists(p: &Path) -> bool {
    fsops::verbatim(p).exists()
}

fn count_files(dir: &Path) -> usize {
    fs::read_dir(fsops::verbatim(dir))
        .map(|rd| rd.filter_map(|e| e.ok()).filter(|e| e.file_type().is_ok_and(|t| t.is_file())).count())
        .unwrap_or(0)
}

/// When to give up on what takes `secs` at most on a quiet PC. A busy one, or a
/// build server, gets more time; only a test that fails waits for all of it.
fn deadline(secs: u64) -> Instant {
    Instant::now() + Duration::from_secs(secs * 3)
}

/// Poll `cond` until it holds or it takes too long.
fn wait_for(secs: u64, what: &str, mut cond: impl FnMut() -> bool) {
    let end = deadline(secs);
    while Instant::now() < end {
        if cond() {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("timed out after {secs}s waiting for: {what}");
}

/// `cond` stays true for the whole period.
fn stays(secs: u64, what: &str, mut cond: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < end {
        assert!(cond(), "no longer true: {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn abs(p: &Path) -> PathSpec {
    PathSpec::Absolute(p.to_string_lossy().into_owned())
}

fn junction(link: &Path, to: &Path) {
    let made = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(link).arg(to).output().unwrap();
    assert!(made.status.success(), "{made:?}");
}

/// A test engine: inbox watched, rules into `sorted\{Text,Archives,Data}`.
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
    fn config(&self, mode: Mode, subfolders: bool, added_at: i64) -> Config {
        let mut c = Config::default();
        c.settings.stable_secs = 1;
        c.folders = vec![WatchedFolder { path: abs(&self.inbox), mode, subfolders, added_at }];
        let rule = |id: u32, category: Option<Category>, exts: &[&str], dest: &str| Rule {
            id,
            category,
            exts: exts.iter().map(|e| e.to_string()).collect(),
            dest: Some(abs(&self.sorted.join(dest))),
            ..Rule::default()
        };
        c.rules = vec![
            rule(1, Some(Category::Text), &[], "Text"),
            rule(2, Some(Category::Archives), &[], "Archives"),
            rule(3, None, &["dat"], "Data"),
        ];
        c
    }

    fn new(tag: &str) -> (Rig, mpsc::Sender<EngineEvent>) {
        let tmp = TempDir::new(tag);
        let inbox = tmp.path().join("inbox");
        let sorted = tmp.path().join("sorted");
        fs::create_dir_all(&inbox).unwrap();
        let (tx, rx) = mpsc::channel();
        (Rig { tmp, inbox, sorted, events: rx, list: RefCell::default(), last: None, engine: None }, tx)
    }

    fn opts(&self) -> EngineOptions {
        EngineOptions {
            config_file: None,
            review_file: self.tmp.path().join("data").join("review.json"),
            journal_file: self.tmp.path().join("data").join("journal.jsonl"),
            kept_file: self.tmp.path().join("data").join("kept.json"),
            copied_file: self.tmp.path().join("data").join("copied.json"),
            stats_file: self.tmp.path().join("data").join("stats.json"),
            known: |_| -> PathBuf { panic!("tests use absolute paths only") },
        }
    }

    /// Start with `config` (from [`Rig::config`]).
    fn start(tag: &str, make: impl FnOnce(&Rig) -> Config) -> Rig {
        let (mut rig, tx) = Rig::new(tag);
        let cfg = make(&rig);
        rig.engine = Some(engine::start(cfg, rig.opts(), tx));
        rig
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

    /// Wait until a state update satisfies `pred`.
    fn wait_state(&mut self, secs: u64, what: &str, pred: impl Fn(&StateSnapshot) -> bool) -> StateSnapshot {
        let end = deadline(secs);
        loop {
            if let Some(s) = &self.last {
                if pred(s) {
                    return s.clone();
                }
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                panic!("timed out after {secs}s waiting for state: {what}; last = {:?}", self.last);
            }
            if let Some(EngineEvent::State(s)) = self.next(left.min(Duration::from_millis(200))) {
                self.last = Some(s);
            }
        }
    }

    fn stop(&mut self) {
        if let Some(e) = self.engine.take() {
            e.shutdown();
        }
    }

    /// The next start, with the files of the last one.
    fn start_again(&mut self, cfg: Config) {
        self.stop();
        let (tx, rx) = mpsc::channel();
        (self.events, self.last) = (rx, None);
        self.list.take();
        self.engine = Some(engine::start(cfg, self.opts(), tx));
    }

    fn journal(&self) -> Journal {
        Journal::load(&self.opts().journal_file).unwrap()
    }

    fn review(&self) -> ReviewQueue {
        ReviewQueue::load(&self.opts().review_file).unwrap().0
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.stop();
    }
}

// ---------------------------------------------------------------- engine tests

#[test]
fn auto_moves_new_file() {
    let mut rig = Rig::start("auto", |r| r.config(Mode::Automatic, false, now() - 5));
    let src = rig.inbox.join("note.txt");
    write(&src, "hello");
    let dest = rig.sorted.join("Text").join("note.txt");
    wait_for(20, "note.txt moved", || exists(&dest));
    assert!(!exists(&src));
    assert_eq!(read(&dest), "hello");
    rig.wait_state(5, "moved_today = 1", |s| s.moved_today == 1);
    rig.stop();
    let mut j = rig.journal();
    let settled = j.settle(&|p| panic!("nothing is left open, but {} is looked at", p.display())).unwrap();
    assert!(settled.is_empty());
    assert_eq!(j.entries().len(), 1);
    let e = &j.entries()[0];
    assert_eq!(e.from, src);
    assert_eq!(e.to.as_deref(), Some(dest.as_path()));
    assert_eq!(e.size, 5);
}

#[test]
fn manual_queues_review() {
    let mut rig = Rig::start("manual", |r| r.config(Mode::Manual, false, now() - 5));
    let src = rig.inbox.join("todo.txt");
    write(&src, "later");
    let s = rig.wait_state(20, "review_count = 1", |s| s.review_count == 1);
    assert_eq!(s.review.added.len(), 1, "the snapshot carries the Review items");
    assert_eq!(s.review.added[0].path, src);
    assert!(exists(&src), "manual folder never moves on its own");
    let dest_dir = rig.sorted.join("Text");
    // Process from Review → moved.
    rig.send(EngineCmd::ReviewProcess { paths: vec![src.clone()], delete: vec![], clean_up: vec![], recycle_instead: false });
    wait_for(10, "processed file moved", || exists(&dest_dir.join("todo.txt")));
    assert!(!exists(&src));
    rig.wait_state(5, "review empty", |s| s.review_count == 0);
    rig.stop();
    assert!(rig.review().is_empty());
    assert_eq!(rig.journal().entries().len(), 1);
}

#[test]
fn manual_review_item_persisted() {
    let mut rig = Rig::start("manualsave", |r| r.config(Mode::Manual, false, now() - 5));
    let src = rig.inbox.join("keep.txt");
    write(&src, "x");
    rig.wait_state(20, "review_count = 1", |s| s.review_count == 1);
    rig.stop();
    let q = rig.review();
    assert_eq!(q.len(), 1);
    let item = q.iter().next().unwrap();
    assert_eq!(item.path, src);
    assert_eq!(item.source_folder, rig.inbox);
    assert_eq!(item.dest.as_deref(), Some(rig.sorted.join("Text").as_path()));
    assert!(item.checked);
    assert_eq!(item.duplicate_of, None);
}

#[test]
fn review_follows_changed_rules_but_not_over_the_user() {
    let mut rig = Rig::start("reroute", |r| r.config(Mode::Manual, false, now() - 5));
    let [a, b] = ["a.txt", "b.txt"].map(|n| rig.inbox.join(n));
    write(&a, "aa");
    write(&b, "bb");
    rig.wait_state(20, "both in review", |s| s.review_count == 2);
    let mine = rig.sorted.join("Mine");
    rig.send(EngineCmd::ReviewSetDest(b.clone(), mine.clone()));

    // The rule sends text files somewhere else now.
    let notes = rig.sorted.join("Notes");
    let mut cfg = rig.config(Mode::Manual, false, now() - 5);
    cfg.rules[0].dest = Some(abs(&notes));
    rig.send(EngineCmd::ConfigChanged(cfg.clone(), 1));
    let dest = |s: &StateSnapshot, p: &Path| s.review.added.iter().find(|i| i.path == p).and_then(|i| i.dest.clone());
    let s = rig.wait_state(10, "a follows the rule", |s| dest(s, &a) == Some(notes.clone()));
    assert_eq!(dest(&s, &b), Some(mine.clone()), "the user's choice stays");

    // No rule at all: only the item with a destination of its own is left.
    cfg.rules.clear();
    rig.send(EngineCmd::ConfigChanged(cfg, 2));
    let s = rig.wait_state(10, "a left the list", |s| s.review_count == 1);
    assert_eq!(s.review.added[0].path, b);
    assert!(exists(&a) && exists(&b), "nothing moved");
    rig.stop();
    assert!(rig.journal().entries().is_empty());
}

#[test]
fn review_drops_files_that_are_gone() {
    let mut rig = Rig::start("ghosts", |r| r.config(Mode::Manual, true, now() - 5));
    let single = rig.inbox.join("one.txt");
    let sub = rig.inbox.join("sub");
    write(&single, "1");
    write(&sub.join("two.txt"), "2");
    write(&sub.join("three.txt"), "3");
    let s = rig.wait_state(20, "three in review", |s| s.review_count == 3);
    let rev = s.review_rev;
    fs::remove_file(&single).unwrap();
    let s = rig.wait_state(10, "the deleted file left the list", |s| s.review_count == 2);
    assert!(s.review_rev > rev);
    // A whole folder moved away: only the folder itself is reported.
    fs::create_dir_all(&rig.sorted).unwrap();
    fs::rename(&sub, rig.sorted.join("elsewhere")).unwrap();
    rig.wait_state(15, "the folder's files left the list", |s| s.review_count == 0);
    rig.stop();
    assert!(rig.review().is_empty());
}

#[test]
fn backlog_goes_to_review() {
    let (mut rig, tx) = Rig::new("backlog");
    let old = rig.inbox.join("old.txt");
    write(&old, "was here first");
    // The folder is "added" after the file existed: even in Automatic mode the
    // file goes to Review.
    let cfg = rig.config(Mode::Automatic, false, now() + 2);
    rig.engine = Some(engine::start(cfg, rig.opts(), tx));
    rig.wait_state(20, "backlog in review", |s| s.review_count == 1);
    stays(3, "backlog file stays put", || exists(&old));
    rig.stop();
    let q = rig.review();
    assert!(q.get(&old).unwrap().reason.is_some());
    assert!(rig.journal().entries().is_empty());
}

#[test]
fn duplicate_in_dest_recycled() {
    let mut rig = Rig::start("dupe", |r| r.config(Mode::Automatic, false, now() - 5));
    let unique = format!("same content {}", SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos());
    let existing = rig.sorted.join("Text").join("same.txt");
    write(&existing, &unique);
    let src = rig.inbox.join("same.txt");
    write(&src, &unique);
    wait_for(20, "incoming duplicate removed", || !exists(&src));
    assert_eq!(count_files(&rig.sorted.join("Text")), 1, "no `same (2).txt`");
    let s = rig.wait_state(5, "dupes_today = 1", |s| s.dupes_today == 1);
    assert_eq!(s.freed_today, unique.len() as u64);
    assert_eq!(s.moved_today, 0);

    // Undo restores it from the Recycle Bin (and keeps the bin clean).
    rig.send(EngineCmd::Undo);
    wait_for(20, "duplicate restored by undo", || exists(&src));
    assert_eq!(read(&src), unique);
    stays(3, "restored file is not removed again", || exists(&src));
    rig.stop();
    let j = rig.journal();
    assert_eq!(j.entries().len(), 1);
    assert_eq!(j.entries()[0].action, nousort::core::Action::Recycled);
    assert!(j.is_undone(j.entries()[0].session));
}

#[test]
fn permanent_mode_duplicate_goes_to_review() {
    let mut rig = Rig::start("dupeperm", |r| {
        let mut c = r.config(Mode::Automatic, false, now() - 5);
        c.settings.remove = RemoveMode::Permanent;
        c
    });
    let existing = rig.sorted.join("Data").join("blob.dat");
    write(&existing, "identical");
    let [src, seen] = ["blob.dat", "seen.dat"].map(|n| rig.inbox.join(n));
    write(&src, "identical");
    write(&seen, "identical");
    rig.wait_state(20, "duplicates in review", |s| s.review_count == 2);
    stays(2, "never deleted in the background", || exists(&src));
    // Only the file the user saw in the dialog and said yes to is deleted.
    let (paths, delete) = (vec![src.clone(), seen.clone()], vec![seen.clone()]);
    rig.send(EngineCmd::ReviewProcess { paths, delete, clean_up: vec![], recycle_instead: false });
    let s = rig.wait_state(10, "one is left", |s| s.review_count == 1);
    assert!(exists(&src) && !exists(&seen), "unconfirmed permanent delete must not happen");
    let left = &s.review.added[0];
    assert_eq!(left.path, src);
    assert!(left.reason.as_deref().unwrap().contains("confirmation"), "{:?}", left.reason);
    rig.stop();
    let q = rig.review();
    assert_eq!(q.get(&src).unwrap().duplicate_of.as_deref(), Some(existing.as_path()));
    let j = rig.journal();
    assert_eq!((j.entries().len(), j.entries()[0].action), (1, Action::Deleted));
}

#[test]
fn same_name_burst_both_kept() {
    let mut rig = Rig::start("burst", |r| r.config(Mode::Automatic, true, now() - 5));
    write(&rig.inbox.join("s1").join("a.txt"), "one");
    write(&rig.inbox.join("s2").join("a.txt"), "two");
    let text = rig.sorted.join("Text");
    wait_for(20, "both a.txt moved", || exists(&text.join("a.txt")) && exists(&text.join("a (2).txt")));
    let mut got = vec![read(&text.join("a.txt")), read(&text.join("a (2).txt"))];
    got.sort();
    assert_eq!(got, ["one", "two"]);
    rig.stop();
    assert_eq!(rig.journal().entries().len(), 2);
}

#[test]
fn partial_download_waits() {
    let mut rig = Rig::start("partial", |r| r.config(Mode::Automatic, false, now() - 5));
    let part = rig.inbox.join("big.zip.crdownload");
    write(&part, "PK partial");
    stays(3, "partial download left alone", || exists(&part));
    assert!(!exists(&rig.sorted.join("Archives")));
    let done = rig.inbox.join("big.zip");
    fs::rename(fsops::verbatim(&part), fsops::verbatim(&done)).unwrap();
    wait_for(20, "finished download moved", || exists(&rig.sorted.join("Archives").join("big.zip")));
    assert!(!exists(&done));
    rig.stop();
}

#[test]
fn undo_moves_back() {
    let mut rig = Rig::start("undo", |r| r.config(Mode::Automatic, false, now() - 5));
    let src = rig.inbox.join("note.txt");
    write(&src, "original");
    let dest = rig.sorted.join("Text").join("note.txt");
    wait_for(20, "moved", || exists(&dest));

    // Plain undo: back where it was, and it stays there.
    rig.send(EngineCmd::Undo);
    wait_for(10, "moved back", || exists(&src) && !exists(&dest));
    assert_eq!(read(&src), "original");
    stays(3, "undone file is not moved again", || exists(&src));
    rig.wait_state(5, "moved_today back to 0", |s| s.moved_today == 0);
    rig.stop();
    let j = rig.journal();
    assert_eq!(j.last_session(), None);
}

#[test]
fn undo_closes_the_session() {
    // Default idle window (2 min): without closing, the next move would join
    // the undone session and could never be undone.
    let mut rig = Rig::start("undoclose", |r| r.config(Mode::Automatic, false, now() - 5));
    let first = rig.inbox.join("one.txt");
    write(&first, "1");
    let first_dest = rig.sorted.join("Text").join("one.txt");
    wait_for(20, "first moved", || exists(&first_dest));
    rig.send(EngineCmd::Undo);
    wait_for(10, "first moved back", || exists(&first));
    let undone = rig.journal().entries()[0].session;

    let second = rig.inbox.join("two.txt");
    write(&second, "2");
    let second_dest = rig.sorted.join("Text").join("two.txt");
    wait_for(20, "second moved", || exists(&second_dest));
    let j = rig.journal();
    let new_session = j.last_session().expect("the new move is undoable");
    assert_ne!(new_session, undone, "a move after an undo starts a new session");
    // "Undo last session" targets the new move, and only it.
    rig.send(EngineCmd::Undo);
    wait_for(10, "second moved back", || exists(&second) && !exists(&second_dest));
    stays(2, "first stays put", || exists(&first));
    rig.stop();
    assert_eq!(rig.journal().last_session(), None);
}

/// Undo once and wait for its toast: (restored, failed, waiting).
fn undo_and_wait(rig: &Rig) -> (u32, u32, u32) {
    rig.send(EngineCmd::Undo);
    undo_toast(rig)
}

fn undo_toast(rig: &Rig) -> (u32, u32, u32) {
    let (restored, failed, waiting, _) = undo_toast_with_files(rig);
    (restored, failed, waiting)
}

fn undo_toast_with_files(rig: &Rig) -> (u32, u32, u32, Vec<NotBack>) {
    let end = deadline(20);
    while Instant::now() < end {
        if let Some(EngineEvent::Toast(engine::ToastKind::Undone { restored, failed, waiting, not_back })) =
            rig.next(Duration::from_millis(200))
        {
            return (restored, failed, waiting, not_back);
        }
    }
    panic!("no undo toast");
}

/// A rig whose journal already holds `moves`: (session, from, to). The files
/// at `to` are written unless their drive is missing.
fn rig_with_moves(tag: &str, moves: impl FnOnce(&Rig) -> Vec<(u64, PathBuf, PathBuf)>) -> Rig {
    let (mut rig, tx) = Rig::new(tag);
    let mut j = Journal::load(&rig.opts().journal_file).unwrap();
    for (session, from, to) in moves(&rig) {
        if !fsops::drive_missing(&to) {
            write(&to, "x");
        }
        j.append(&Entry { session, time: now(), action: Action::Moved, from, to: Some(to), size: 1 }).unwrap();
    }
    let mut cfg = rig.config(Mode::Automatic, false, now() - 5);
    cfg.folders.clear(); // nothing to sort, only to undo
    rig.engine = Some(engine::start(cfg, rig.opts(), tx));
    rig
}

#[test]
fn what_was_begun_before_a_crash_is_settled() {
    let (mut rig, tx) = Rig::new("cutshort");
    let (done, not_done) = (rig.inbox.join("done.txt"), rig.inbox.join("not done.txt"));
    let there = rig.sorted.join("done.txt");
    write(&there, "moved, but not in the journal yet");
    write(&not_done, "still here");
    let mut j = Journal::load(&rig.opts().journal_file).unwrap();
    for (from, now_at) in [(&done, &there), (&not_done, &not_done)] {
        let seen = fsops::observe(now_at).unwrap();
        let to = Some(rig.sorted.join(from.file_name().unwrap()));
        let e = Entry { session: 5, time: now(), action: Action::Moved, from: from.clone(), to, size: seen.size };
        j.begin(&e, seen.modified).unwrap();
    }
    let mut cfg = rig.config(Mode::Automatic, false, now() - 5);
    cfg.folders.clear(); // nothing to sort, only to undo
    rig.engine = Some(engine::start(cfg, rig.opts(), tx));
    rig.wait_state(10, "the move counts", |s| s.moved_today == 1);
    assert_eq!(undo_and_wait(&rig), (1, 0, 0));
    assert_eq!(read(&done), "moved, but not in the journal yet");
    rig.stop();
    let j = rig.journal();
    assert_eq!(j.entries().len(), 1);
    assert!(j.is_undone(5));
    assert_eq!(read(&not_done), "still here");
}

/// The drive of an earlier session was away at the last start: what was begun in
/// it is found out only now, and is still older than what came after.
#[test]
fn what_is_settled_late_is_not_the_newest_session() {
    let (mut rig, tx) = Rig::new("settledlate");
    let (late, new) = (rig.inbox.join("late.txt"), rig.inbox.join("new.txt"));
    let [late_at, new_at] = [&late, &new].map(|p| rig.sorted.join(p.file_name().unwrap()));
    write(&late_at, "late");
    write(&new_at, "new");
    let moved = |session: u64, from: &Path, to: &Path| Entry {
        session,
        time: now(),
        action: Action::Moved,
        from: from.to_path_buf(),
        to: Some(to.to_path_buf()),
        size: fsops::observe(to).unwrap().size,
    };
    let mut j = Journal::load(&rig.opts().journal_file).unwrap();
    j.begin(&moved(100, &late, &late_at), fsops::observe(&late_at).unwrap().modified).unwrap();
    j.append(&moved(200, &new, &new_at)).unwrap();
    let mut cfg = rig.config(Mode::Automatic, false, now() - 5);
    cfg.folders.clear(); // nothing to sort, only to undo
    rig.engine = Some(engine::start(cfg, rig.opts(), tx));
    rig.send(EngineCmd::UndoSession(200)); // from its toast
    assert_eq!(undo_toast(&rig), (1, 0, 0));
    assert!(exists(&new) && exists(&late_at) && !exists(&late));
    assert_eq!(undo_and_wait(&rig), (1, 0, 0));
    assert!(exists(&late));
    rig.stop();
}

/// A new file was sorted on its own just before "Tidy up now" was done.
#[test]
fn the_undo_button_of_a_message_undoes_its_session() {
    let mut rig = rig_with_moves("ownundo", |r| {
        [(100, "tidy1.txt"), (200, "new.txt"), (100, "tidy2.txt"), (200, "new2.txt")]
            .map(|(session, name)| (session, r.inbox.join(name), r.sorted.join(name)))
            .to_vec()
    });
    let back = |names: &[&str]| names.iter().all(|n| exists(&rig.inbox.join(n)) && !exists(&rig.sorted.join(n)));
    rig.send(EngineCmd::UndoSession(100));
    assert_eq!(undo_toast(&rig), (2, 0, 0));
    assert!(back(&["tidy1.txt", "tidy2.txt"]) && exists(&rig.sorted.join("new.txt")) && exists(&rig.sorted.join("new2.txt")));
    assert_eq!(undo_and_wait(&rig), (2, 0, 0));
    assert!(back(&["new.txt", "new2.txt"]));
    rig.stop();
}

#[test]
fn undo_waits_for_a_missing_drive() {
    let Some(drive) = unmounted_drive() else {
        println!("every drive letter is in use; skipped");
        return;
    };
    let mut rig = rig_with_moves("undodrive", |r| {
        vec![
            (1, r.inbox.join("old.txt"), r.sorted.join("old.txt")),
            (2, r.inbox.join("usb.txt"), drive.join("nousort-missing").join("usb.txt")),
        ]
    });
    // Nothing is given up: the session stays the one to undo.
    assert_eq!(undo_and_wait(&rig), (0, 1, 1));
    assert!(!exists(&rig.inbox.join("old.txt")), "the older session is not touched yet");
    // Still stuck: it is tried again, then the one before is undone.
    assert_eq!(undo_and_wait(&rig), (0, 1, 1));
    assert_eq!(undo_toast(&rig), (1, 0, 0));
    assert_eq!(read(&rig.inbox.join("old.txt")), "x");
    rig.stop();
    let j = rig.journal();
    assert!(j.is_undone(1) && !j.is_undone(2));
    assert_eq!(j.last_session(), Some(2));
}

#[test]
fn partly_undone_session_survives_a_restart() {
    let Some(drive) = unmounted_drive() else {
        println!("every drive letter is in use; skipped");
        return;
    };
    let mut rig = rig_with_moves("undopart", |r| {
        vec![
            (7, r.inbox.join("here.txt"), r.sorted.join("here.txt")),
            (7, r.inbox.join("usb.txt"), drive.join("nousort-missing").join("usb.txt")),
        ]
    });
    assert_eq!(undo_and_wait(&rig), (1, 1, 1));
    assert_eq!(read(&rig.inbox.join("here.txt")), "x");
    rig.stop();
    let j = rig.journal();
    assert_eq!(j.last_session(), Some(7));
    assert_eq!(j.undo_plan(7).len(), 1, "only the file on the missing drive is left");
}

#[test]
fn undo_gives_up_on_a_file_that_is_gone() {
    let mut rig = rig_with_moves("undogone", |r| vec![(3, r.inbox.join("a.txt"), r.sorted.join("a.txt"))]);
    fs::remove_file(rig.sorted.join("a.txt")).unwrap();
    assert_eq!(undo_and_wait(&rig), (0, 1, 0));
    rig.stop();
    let j = rig.journal();
    assert_eq!(j.last_session(), None);
    assert!(!j.is_undone(3), "it is not back, and the journal does not say so");
}

#[test]
fn putting_back_an_earlier_session_first_changes_nothing() {
    let place = |r: &Rig, dir: &str| r.tmp.path().join(dir).join("a.txt");
    let mut rig = rig_with_moves("undoorder", |r| {
        vec![(1, place(r, "one"), place(r, "two")), (2, place(r, "two"), place(r, "three")), (1, place(r, "b"), r.sorted.join("b.txt"))]
    });
    let [one, two, three] = ["one", "two", "three"].map(|d| place(&rig, d));
    fs::remove_file(&two).unwrap(); // session 2 took it to three
    rig.send(EngineCmd::PutBackSession(1));
    let (restored, failed, waiting, not_back) = undo_toast_with_files(&rig);
    assert_eq!((restored, failed, waiting), (1, 1, 0));
    assert_eq!((not_back.len(), &not_back[0].path, not_back[0].later), (1, &two, false));
    assert!(not_back[0].why.contains(&three.display().to_string()), "{}", not_back[0].why);
    let j = rig.journal();
    assert!(!j.is_undone(1), "one of its files is elsewhere");
    assert_eq!(j.left_to_undo(1).len(), 1);

    // In the right order both work.
    assert_eq!(undo_and_wait(&rig), (1, 0, 0));
    assert!(exists(&two) && !exists(&three));
    assert_eq!(undo_and_wait(&rig), (1, 0, 0));
    assert!(exists(&one) && !exists(&two));
    rig.stop();
    let j = rig.journal();
    assert!(j.is_undone(1) && j.is_undone(2));
}

#[test]
fn file_left_in_place_long_ago_is_still_left_alone() {
    let (mut rig, tx) = Rig::new("keptold");
    let (left, changed) = (rig.inbox.join("left.txt"), rig.inbox.join("changed.txt"));
    write(&left, "mine");
    write(&changed, "mine");
    let mut kept = KeptSet::new();
    let sixty_days_ago = now() - 60 * 86_400;
    for (p, size) in [(&left, 4), (&changed, 3)] {
        kept.insert(p, size, fsops::observe(p).unwrap().modified, sixty_days_ago);
    }
    kept.save(&rig.opts().kept_file).unwrap();
    rig.engine = Some(engine::start(rig.config(Mode::Automatic, false, now() - 5), rig.opts(), tx));
    wait_for(20, "the changed file is sorted", || !exists(&changed));
    stays(2, "the file left in place stays", || exists(&left));
    rig.stop();
}

#[test]
fn what_was_kept_just_before_a_kill_stays() {
    let (mut rig, tx) = Rig::new("keptkill");
    let o = rig.opts();
    let (left, other) = (rig.inbox.join("left.txt"), rig.inbox.join("other.txt"));
    write(&left, "mine");
    write(&other, "mine");
    // Both waited in Review. "Leave it" was written down, and nousort killed
    // before the two lists were written again.
    let item = |p: &Path| ReviewItem {
        path: p.to_path_buf(),
        source_folder: rig.inbox.clone(),
        size: 4,
        dest: Some(rig.sorted.join("Text")),
        name: None,
        action: ReviewAction::Move,
        duplicate_of: None,
        checked: true,
        reason: None,
        dest_by_user: Some(false),
    };
    let mut review = ReviewQueue::new();
    assert!(review.add(item(&left)) && review.add(item(&other)));
    review.save(&o.review_file).unwrap();
    KeptSet::new().save(&o.kept_file).unwrap();
    let mut kept = KeptSet::new();
    kept.insert(&left, 4, fsops::observe(&left).unwrap().modified, now());
    kept.save_news(&o.kept_file).unwrap();
    rig.engine = Some(engine::start(rig.config(Mode::Manual, false, now() - 5), rig.opts(), tx));
    let s = rig.wait_state(20, "only the other one waits", |s| s.review_count == 1);
    assert_eq!(s.review.added[0].path, other);
    rig.send(EngineCmd::Tidy);
    stays(3, "the file left in place stays", || exists(&left));
    rig.stop();
    assert!(!KeptSet::news_file(&o.kept_file).exists(), "it is in the list now");
    assert!(KeptSet::read_only(&o.kept_file).contains(&left));
}

#[test]
fn stale_toast_undo_is_refused() {
    let mut rig = Rig::start("undostale", |r| r.config(Mode::Automatic, false, now() - 5));
    let src = rig.inbox.join("note.txt");
    write(&src, "x");
    let dest = rig.sorted.join("Text").join("note.txt");
    wait_for(20, "moved", || exists(&dest));
    let id = rig.journal().last_session().unwrap();
    rig.send(EngineCmd::UndoSession(id + 1000));
    let end = deadline(10);
    let mut stale = false;
    while Instant::now() < end && !stale {
        if let Some(EngineEvent::Toast(engine::ToastKind::UndoStale)) = rig.next(Duration::from_millis(200)) {
            stale = true;
        }
    }
    assert!(stale, "stale session refused with a toast");
    assert!(exists(&dest), "nothing undone");
    rig.send(EngineCmd::UndoSession(id));
    wait_for(10, "current session undone", || exists(&src));
    rig.stop();
}

#[test]
fn nested_manual_folder_stays_manual() {
    let (mut rig, tx) = Rig::new("nested");
    let inner = rig.inbox.join("inner");
    fs::create_dir_all(&inner).unwrap();
    let mut cfg = rig.config(Mode::Automatic, true, now() - 5);
    // Added later than the files below: its own date decides, not the outer one's.
    cfg.folders.push(WatchedFolder { path: abs(&inner), mode: Mode::Manual, subfolders: false, added_at: now() - 5 });
    rig.engine = Some(engine::start(cfg, rig.opts(), tx));
    let in_inner = inner.join("plan.txt");
    write(&in_inner, "manual");
    let s = rig.wait_state(20, "nested file in review", |s| s.review_count == 1);
    assert_eq!(s.review.added[0].path, in_inner);
    assert!(s.review.added[0].reason.is_none(), "Manual, not backlog: {:?}", s.review.added[0].reason);
    // A file deeper than the Manual folder (which has Subfolders off) is not
    // taken over by the Automatic outer folder.
    let deeper = inner.join("sub").join("deep.txt");
    write(&deeper, "deep");
    stays(4, "deeper file left alone", || exists(&deeper));
    // The outer folder still works.
    let outer = rig.inbox.join("note.txt");
    write(&outer, "auto");
    wait_for(20, "outer file moved", || exists(&rig.sorted.join("Text").join("note.txt")));
    assert!(exists(&in_inner));
    rig.stop();
}

#[test]
fn a_junction_in_a_watched_folder_is_not_followed() {
    let mut rig = Rig::start("junction", |r| r.config(Mode::Automatic, true, now() - 5));
    let outside = rig.tmp.path().join("outside");
    let (theirs, deep) = (outside.join("theirs.txt"), outside.join("deep").join("too.txt"));
    write(&theirs, "not in the inbox");
    write(&deep, "not in the inbox");
    let link = rig.inbox.join("link");
    junction(&link, &outside);
    assert!(exists(&link.join("theirs.txt")));
    // By event for the link, for files behind it, and by a walk.
    for p in [link.clone(), link.join("theirs.txt"), link.join("deep"), link.join("deep").join("too.txt")] {
        rig.send(EngineCmd::Watch(nousort::watch::WatchEvent::Changed(p)));
    }
    rig.send(EngineCmd::Watch(nousort::watch::WatchEvent::Overflow(rig.inbox.clone())));
    write(&rig.inbox.join("mine.txt"), "in the inbox");
    wait_for(20, "the inbox is sorted", || exists(&rig.sorted.join("Text").join("mine.txt")));
    stays(4, "files behind the link stay", || exists(&theirs) && exists(&deep));
    rig.stop();
    assert_eq!(rig.journal().entries().len(), 1);
    fs::remove_dir(&link).unwrap(); // the link only
    assert!(exists(&theirs));
}

/// The rule's destination is a link to a folder in the inbox: a file in it is
/// where it belongs, and is not renamed again and again.
#[test]
fn a_destination_that_links_to_the_own_folder_is_the_own_folder() {
    let (mut rig, tx) = Rig::new("destlink");
    let (real, link) = (rig.inbox.join("texts"), rig.tmp.path().join("link"));
    fs::create_dir_all(&real).unwrap();
    junction(&link, &real);
    let mut c = rig.config(Mode::Automatic, true, now() - 5);
    c.rules[0].dest = Some(abs(&link));
    c.rules[0].rename = Some("x {name}".into());
    rig.engine = Some(engine::start(c, rig.opts(), tx));
    write(&real.join("here.txt"), "already there");
    write(&rig.inbox.join("new.txt"), "new");
    wait_for(20, "the new one is sorted", || exists(&real.join("x new.txt")));
    stays(6, "both keep their name", || exists(&real.join("here.txt")) && exists(&real.join("x new.txt")));
    rig.stop();
    assert_eq!(rig.journal().entries().len(), 1);
    fs::remove_dir(&link).unwrap(); // the link only
}

/// The user moved the folder of a duplicate to its destination while nousort was
/// closed, and left a link in its place: there is only one file now.
#[test]
fn a_review_duplicate_that_became_the_kept_file_stays() {
    for whole_folder in [false, true] {
        let mut rig = Rig::start("dupislink", |r| r.config(Mode::Manual, true, now() - 5));
        let dir = if whole_folder { rig.inbox.clone() } else { rig.inbox.join("invoices") };
        let (file, text) = (dir.join("a.txt"), rig.sorted.join("Text"));
        let copy = text.join("a.txt");
        write(&copy, "the same");
        write(&file, "the same");
        let s = rig.wait_state(20, "in review", |s| s.review_count == 1);
        assert_eq!(s.review.added[0].duplicate_of.as_deref(), Some(copy.as_path()));
        let cfg = rig.config(Mode::Manual, true, now() - 5);
        rig.stop();
        fs::remove_dir_all(&dir).unwrap();
        junction(&dir, &text);
        rig.start_again(cfg);
        rig.send(EngineCmd::ReviewProcess { paths: vec![file.clone()], delete: vec![file.clone()], clean_up: vec![], recycle_instead: false });
        // Behind a link now, or, when the watched folder itself is the link, in
        // its destination already: there is nothing left to decide.
        rig.wait_state(20, "out of Review", |s| s.review_count == 0);
        stays(2, "the only copy is still there", || exists(&copy));
        rig.stop();
        assert!(rig.journal().entries().is_empty(), "nothing was removed");
        fs::remove_dir(&dir).unwrap(); // the link only
        assert_eq!(read(&copy), "the same");
    }
}

/// The same the other way round, and while nousort runs: the destination became a
/// link to the watched folder. The copy it knows of is the file itself.
#[test]
fn a_review_duplicate_whose_kept_copy_became_the_file_itself_stays() {
    let mut rig = Rig::start("keptislink", |r| r.config(Mode::Manual, false, now() - 5));
    let (file, text) = (rig.inbox.join("a.txt"), rig.sorted.join("Text"));
    let copy = text.join("a.txt");
    write(&copy, "the same");
    write(&file, "the same");
    let s = rig.wait_state(20, "in review", |s| s.review_count == 1);
    assert_eq!(s.review.added[0].duplicate_of.as_deref(), Some(copy.as_path()));
    fs::remove_dir_all(&text).unwrap();
    junction(&text, &rig.inbox);
    assert_eq!(read(&copy), "the same");
    rig.send(EngineCmd::ReviewProcess { paths: vec![file.clone()], delete: vec![file.clone()], clean_up: vec![], recycle_instead: false });
    let says_so = |s: &StateSnapshot| s.review.added.iter().any(|i| i.reason.as_ref().is_some_and(|r| r.contains("Same file")));
    rig.wait_state(20, "it says why", says_so);
    stays(2, "the only copy is still there", || exists(&file));
    rig.stop();
    assert!(rig.journal().entries().is_empty(), "nothing was removed");
    fs::remove_dir(&text).unwrap(); // the link only
    assert_eq!(read(&file), "the same");
}

#[test]
fn file_already_in_destination_left_alone() {
    // The watched folder is also the Text rule's destination.
    let (mut rig, tx) = Rig::new("indest");
    let mut cfg = rig.config(Mode::Automatic, false, now() - 5);
    cfg.rules[0].dest = Some(abs(&rig.inbox));
    rig.engine = Some(engine::start(cfg, rig.opts(), tx));
    let content = format!("same {}", now());
    let x = rig.inbox.join("x.txt");
    write(&x, &content);
    let copy = rig.inbox.join("x - Copy.txt");
    write(&copy, &content);
    stays(5, "neither copy is touched", || exists(&x) && exists(&copy));
    let s = rig.wait_state(5, "state", |_| true);
    assert_eq!(s.review_count, 0, "nothing queued");
    assert_eq!(s.dupes_today, 0, "nothing recycled");
    rig.stop();
    assert!(rig.journal().entries().is_empty());
}

#[test]
fn kept_files_survive_restart() {
    let (mut rig, tx) = Rig::new("keptrestart");
    let src = rig.inbox.join("note.txt");
    write(&src, "x");
    // Backlog (folder added after the file) → Review; the user skips it.
    let cfg = rig.config(Mode::Automatic, false, now() + 2);
    rig.engine = Some(engine::start(cfg, rig.opts(), tx));
    rig.wait_state(20, "in review", |s| s.review_count == 1);
    rig.send(EngineCmd::ReviewSkip(vec![src.clone()]));
    rig.wait_state(5, "review empty", |s| s.review_count == 0);
    rig.stop();
    assert!(exists(&rig.opts().kept_file), "kept.json written");

    // Restart in Automatic mode with an older date: the skipped file stays.
    let (tx, rx) = mpsc::channel();
    rig.events = rx;
    rig.last = None;
    let cfg = rig.config(Mode::Automatic, false, now() - 60);
    rig.engine = Some(engine::start(cfg, rig.opts(), tx));
    stays(4, "kept file not moved after restart", || exists(&src));
    // A change makes it a new file again.
    std::thread::sleep(Duration::from_millis(1100));
    write(&src, "changed content");
    wait_for(20, "changed file moved", || exists(&rig.sorted.join("Text").join("note.txt")));
    rig.stop();
}

#[test]
fn partial_names() {
    assert!(fsops::is_partial("a.jpg.nousort-partial"));
    assert!(fsops::is_partial("A.JPG.NOUSORT-PARTIAL"));
    assert!(!fsops::is_partial("a.jpg"));
    let t = TempDir::new("partial");
    write(&t.path().join("x.bin.nousort-partial"), "p");
    write(&t.path().join("y.bin"), "y");
    let left = fsops::partial_leftovers(t.path());
    assert_eq!(left.len(), 1);
}

#[test]
fn partial_copy_never_sorted() {
    let mut rig = Rig::start("partialskip", |r| r.config(Mode::Automatic, false, now() - 5));
    let p = rig.inbox.join("note.txt.nousort-partial");
    write(&p, "half");
    stays(4, "partial copy left alone", || exists(&p));
    let s = rig.wait_state(5, "state", |_| true);
    assert_eq!(s.review_count, 0);
    rig.stop();
}

#[test]
fn undo_with_original_taken_restores_numbered() {
    let mut rig = Rig::start("undotaken", |r| r.config(Mode::Automatic, false, now() - 5));
    let src = rig.inbox.join("note.txt");
    write(&src, "original");
    let dest = rig.sorted.join("Text").join("note.txt");
    wait_for(20, "moved", || exists(&dest));
    // Paused: a new file with the same name arrives and stays.
    rig.send(EngineCmd::Pause(None));
    rig.wait_state(5, "paused", |s| s.paused_until.is_some());
    write(&src, "newcomer");
    stays(3, "paused engine leaves the newcomer", || exists(&src));
    rig.send(EngineCmd::Undo);
    let back = rig.inbox.join("note (2).txt");
    wait_for(10, "restored as note (2).txt", || exists(&back));
    assert_eq!(read(&back), "original");
    assert_eq!(read(&src), "newcomer");
    assert!(!exists(&dest));
    rig.stop();
}

#[test]
fn config_change_applies_new_rules() {
    let (mut rig, tx) = Rig::new("cfgchange");
    let cfg = rig.config(Mode::Automatic, false, now() - 5);
    rig.engine = Some(engine::start(cfg.clone(), rig.opts(), tx));
    let src = rig.inbox.join("thing.xyz");
    write(&src, "no rule yet");
    stays(3, "unmatched file left in place", || exists(&src));
    let mut cfg = cfg;
    cfg.rules[2].exts.push("xyz".into());
    rig.send(EngineCmd::ConfigChanged(cfg, 1));
    wait_for(20, "moved after the new rule", || exists(&rig.sorted.join("Data").join("thing.xyz")));
    rig.stop();
}

#[test]
fn config_change_keeps_engine_pause() {
    let (mut rig, tx) = Rig::new("cfgpause");
    let cfg = rig.config(Mode::Automatic, false, now() - 5);
    rig.engine = Some(engine::start(cfg.clone(), rig.opts(), tx));
    rig.send(EngineCmd::Pause(None));
    rig.wait_state(5, "paused", |s| s.paused_until == Some(i64::MAX));
    // A settings save carries a stale copy without the pause: it must not resume.
    let mut stale = cfg;
    stale.paused_until = None;
    stale.settings.stable_secs = 2;
    rig.send(EngineCmd::ConfigChanged(stale, 7));
    std::thread::sleep(Duration::from_millis(500)); // every command is followed by a state update
    let s = rig.wait_state(5, "still paused", |s| s.paused_until.is_some());
    assert_eq!(s.paused_until, Some(i64::MAX));
    let src = rig.inbox.join("held.txt");
    write(&src, "paused");
    stays(4, "nothing moves while paused", || exists(&src));
    rig.send(EngineCmd::Resume);
    wait_for(20, "moved after resume", || exists(&rig.sorted.join("Text").join("held.txt")));
    rig.stop();
}

#[test]
fn scan_duplicates_removed_and_undone() {
    let mut rig = Rig::start("scanrm", |r| r.config(Mode::Manual, false, now() - 5));
    let elsewhere = rig.tmp.path().join("elsewhere");
    let unique = format!("scan copy {}", SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos());
    let keep = elsewhere.join("a").join("photo.bin");
    let extra = elsewhere.join("b").join("photo.bin");
    let changed = elsewhere.join("c").join("photo.bin");
    write(&keep, &unique);
    write(&extra, &unique);
    write(&changed, &format!("{unique}!"));
    rig.send(EngineCmd::RemoveDuplicates {
        pairs: vec![(extra.clone(), keep.clone()), (changed.clone(), keep.clone()), (keep.clone(), keep.clone())],
        delete: vec![],
        recycle_instead: false,
    });
    wait_for(20, "extra copy removed", || !exists(&extra));
    // One after the other: the second is looked at after the first is gone.
    let refused = |s: &StateSnapshot| s.recent.iter().any(|a| a.from == changed && matches!(a.result, ActivityResult::Skipped(_)));
    let s = rig.wait_state(20, "the other one was refused, and that is all", |s| refused(s) && s.job.is_none());
    assert_eq!((s.dupes_today, s.freed_today), (1, unique.len() as u64));
    assert!(exists(&keep), "the kept copy stays");
    assert!(exists(&changed), "a copy that differs is never removed");

    rig.send(EngineCmd::Undo);
    wait_for(20, "removed copy restored by undo", || exists(&extra));
    assert_eq!(read(&extra), unique);
    rig.stop();
    let j = rig.journal();
    assert_eq!(j.entries().len(), 1);
    assert_eq!(j.entries()[0].action, nousort::core::Action::Recycled);
}

/// The rig with permanent removal (keeps the Recycle Bin out of these tests).
fn permanent_rig(tag: &str) -> Rig {
    Rig::start(tag, |r| {
        let mut c = r.config(Mode::Manual, false, now() - 5);
        c.settings.remove = RemoveMode::Permanent;
        c
    })
}

fn wait_activity(rig: &mut Rig, secs: u64, what: &str, path: &Path) -> ActivityResult {
    let end = deadline(secs);
    loop {
        let left = end.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "timed out waiting for activity: {what}");
        match rig.next(left.min(Duration::from_millis(200))) {
            Some(EngineEvent::Activity(a)) if a.from == path => return a.result,
            Some(EngineEvent::State(s)) => rig.last = Some(s),
            _ => {}
        }
    }
}

#[test]
fn scan_removal_chain_keeps_one_copy() {
    let mut rig = permanent_rig("scanchain");
    let unique = format!("chain {}", SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos());
    let a = rig.tmp.path().join("x").join("a.bin");
    let b = rig.tmp.path().join("y").join("b.bin");
    write(&a, &unique);
    write(&b, &unique);
    // Each copy names the other as the one to keep.
    rig.send(EngineCmd::RemoveDuplicates { pairs: vec![(a.clone(), b.clone()), (b.clone(), a.clone())], delete: vec![a.clone(), b.clone()], recycle_instead: false });
    assert!(matches!(wait_activity(&mut rig, 20, "a removed", &a), ActivityResult::Deleted));
    assert!(matches!(wait_activity(&mut rig, 20, "b kept", &b), ActivityResult::Skipped(_)));
    assert_eq!([exists(&a), exists(&b)].iter().filter(|e| **e).count(), 1, "exactly one survivor");
    assert!(exists(&b));
    rig.stop();
}

#[test]
fn scan_removal_skips_when_keeper_gone_or_unconfirmed() {
    let mut rig = permanent_rig("scankeeper");
    let unique = format!("keeper {}", SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos());
    let keep = rig.tmp.path().join("k").join("f.bin");
    let copy = rig.tmp.path().join("c").join("f.bin");
    write(&keep, &unique);
    write(&copy, &unique);

    // Permanent mode, and the user said yes to another file: nothing is deleted.
    let other = rig.tmp.path().join("c").join("other.bin");
    rig.send(EngineCmd::RemoveDuplicates { pairs: vec![(copy.clone(), keep.clone())], delete: vec![other], recycle_instead: false });
    match wait_activity(&mut rig, 20, "unconfirmed skip", &copy) {
        ActivityResult::Skipped(why) => assert!(why.contains("confirmation"), "{why}"),
        other => panic!("{other:?}"),
    }
    assert!(exists(&copy));

    // The copy to keep was deleted before the removal ran: the other copy stays.
    fs::remove_file(&keep).unwrap();
    rig.send(EngineCmd::RemoveDuplicates { pairs: vec![(copy.clone(), keep.clone())], delete: vec![copy.clone()], recycle_instead: false });
    match wait_activity(&mut rig, 20, "keeper gone skip", &copy) {
        ActivityResult::Skipped(why) => assert!(why.contains("gone"), "{why}"),
        other => panic!("{other:?}"),
    }
    assert!(exists(&copy), "the last copy is never removed");
    rig.stop();
    assert!(rig.journal().entries().is_empty());
}

#[test]
fn scan_removal_recycle_instead_in_permanent_mode() {
    let mut rig = permanent_rig("scanrecycle");
    let unique = format!("recycle instead {}", SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos());
    let keep = rig.tmp.path().join("k").join("g.bin");
    let copy = rig.tmp.path().join("c").join("g.bin");
    write(&keep, &unique);
    write(&copy, &unique);
    // "Use the Recycle Bin instead": no permanent confirmation needed, nothing deleted for good.
    rig.send(EngineCmd::RemoveDuplicates { pairs: vec![(copy.clone(), keep.clone())], delete: vec![], recycle_instead: true });
    assert!(matches!(wait_activity(&mut rig, 20, "copy recycled", &copy), ActivityResult::Duplicate));
    assert!(!exists(&copy));
    assert!(exists(&keep));
    // Put it back so the Recycle Bin is left as it was.
    rig.send(EngineCmd::Undo);
    wait_for(20, "recycled copy restored by undo", || exists(&copy));
    rig.stop();
    let j = rig.journal();
    assert_eq!(j.entries().len(), 1);
    assert_eq!(j.entries()[0].action, nousort::core::Action::Recycled);
}

#[test]
fn engine_saves_config_and_answers() {
    let (mut rig, tx) = Rig::new("cfgsave");
    let cfg_file = rig.tmp.path().join("cfg").join("config.toml");
    let mut opts = rig.opts();
    opts.config_file = Some(cfg_file.clone());
    let cfg = rig.config(Mode::Automatic, false, now() - 5);
    rig.engine = Some(engine::start(cfg.clone(), opts, tx));
    rig.send(EngineCmd::Pause(None));
    rig.wait_state(5, "paused", |s| s.paused_until == Some(i64::MAX));
    let mut changed = cfg;
    changed.paused_until = None; // stale copy from the page
    changed.settings.stable_secs = 9;
    rig.send(EngineCmd::ConfigChanged(changed, 42));
    let end = deadline(10);
    loop {
        assert!(Instant::now() < end, "no ConfigSaved answer");
        if let Some(EngineEvent::ConfigSaved { seq, error }) = rig.next(Duration::from_millis(200)) {
            assert_eq!((seq, error), (42, None));
            break;
        }
    }
    let saved = Config::load(&cfg_file).unwrap();
    assert_eq!(saved.settings.stable_secs, 9);
    assert_eq!(saved.paused_until, Some(i64::MAX), "the engine's pause is what gets saved");
    rig.stop();
}

#[test]
fn overflow_rescan_catches_all() {
    const N: usize = 3000;
    let mut rig = Rig::start("flood", |r| r.config(Mode::Automatic, false, now() - 5));
    let started = Instant::now();
    for i in 0..N {
        write(&rig.inbox.join(format!("f{i:05}.txt")), &format!("file number {i}"));
    }
    println!("3000 files written in {:?}", started.elapsed());
    let text = rig.sorted.join("Text");
    let mut last_print = Instant::now();
    let (mut first, mut half) = (None, None);
    wait_for(60, "all 3000 files moved", || {
        let n = count_files(&text);
        if n > 0 {
            first.get_or_insert_with(Instant::now);
        }
        if n >= N / 2 {
            half.get_or_insert_with(Instant::now);
        }
        if last_print.elapsed() > Duration::from_secs(5) {
            last_print = Instant::now();
            println!("{:?}: {n} moved", started.elapsed());
        }
        n == N
    });
    let took = started.elapsed();
    assert_eq!(count_files(&rig.inbox), 0);
    println!("3000 files moved in {took:?}");
    // How long one file takes is up to the PC, where a virus scanner looks into
    // each new file. But it must not get longer the more files went before.
    let half = half.unwrap();
    let (before, after) = (half - first.unwrap(), half.elapsed());
    assert!(after < before * 2 + Duration::from_secs(5), "{before:?} for the first half, {after:?} for the second");
    let s = rig.wait_state(5, "moved_today = 3000", |s| s.moved_today as usize == N);
    assert!(s.recent.len() <= 50);
    rig.stop();
    assert_eq!(rig.journal().entries().len(), N);
}

/// A drive letter with nothing mounted, if there is one.
fn unmounted_drive() -> Option<PathBuf> {
    (b'D'..=b'Z').rev().map(|c| PathBuf::from(format!("{}:\\", c as char))).find(|p| fsops::drive_missing(p))
}

#[test]
fn missing_destination_drive_makes_the_rule_wait() {
    let Some(drive) = unmounted_drive() else {
        println!("every drive letter is in use; skipped");
        return;
    };
    let dest = drive.join("nousort-missing").join("Text");
    let mut rig = Rig::start("nodrive", |r| {
        let mut c = r.config(Mode::Automatic, false, now() - 5);
        c.rules[0].dest = Some(abs(&dest));
        c
    });
    let src = rig.inbox.join("note.txt");
    write(&src, "stays");
    let waits = |s: &StateSnapshot| s.waiting.iter().any(|w| w.dest == dest && !w.full);
    let s = rig.wait_state(20, "rule waits", waits);
    assert!(s.recent.iter().any(|a| a.from == src && matches!(a.result, ActivityResult::Skipped(_))));
    assert!(s.warnings.is_empty(), "{:?}", s.warnings);
    // A drive event without the drive: still waiting, the file is not touched.
    rig.send(EngineCmd::DrivesChanged);
    stays(3, "file stays in the inbox", || exists(&src));
    rig.wait_state(5, "still waiting", waits);
    rig.stop();
    assert!(rig.journal().entries().is_empty());
}

/// `subst` gives a free letter to a folder, which is what plugging a drive in
/// looks like to nousort. Removed again on drop.
struct Subst(String);

impl Subst {
    fn mount(letter: &Path, target: &Path) -> Subst {
        let letter = letter.display().to_string().trim_end_matches('\\').to_string();
        let ok = std::process::Command::new("subst").arg(&letter).arg(target).status().unwrap().success();
        assert!(ok, "subst {letter}");
        Subst(letter)
    }
}

impl Drop for Subst {
    fn drop(&mut self) {
        let _ = std::process::Command::new("subst").arg(&self.0).arg("/D").status();
    }
}

#[test]
fn rule_goes_on_when_its_drive_is_back() {
    // The lowest free letter: `unmounted_drive` (the highest) has to stay
    // missing for the tests that run at the same time.
    let free = (b'D'..=b'Z').map(|c| PathBuf::from(format!("{}:\\", c as char))).find(|p| fsops::drive_missing(p));
    let Some(drive) = free.filter(|d| Some(d) != unmounted_drive().as_ref()) else {
        println!("no two free drive letters; skipped");
        return;
    };
    let dest = drive.join("Text");
    let mut rig = Rig::start("driveback", |r| {
        let mut c = r.config(Mode::Automatic, false, now() - 5);
        c.rules[0].dest = Some(abs(&dest));
        c
    });
    let src = rig.inbox.join("note.txt");
    write(&src, "goes on");
    rig.wait_state(20, "rule waits", |s| s.waiting.iter().any(|w| w.dest == dest));
    assert!(exists(&src));

    let plugged = rig.tmp.path().join("stick");
    fs::create_dir_all(&plugged).unwrap();
    let _subst = Subst::mount(&drive, &plugged);
    rig.send(EngineCmd::DrivesChanged);
    wait_for(30, "moved after the drive came back", || !exists(&src));
    assert_eq!(read(&plugged.join("Text").join("note.txt")), "goes on");
    rig.wait_state(5, "no longer waiting", |s| s.waiting.is_empty());
    rig.stop();
}

#[test]
fn unusable_destination_folder_reports_failure() {
    // `sorted` is a file, so `sorted\Text` can never be created: the move
    // fails with a reason (the source is still there, so it is not "gone").
    let mut rig = Rig::start("baddest", |r| r.config(Mode::Automatic, false, now() - 5));
    write(&rig.sorted, "not a folder");
    let src = rig.inbox.join("note.txt");
    write(&src, "stays");
    let s = rig.wait_state(20, "failed activity", |s| {
        s.recent.iter().any(|a| a.from == src && matches!(&a.result, ActivityResult::Failed(r) if !r.is_empty()))
    });
    assert_eq!(s.moved_today, 0);
    assert!(exists(&src));
    rig.stop();
}

#[test]
fn overflow_event_rescans_folder() {
    use std::os::windows::fs::OpenOptionsExt;
    use std::io::Write as _;
    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
    let mut rig = Rig::start("overflowcmd", |r| r.config(Mode::Automatic, false, now() - 5));
    // A hidden file is skipped; un-hiding it makes no watch event (attribute
    // changes are not watched), so only a rescan can find it.
    let src = rig.inbox.join("shy.txt");
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .attributes(FILE_ATTRIBUTE_HIDDEN)
        .open(fsops::verbatim(&src))
        .unwrap();
    f.write_all(b"peekaboo").unwrap();
    drop(f);
    stays(3, "hidden file skipped", || exists(&src));
    let st = std::process::Command::new("attrib").arg("-h").arg(&src).status().unwrap();
    assert!(st.success());
    assert!(!fsops::attrs(&src).unwrap().hidden);
    stays(3, "no event for the attribute change", || exists(&src));
    rig.send(EngineCmd::Watch(nousort::watch::WatchEvent::Overflow(rig.inbox.clone())));
    wait_for(20, "rescan after Overflow moved the file", || exists(&rig.sorted.join("Text").join("shy.txt")));
    rig.stop();
}

#[test]
fn unicode_name_moved_and_undone() {
    let mut rig = Rig::start("unicode", |r| r.config(Mode::Automatic, false, now() - 5));
    let name = "résumé 😀 日本語 ✓.txt";
    let src = rig.inbox.join(name);
    write(&src, "unicode");
    let dest = rig.sorted.join("Text").join(name);
    wait_for(20, "unicode file moved", || exists(&dest));
    assert_eq!(read(&dest), "unicode");
    rig.wait_state(5, "moved_today = 1", |s| s.moved_today == 1 && s.recent.iter().any(|a| a.name == name));
    rig.send(EngineCmd::Undo);
    wait_for(10, "unicode file back", || exists(&src));
    rig.stop();
    let j = rig.journal();
    assert_eq!(j.entries()[0].from, src);
    assert_eq!(j.entries()[0].to.as_deref(), Some(dest.as_path()));
}

#[test]
fn long_path_duplicate_goes_to_review() {
    let mut rig = Rig::start("longdup", |r| r.config(Mode::Automatic, false, now() - 5));
    let name = format!("{}.txt", "l".repeat(220));
    let src = rig.inbox.join(&name);
    assert!(src.as_os_str().len() >= 260, "{}", src.display());
    let existing = rig.sorted.join("Text").join(&name);
    write(&existing, "same bytes");
    write(&src, "same bytes");
    assert!(!fsops::can_recycle(&src, 10), "paths of 260+ units are never recycled");
    rig.wait_state(20, "long-path duplicate in review", |s| s.review_count == 1);
    stays(2, "never removed in the background", || exists(&src));
    rig.stop();
    let q = rig.review();
    assert_eq!(q.get(&src).unwrap().duplicate_of.as_deref(), Some(existing.as_path()));
    assert!(rig.journal().entries().is_empty());
}

#[test]
fn journal_write_failure_keeps_undo_and_reviews_duplicates() {
    let (mut rig, tx) = Rig::new("nojournal");
    // The journal's folder is a file: every append fails.
    let blocker = rig.tmp.path().join("blocked");
    write(&blocker, "a file, not a folder");
    let mut opts = rig.opts();
    opts.journal_file = blocker.join("journal.jsonl");
    let cfg = rig.config(Mode::Automatic, false, now() - 5);
    rig.engine = Some(engine::start(cfg, opts, tx));

    let src = rig.inbox.join("note.txt");
    write(&src, "hello");
    let dest = rig.sorted.join("Text").join("note.txt");
    wait_for(20, "moved without a journal file", || exists(&dest));
    rig.wait_state(5, "journal warning shown", |s| s.warnings.len() == 1);
    // Undo still works from memory.
    rig.send(EngineCmd::Undo);
    wait_for(10, "undone from memory", || exists(&src) && !exists(&dest));

    // Duplicates are not recycled while the journal cannot be written.
    let existing = rig.sorted.join("Data").join("blob.dat");
    write(&existing, "identical");
    let dup = rig.inbox.join("blob.dat");
    write(&dup, "identical");
    rig.wait_state(20, "duplicate in review", |s| s.review_count == 1);
    stays(2, "duplicate kept", || exists(&dup));
    let s = rig.wait_state(5, "still one warning", |s| s.warnings.len() == 1);
    assert_eq!(s.warnings.len(), 1, "warned once: {:?}", s.warnings);
    rig.stop();
}

#[test]
fn undo_leftover_warned_and_left_alone() {
    let (mut rig, tx) = Rig::new("leftover");
    let left = rig.inbox.join("photo.txt.nousort-undo");
    write(&left, "displaced");
    let cfg = rig.config(Mode::Automatic, false, now() - 5);
    rig.engine = Some(engine::start(cfg, rig.opts(), tx));
    let shown = left.display().to_string();
    rig.wait_state(20, "leftover warning", |s| s.warnings.iter().any(|w| w.contains(&shown)));
    stays(2, "leftover not touched", || exists(&left));
    rig.stop();
    assert!(rig.review().is_empty());
}

#[test]
fn dead_watch_is_rearmed() {
    let mut rig = Rig::start("rearm", |r| r.config(Mode::Automatic, false, now() - 5));
    rig.wait_state(10, "watching", |s| s.folders.first().is_some_and(|f| f.watching));
    fs::remove_dir_all(&rig.inbox).unwrap();
    let s = rig.wait_state(20, "folder not watched, with a reason", |s| {
        s.folders.first().is_some_and(|f| !f.watching && f.error.is_some())
    });
    println!("watch error: {:?}", s.folders[0].error);
    // The folder comes back: watched again, and new files are handled.
    wait_for(10, "inbox recreated", || fs::create_dir(&rig.inbox).is_ok() || exists(&rig.inbox));
    rig.wait_state(40, "watching again", |s| s.folders.first().is_some_and(|f| f.watching && f.error.is_none()));
    let src = rig.inbox.join("after.txt");
    write(&src, "back");
    wait_for(20, "file moved after re-arm", || exists(&rig.sorted.join("Text").join("after.txt")));
    rig.stop();
}

// ---------------------------------------------------------------- smaller units

#[test]
fn move_unique_as_numbers_taken_name() {
    let t = TempDir::new("moveas");
    let a = t.path().join("sorted").join("x.txt");
    write(&a, "moved");
    let orig_dir = t.path().join("inbox");
    write(&orig_dir.join("X.TXT"), "occupant");
    let back = fsops::move_unique_as(&a, &orig_dir, "x.txt", nousort::core::Conflict::Number).unwrap().unwrap();
    assert_eq!(back, orig_dir.join("x (2).txt"));
    assert_eq!(read(&back), "moved");

    // A stale name set (a file appeared behind its back) never overwrites.
    let mut names = fsops::NameSet::read(&orig_dir).unwrap();
    write(&orig_dir.join("late.txt"), "occupant");
    let src = t.path().join("sorted").join("late.txt");
    write(&src, "incoming");
    let got = fsops::move_unique_into(&src, &orig_dir, nousort::core::Conflict::Number, &mut names).unwrap().unwrap();
    assert_eq!(got, orig_dir.join("late (2).txt"));
    assert_eq!(read(&orig_dir.join("late.txt")), "occupant");
    assert!(names.contains(std::ffi::OsStr::new("LATE (2).TXT")));
}

#[test]
fn recycled_restore_with_original_taken() {
    let t = TempDir::new("restoreuniq");
    let f = t.path().join("r.txt");
    let unique = format!("recycled {}", SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos());
    write(&f, &unique);
    fsops::recycle(std::slice::from_ref(&f)).unwrap();
    let deleted_at = now();
    assert!(!exists(&f));
    write(&f, "occupant");
    // A file already using the aside name is never replaced.
    let user = t.path().join("r.txt.nousort-undo");
    write(&user, "user file");
    let got = fsops::restore_from_recycle_unique(&f, deleted_at).unwrap().expect("restored");
    assert_eq!(got, t.path().join("r (2).txt"));
    assert_eq!(read(&got), unique);
    assert_eq!(read(&f), "occupant");
    assert_eq!(read(&user), "user file");
    assert_eq!(count_files(t.path()), 3, "no aside file left behind");
    assert_eq!(fsops::undo_leftovers(t.path()), vec![user]);
}

#[test]
fn undo_leftover_names() {
    use std::ffi::OsStr;
    assert!(fsops::is_undo_leftover(OsStr::new("a.txt.nousort-undo")));
    assert!(fsops::is_undo_leftover(OsStr::new("A.TXT.NOUSORT-UNDO")));
    assert!(fsops::is_undo_leftover(OsStr::new("a.txt.nousort-undo (2)")));
    assert!(fsops::is_undo_leftover(OsStr::new("a.txt (2).nousort-undo")));
    assert!(!fsops::is_undo_leftover(OsStr::new(".nousort-undo")));
    assert!(!fsops::is_undo_leftover(OsStr::new("a.nousort-undo.txt")));
}

#[test]
fn recycle_bin_checks() {
    let t = TempDir::new("bin");
    let f = t.path().join("a.bin");
    write(&f, "x");
    // %TEMP% is on a fixed drive with a Recycle Bin.
    assert!(fsops::can_recycle(&f, 1));
    assert!(!fsops::can_recycle(&f, u64::MAX));
    assert!(!fsops::drive_missing(&f));
    assert_eq!(fsops::volume_root(Path::new(r"C:\a\b")), Some(PathBuf::from(r"C:\")));
    // A drive letter that is not mounted.
    let missing = (b'D'..=b'Z')
        .map(|c| PathBuf::from(format!("{}:\\x", c as char)))
        .find(|p| !exists(&fsops::volume_root(p).unwrap()));
    if let Some(p) = missing {
        assert!(fsops::drive_missing(&p), "{}", p.display());
        assert!(!fsops::can_recycle(&p, 1));
    }
}

#[test]
fn watcher_reports_changes() {
    use nousort::watch::{WatchEvent, Watcher};
    let t = TempDir::new("watch");
    let (tx, rx) = mpsc::channel();
    let mut w = Watcher::start(t.path().to_path_buf(), false, tx);
    assert!(w.error().is_none());
    let f = t.path().join("hello.txt");
    write(&f, "hi");
    let end = deadline(10);
    let mut seen = false;
    while Instant::now() < end && !seen {
        if let Ok(WatchEvent::Changed(p)) = rx.recv_timeout(Duration::from_millis(200)) {
            seen = p == f;
        }
    }
    assert!(seen, "change for {} reported", f.display());
    w.stop();
    let (tx, _rx) = mpsc::channel();
    let missing = Watcher::start(t.path().join("nope"), false, tx);
    assert!(missing.error().is_some());

    // A watch whose folder is deleted ends and says why.
    let gone = t.path().join("gone");
    fs::create_dir(&gone).unwrap();
    let (tx, _rx) = mpsc::channel();
    let w = Watcher::start(gone.clone(), false, tx);
    assert!(w.error().is_none());
    fs::remove_dir_all(&gone).unwrap();
    wait_for(10, "dead watch reports an error", || w.error().is_some());
}

/// A folder can be watched by its 8.3 name. Changes are then told by that name
/// too, also for files with a `~` in theirs, which could be such a name.
#[test]
fn watcher_keeps_to_the_name_the_folder_was_given_by() {
    use nousort::watch::{WatchEvent, Watcher};
    let t = TempDir::new("watchshort");
    let dir = t.path().join("a folder with a long name");
    fs::create_dir(&dir).unwrap();
    let Some(short) = short_name(&dir) else {
        eprintln!("skipped: no short names on this drive");
        return;
    };
    let (tx, rx) = mpsc::channel();
    let mut w = Watcher::start(short.clone(), true, tx);
    let f = Path::new("sub~folder").join("a~b.txt");
    write(&dir.join(&f), "hi");
    let (end, mut seen) = (deadline(10), Vec::new());
    while Instant::now() < end && !seen.contains(&short.join(&f)) {
        if let Ok(WatchEvent::Changed(p)) = rx.recv_timeout(Duration::from_millis(200)) {
            seen.push(p);
        }
    }
    w.stop();
    assert!(seen.contains(&short.join(&f)), "{seen:?}");
}

/// `p` with the 8.3 name of its last folder, if the drive has such names.
fn short_name(p: &Path) -> Option<PathBuf> {
    let mut buf = [0u16; 1024];
    let src = fsops::long(p);
    let n = unsafe { GetShortPathNameW(PCWSTR(src.as_ptr()), Some(&mut buf)) } as usize;
    let short = fsops::canonical(Path::new(&String::from_utf16_lossy(&buf[..n])));
    (n > 0 && short.file_name() != p.file_name()).then_some(short)
}

#[test]
fn scan_remembers_large_files() {
    let t = TempDir::new("scanhash");
    let root = t.path().join("drive");
    let content = "L".repeat(1024 * 1024);
    write(&root.join("a.bin"), &content);
    write(&root.join("b.bin"), &content);
    let hashes = t.path().join("hashes.json");
    let groups = || {
        let (tx, rx) = mpsc::channel();
        let opts = scan::ScanOptions { hashes: Some(hashes.clone()), ..Default::default() };
        let h = scan::start_with_cache(vec![root.clone()], opts, None, tx);
        let groups = rx.iter().find_map(|e| if let ScanEvent::Done(g) = e { Some(g.len()) } else { None });
        h.join();
        groups.expect("scan finished")
    };
    assert_eq!(groups(), 1);
    let known: nousort::core::KnownHashes = serde_json::from_slice(&fs::read(&hashes).unwrap()).unwrap();
    assert_eq!(known.len(), 2);
    assert_eq!(groups(), 1, "the same answer from the remembered hashes");
    // Another content with the same size: another write time, read again.
    std::thread::sleep(Duration::from_millis(50));
    write(&root.join("b.bin"), &"M".repeat(content.len()));
    assert_eq!(groups(), 0);
}

#[test]
fn scan_result_of_0_1_0_still_loads() {
    let t = TempDir::new("scan010");
    let p = t.path().join("scan.json");
    fs::write(
        &p,
        r#"{ "time": 1763200000, "drives": ["C:\\"], "groups": [[
            { "path": "C:\\a\\x", "size": 2048, "modified": 5 }, { "path": "C:\\b\\x", "size": 2048, "modified": 6 }]] }"#,
    )
    .unwrap();
    let c = scan::ScanCache::load(&p).unwrap();
    assert_eq!((c.time, c.groups[0].len()), (1763200000, 2));
}

#[test]
fn scan_finds_group() {
    let t = TempDir::new("scan");
    let root = t.path().join("drive");
    let content = "A".repeat(2048) + &format!("{:?}", SystemTime::now());
    write(&root.join("d1").join("x.bin"), &content);
    write(&root.join("d2").join("x-copy.bin"), &content);
    write(&root.join("d3").join("other.bin"), &"B".repeat(content.len()));
    write(&root.join("node_modules").join("pkg.bin"), &content); // excluded folder
    write(&root.join(".git").join("objects").join("x.bin"), &content); // dot folder
    write(&root.join("Windows").join("System32").join("x.bin"), &content); // OS folder
    write(&root.join("ProgramData").join("x.bin"), &content); // OS folder
    write(&root.join("proj").join("Cargo.toml"), "[package]"); // project root
    write(&root.join("proj").join("src").join("x.bin"), &content);
    write(&root.join("small1.bin"), "tiny"); // under 1 KiB
    write(&root.join("small2.bin"), "tiny");
    let cache = t.path().join("scan.json");
    let (tx, rx) = mpsc::channel();
    let h = scan::start_with_cache(
        vec![root.clone()],
        scan::ScanOptions {
            exclusions: vec!["node_modules".into()],
            project_markers: vec!["Cargo.toml".into()],
            hashes: Some(t.path().join("hashes.json")),
        },
        Some(cache.clone()),
        tx,
    );
    let end = deadline(30);
    let mut steps = Vec::new();
    let groups = loop {
        match rx.recv_timeout(end.saturating_duration_since(Instant::now())) {
            Ok(ScanEvent::Done(g)) => break g,
            Ok(ScanEvent::Progress { phase, .. }) => {
                if steps.last() != Some(&phase.step()) {
                    steps.push(phase.step());
                }
            }
            Ok(ScanEvent::Cancelled) => panic!("cancelled"),
            Err(_) => panic!("scan timed out"),
        }
    };
    h.join();
    // Every phase is reported, in order: list, compare sizes, hash, group.
    assert_eq!(steps, [0, 1, 2, 3]);
    assert_eq!(groups.len(), 1, "{groups:?}");
    let mut names: Vec<String> =
        groups[0].iter().map(|c| c.path.file_name().unwrap().to_string_lossy().into_owned()).collect();
    names.sort();
    assert_eq!(names, ["x-copy.bin", "x.bin"]);
    let cached = scan::ScanCache::load(&cache).expect("scan.json written");
    assert_eq!(cached.groups.len(), 1);
    assert_eq!(cached.groups[0].len(), 2);

    // Nothing here is large enough to remember, and the file says so.
    assert_eq!(fs::read(t.path().join("hashes.json")).unwrap(), b"[]");

    // Cancel stops a scan.
    let (tx, rx) = mpsc::channel();
    let h = scan::start_with_cache(vec![root.clone()], scan::ScanOptions::default(), None, tx);
    h.cancel();
    let last = rx.iter().find(|e| matches!(e, ScanEvent::Done(_) | ScanEvent::Cancelled));
    assert!(last.is_some());
    h.join();

    // Cancel while the scan is running ends it with Cancelled and no result.
    let (tx, rx) = mpsc::channel();
    let h = scan::start_with_cache(vec![root.clone()], scan::ScanOptions::default(), Some(t.path().join("cancel.json")), tx);
    let first = rx.recv_timeout(Duration::from_secs(10)).expect("first progress");
    assert!(matches!(first, ScanEvent::Progress { .. }), "{first:?}");
    h.cancel();
    let end = loop {
        match rx.recv_timeout(Duration::from_secs(30)).expect("scan ends") {
            ScanEvent::Progress { .. } => {}
            other => break other,
        }
    };
    // A scan this small may finish before it sees the flag; it never reports both.
    if matches!(end, ScanEvent::Cancelled) {
        assert!(!t.path().join("cancel.json").exists(), "a cancelled scan caches nothing");
    }
    h.join();

    // A cached result listing a copy under a dot or OS folder loses that group.
    let f = |p: PathBuf| scan::CachedFile { path: p, size: 1, modified: 0 };
    let groups = vec![
        vec![f(root.join("a").join("x")), f(root.join("b").join("x"))],
        vec![f(root.join("a").join("y")), f(root.join(".cache").join("y"))],
        vec![f(root.join("a").join("z")), f(root.join("Program Files").join("z"))],
    ];
    let kept = scan::safe_groups(std::slice::from_ref(&root), groups);
    assert_eq!(kept.len(), 1);
}

#[test]
fn drives_listed() {
    let drives = scan::list_drives();
    let system = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
    let c = drives.iter().find(|d| d.root.to_string_lossy().eq_ignore_ascii_case(&format!("{system}\\")));
    let c = c.expect("system drive listed");
    assert_eq!(c.kind, scan::DriveKind::Fixed);
    assert!(c.used_bytes > 0);
}
