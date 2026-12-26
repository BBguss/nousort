//! Front-end helpers: status line, tray header, toasts, settings merging,
//! duplicate-scan bookkeeping and the embedded page server. Strings are
//! checked in English (the process-wide default language).
#![cfg(windows)]

use std::collections::HashSet;
use std::path::PathBuf;

use nousort::core::{Config, Mode, PathSpec, RemoveMode, ReviewAction, ReviewItem, Rule, WatchProblem, WatchedFolder};
use nousort::core::hours::HoldKind;
use nousort::engine::{ActivityItem, ActivityResult, FolderStatus, HoldState, NotBack, StateSnapshot, ToastKind, WaitingRule};
use nousort::scan::CachedFile;
use nousort::toast::Toast;
use nousort::{tray, ui, ui_server};

fn folder(path: &str, mode: Mode, watching: bool) -> FolderStatus {
    FolderStatus { path: PathBuf::from(path), mode, subfolders: false, watching, error: None }
}

fn snapshot() -> StateSnapshot {
    StateSnapshot {
        moved_today: 7,
        dupes_today: 2,
        skipped_today: 1,
        review_count: 4,
        folders: vec![
            folder(r"C:\in", Mode::Automatic, true),
            folder(r"C:\m", Mode::Manual, true),
            folder(r"C:\gone", Mode::Automatic, false),
        ],
        ..StateSnapshot::default()
    }
}

#[test]
fn status_line_running_and_paused() {
    let mut s = snapshot();
    let line = ui::status_line(&s, 1_000);
    assert!(line.starts_with("nousort running"), "{line}");
    assert!(line.contains("watching 2 of 3 folders (2 automatic, 1 manual)"), "{line}");
    assert!(line.contains("7 moved, 2 duplicates removed, 1 skipped"), "{line}");
    assert!(line.contains("4 in Review"), "{line}");

    s.paused_until = Some(i64::MAX);
    assert!(ui::status_line(&s, 1_000).starts_with("nousort paused until resumed"));
    s.paused_until = Some(1_000 + 30 * 60);
    assert!(ui::status_line(&s, 1_000).contains("paused for 30 more min"));
    // An expired pause reads as running.
    s.paused_until = Some(999);
    assert!(ui::status_line(&s, 1_000).starts_with("nousort running"));

    s.warnings = vec!["x".into()];
    s.waiting = vec![WaitingRule { rule: 3, dest: r"E:\Films".into(), full: false }];
    assert!(ui::status_line(&s, 1_000).ends_with("2 warning(s)"));
}

#[test]
fn status_says_what_sorting_waits_for() {
    let message = "quiet hours".to_string();
    let hold = Some(HoldState { kind: HoldKind::QuietHours, message, until: None });
    let mut s = StateSnapshot { hold, ..snapshot() };
    assert!(ui::status_line(&s, 1_000).starts_with("nousort quiet hours · watching"));
    assert_eq!(ui::tray_status(&s, 1_000), "Quiet hours · 7 moved today");
    s.paused_until = Some(i64::MAX);
    assert_eq!(ui::tray_status(&s, 1_000), "Paused until resumed · 7 moved today");
}

#[test]
fn tray_header_and_review_label() {
    let mut s = snapshot();
    assert_eq!(ui::tray_status(&s, 0), "Watching 3 folders · 7 moved today");
    s.paused_until = Some(i64::MAX);
    assert_eq!(ui::tray_status(&s, 0), "Paused until resumed · 7 moved today");
    assert_eq!(tray::review_label(0), "Review");
    assert_eq!(tray::review_label(12), "Review (12)");
}

#[test]
fn toasts_carry_the_preview_buttons() {
    let summary = ui::toast_for(&ToastKind::Summary { session: 3, moved: 5, dupes: 2 });
    assert_eq!(summary.title, "Tidied 5 files · 2 duplicates removed");
    let args: Vec<&str> = summary.actions.iter().map(|(_, a)| a.as_str()).collect();
    assert_eq!(args, ["undo:3", "activity"]);
    assert_eq!(summary.actions[0].0, "Undo");

    let review = ui::toast_for(&ToastKind::ReviewWaiting { count: 9 });
    assert_eq!(review.title, "9 files waiting for review");
    let labels: Vec<&str> = review.actions.iter().map(|(l, _)| l.as_str()).collect();
    assert_eq!(labels, ["Move all", "Review"]);
    assert_eq!(review.launch, "review");

    let tidy = ui::toast_for(&ToastKind::TidyDone { session: 8, moved: 2, review: 3 });
    assert_eq!(tidy.launch, "review");
    let tidy = ui::toast_for(&ToastKind::TidyDone { session: 8, moved: 2, review: 0 });
    assert_eq!(tidy.actions[0].1, "undo:8");
    let moved = ui::toast_for(&ToastKind::Moved { name: "a.png".into(), dest: PathBuf::from(r"C:\P"), session: 4 });
    assert_eq!(moved.title, "Moved a.png");
    assert_eq!(moved.actions[0].1, "undo:4");
    assert!(ui::toast_for(&ToastKind::UndoStale).actions.is_empty());
    assert_eq!(moved.body, r"to C:\P");
    let undone = ui::toast_for(&ToastKind::Undone { restored: 0, failed: 0, waiting: 0, not_back: vec![] });
    assert_eq!(undone.title, "Nothing to undo");
    let why = NotBack { path: PathBuf::from(r"C:\P\a.png"), why: "it was changed".into(), later: false };
    let gone = ui::toast_for(&ToastKind::Undone { restored: 1, failed: 1, waiting: 0, not_back: vec![why.clone()] });
    assert_eq!(gone.body, "a.png could not be undone: it was changed");
    let gone = ui::toast_for(&ToastKind::Undone { restored: 1, failed: 2, waiting: 0, not_back: vec![why.clone(), why] });
    assert!(gone.body.starts_with("2 could not be undone"), "{}", gone.body);
    let waits = ui::toast_for(&ToastKind::Undone { restored: 0, failed: 2, waiting: 1, not_back: vec![] });
    assert!(waits.body.contains("Undo again"), "{}", waits.body);

    let scan = ui::scan_toast(2, 3 * 1024 * 1024);
    assert!(scan.body.starts_with("3.0 MB could be freed"));
    assert_eq!(scan.launch, "dupes");
    assert!(ui::scan_toast(0, 0).actions.is_empty());
}

#[test]
fn toast_xml_escapes_everything() {
    let t = Toast {
        title: "a <b> & \"c\"".into(),
        body: "it's\u{1}".into(),
        launch: "review".into(),
        actions: vec![("Move <all>".into(), "move_all".into())],
    };
    let x = t.xml();
    assert!(x.contains("<text>a &lt;b&gt; &amp; &quot;c&quot;</text>"), "{x}");
    assert!(x.contains("<text>it&apos;s </text>"), "{x}");
    assert!(x.contains(r#"<action content="Move &lt;all&gt;" arguments="move_all" activationType="foreground"/>"#), "{x}");
    assert!(x.starts_with(r#"<toast launch="review""#));
    // Parses as XML (no stray markup).
    assert_eq!(x.matches('<').count(), x.matches('>').count());

    let no_body = Toast { title: "t".into(), body: String::new(), launch: "x".into(), actions: Vec::new() };
    assert!(!no_body.xml().contains("<actions>"));
    assert_eq!(no_body.xml().matches("<text>").count(), 1);
}

#[test]
fn human_bytes_units() {
    assert_eq!(ui::human_bytes(12), "12 B");
    assert_eq!(ui::human_bytes(1536), "1.5 KB");
    assert_eq!(ui::human_bytes(212 * 1024), "212 KB");
    assert_eq!(ui::human_bytes(1_500_000_000), "1.4 GB");
}

#[test]
fn merge_keeps_engine_pause_and_fixes_ids() {
    let mut incoming = Config::default_first_run(0);
    incoming.paused_until = Some(5); // stale copy from the page
    incoming.folders[0].added_at = 0;
    incoming.folders[1].added_at = 77;
    incoming.rules = vec![
        Rule { id: 3, ..Rule::default() },
        Rule { id: 3, ..Rule::default() },
        Rule { id: 0, ..Rule::default() },
    ];
    incoming.settings.stable_secs = 0;
    incoming.settings.journal_days = 10_000;

    let previous = incoming.clone();
    let m = ui::merge_settings(incoming.clone(), &previous, Some(i64::MAX), 1_234);
    assert_eq!(m.paused_until, Some(i64::MAX));
    assert_eq!(m.folders[0].added_at, 1_234);
    assert_eq!(m.folders[1].added_at, 77);
    let ids: Vec<u32> = m.rules.iter().map(|r| r.id).collect();
    assert_eq!(ids, [3, 4, 5]);
    assert_eq!(m.settings.stable_secs, 1);
    assert_eq!(m.settings.journal_days, 365);

    // Not paused in the engine: the page cannot pause by sending a value.
    assert_eq!(ui::merge_settings(incoming, &previous, None, 1).paused_until, None);
}

#[test]
fn subfolders_switched_on_restamps_added_at() {
    let mut previous = Config::default_first_run(100);
    previous.folders[0].subfolders = false;
    let mut incoming = previous.clone();
    incoming.folders[0].subfolders = true;
    let m = ui::merge_settings(incoming.clone(), &previous, None, 5_000);
    assert_eq!(m.folders[0].added_at, 5_000, "files already in subfolders become backlog");
    assert_eq!(m.folders[1].added_at, 100, "other folders keep their date");
    // Already on before: unchanged.
    let m = ui::merge_settings(incoming.clone(), &incoming, None, 6_000);
    assert_eq!(m.folders[0].added_at, 100);
    // Switched off: unchanged.
    let mut off = previous.clone();
    off.folders[0].subfolders = false;
    let m = ui::merge_settings(off, &incoming, None, 7_000);
    assert_eq!(m.folders[0].added_at, 100);
}

#[test]
fn sandbox_first_run_watches_nothing() {
    assert!(ui::first_run_config(1, true).folders.is_empty());
    assert!(!ui::first_run_config(1, false).folders.is_empty());
}

#[test]
fn window_size_follows_the_monitor_scaling() {
    let area = |right, bottom| windows::Win32::Foundation::RECT { left: 0, top: 0, right, bottom };
    let scaled = nousort::settings::scaled;
    assert_eq!(scaled(1280, 820, 96, &area(1920, 1040)), (1280, 820));
    assert_eq!(scaled(1280, 820, 144, &area(3840, 2080)), (1920, 1230));
    // Never larger than the monitor, also for the smallest size.
    assert_eq!(scaled(1280, 820, 192, &area(1920, 1032)), (1824, 980));
    assert_eq!(scaled(720, 520, 192, &area(1920, 1032)), (1440, 980));
    assert_eq!(scaled(720, 520, 0, &area(1920, 1032)), (720, 520), "no DPI known");
}

#[test]
fn unsafe_watch_folders_are_explained() {
    // Which folders are refused is tested in nousort-core (`watch_problem`).
    let path = std::path::Path::new(r"D:\work\site\img");
    for p in [WatchProblem::WholeDrive, WatchProblem::UserFolder, WatchProblem::SystemFolder] {
        assert!(ui::watch_problem_text(path, &p).starts_with(r"D:\work\site\img "));
    }
    let text = ui::watch_problem_text(path, &WatchProblem::Project(PathBuf::from(r"D:\work\site")));
    assert!(text.starts_with(r"D:\work\site is a project folder"), "{text}");
}

#[test]
fn folders_accepted_before_do_not_block_a_save() {
    let folder = |p: &str, mode, subfolders| WatchedFolder { path: PathSpec::Absolute(p.into()), mode, subfolders, added_at: 1 };
    let old = Config { folders: vec![folder(r"C:\ProgramData\x", Mode::Manual, false)], ..Config::default() };
    let to_check = |folders: Vec<WatchedFolder>| ui::folders_to_check(&Config { folders, ..Config::default() }, &old).len();
    assert_eq!(to_check(old.folders.clone()), 0, "unchanged");
    assert_eq!(to_check(vec![]), 0, "removing is always fine");
    assert_eq!(to_check(vec![folder(r"C:\ProgramData\x", Mode::Manual, true)]), 1, "more reach");
    assert_eq!(to_check(vec![folder(r"C:\ProgramData\x", Mode::Automatic, false)]), 1, "more reach");
    assert_eq!(to_check(vec![old.folders[0].clone(), folder(r"D:\in", Mode::Manual, false)]), 1, "only the new one");
}

#[test]
fn dupe_summary_counts_chosen_copies() {
    let groups = vec![
        vec![cached(r"C:\a\x.zip", 10), cached(r"D:\x.zip", 10)],
        vec![cached(r"C:\v.mp4", 100), cached(r"D:\v.mp4", 100), cached(r"E:\v.mp4", 100)],
        vec![cached(r"C:\n.txt", 1), cached(r"D:\n.txt", 1)],
    ];
    let p = |a: &str, b: &str| (PathBuf::from(a), PathBuf::from(b));
    let pairs = vec![p(r"D:\x.zip", r"C:\a\x.zip"), p(r"D:\v.mp4", r"C:\v.mp4"), p(r"E:\v.mp4", r"C:\v.mp4")];
    assert_eq!(ui::dupe_summary(&groups, &pairs), (2, 3, 210));
}

#[test]
fn sandbox_suffix_stable() {
    use std::path::Path;
    let a = nousort::paths::sandbox_suffix(Path::new(r"C:\Temp\nousort-live"));
    assert_eq!(a, nousort::paths::sandbox_suffix(Path::new(r"c:\temp\NOUSORT-LIVE\")));
    assert_ne!(a, nousort::paths::sandbox_suffix(Path::new(r"C:\Temp\other")));
    assert!(a.starts_with("-sb") && a.len() == 11, "{a}");
}

fn item(path: &str, dup: bool) -> ReviewItem {
    ReviewItem {
        path: PathBuf::from(path),
        source_folder: PathBuf::from(r"C:\m"),
        size: 1,
        duplicate_of: dup.then(|| PathBuf::from(r"C:\d\x")),
        checked: true,
        dest_by_user: Some(false),
        ..ReviewItem::default()
    }
}

#[test]
fn permanent_deletes_counts_only_selected_duplicates() {
    let items = [item(r"C:\m\a.txt", true), item(r"C:\m\b.txt", false), item(r"C:\m\c.txt", true)];
    let picked = [PathBuf::from(r"c:\M\A.TXT"), PathBuf::from(r"C:\m\b.txt")];
    assert_eq!(ui::permanent_deletes(RemoveMode::Permanent, &items, &picked), 1);
    assert_eq!(ui::permanent_deletes(RemoveMode::RecycleBin, &items, &picked), 0);
    let all: Vec<PathBuf> = items.iter().map(|i| i.path.clone()).collect();
    assert_eq!(ui::permanent_deletes(RemoveMode::Permanent, &items, &all), 2);
}

#[test]
fn clean_up_files_are_the_picked_suggestions() {
    let old = ReviewItem { action: ReviewAction::CleanUp, ..item(r"C:\m\setup.exe", false) };
    let items = [old, item(r"C:\m\a.txt", true), item(r"C:\m\b.txt", false)];
    let all: Vec<PathBuf> = items.iter().map(|i| i.path.clone()).collect();
    assert_eq!(ui::clean_up_files(&items, &all), [(PathBuf::from(r"C:\m\setup.exe"), 1)]);
    assert!(ui::clean_up_files(&items, &all[1..]).is_empty());
}

fn cached(path: &str, size: u64) -> CachedFile {
    CachedFile { path: PathBuf::from(path), size, modified: 0 }
}

#[test]
fn scan_groups_pruned_after_removal() {
    let mut groups = vec![
        vec![cached(r"C:\a\x.zip", 100), cached(r"D:\x.zip", 100), cached(r"E:\x.zip", 100)],
        vec![cached(r"C:\v.mp4", 10), cached(r"D:\v.mp4", 10)],
    ];
    assert_eq!(ui::reclaimable(&groups), 210);
    let gone = |list: &[(&str, ActivityResult)]| -> HashSet<String> {
        let act = |(from, result): &(&str, ActivityResult)| ActivityItem { time: 0, name: String::new(), from: PathBuf::from(from), to: None, result: result.clone() };
        list.iter().filter_map(|x| ui::removed_path(&act(x))).collect()
    };

    let stays = gone(&[(r"D:\x.zip", ActivityResult::Skipped("changed".into())), (r"C:\v.mp4", ActivityResult::Copied)]);
    assert!(!ui::prune_groups(&mut groups, &stays));
    // Several at once, in any case; a group left with one copy is dropped.
    let removed = gone(&[(r"d:\X.ZIP", ActivityResult::Duplicate), (r"D:\v.mp4", ActivityResult::Deleted), (r"D:\other", ActivityResult::CleanedUp)]);
    assert!(ui::prune_groups(&mut groups, &removed));
    assert_eq!((groups.len(), groups[0].len()), (1, 2));
    assert_eq!(ui::reclaimable(&groups), 100);
    assert!(!ui::prune_groups(&mut groups, &removed));
}

#[test]
fn page_server_serves_only_embedded_files() {
    let get = |uri: &str| ui_server::handle(wry::http::Request::builder().uri(uri).body(Vec::new()).unwrap());
    let page = get("http://nousort.localhost/");
    assert_eq!(page.status(), 200);
    assert!(page.headers()["content-type"].to_str().unwrap().starts_with("text/html"));
    let html = std::str::from_utf8(page.body()).unwrap();
    for section in ["renderHome", "renderWatch", "renderRules", "renderReview", "renderDupes", "renderSettings"] {
        assert!(html.contains(section), "{section} missing");
    }
    assert!(html.contains("const T = {") && html.contains("id: {"));
    assert_eq!(get("http://nousort.localhost/index.html").status(), 200);
    assert_eq!(get("http://nousort.localhost/logo.png").headers()["content-type"], "image/png");
    assert_eq!(get("http://nousort.localhost/../Cargo.toml").status(), 404);
    assert_eq!(get("http://nousort.localhost/C:/Windows/win.ini").status(), 404);
}

#[test]
fn singular_counts_read_naturally() {
    let mut s = StateSnapshot { dupes_today: 1, folders: vec![folder(r"C:\in", Mode::Automatic, true)], ..StateSnapshot::default() };
    let line = ui::status_line(&s, 0);
    assert!(line.contains("watching 1 of 1 folder (1 automatic, 0 manual)"), "{line}");
    assert!(line.contains("1 duplicate removed,"), "{line}");
    assert_eq!(ui::tray_status(&s, 0), "Watching 1 folder · 0 moved today");
    s.dupes_today = 2;
    assert!(ui::status_line(&s, 0).contains("2 duplicates removed,"));
    let t = ui::toast_for(&ToastKind::Summary { session: 1, moved: 3, dupes: 1 });
    assert_eq!(t.title, "Tidied 3 files · 1 duplicate removed");
}

#[test]
fn dupes_remove_arguments_parsed() {
    let args = serde_json::json!({ "pairs": [
        [r"C:\a\x.zip", r"D:\x.zip"],
        [r"C:\only-one"],
        [r"C:\a", r"C:\b", r"C:\c"],
        [1, r"C:\b"],
        "C:\not-a-pair",
        [r"E:\y.zip", r"F:\y.zip"]
    ]});
    let pairs = ui::parse_pairs(&args);
    assert_eq!(
        pairs,
        [(PathBuf::from(r"C:\a\x.zip"), PathBuf::from(r"D:\x.zip")), (PathBuf::from(r"E:\y.zip"), PathBuf::from(r"F:\y.zip"))]
    );
    assert!(ui::parse_pairs(&serde_json::json!({})).is_empty());
    assert!(ui::parse_pairs(&serde_json::json!({ "pairs": "x" })).is_empty());
}

#[test]
fn dupes_remove_pairs_limited_to_scan_groups() {
    let groups = vec![
        vec![cached(r"C:\a\x.zip", 100), cached(r"D:\x.zip", 100), cached(r"E:\x.zip", 100)],
        vec![cached(r"C:\v.mp4", 10), cached(r"D:\v.mp4", 10)],
    ];
    let p = |a: &str, b: &str| (PathBuf::from(a), PathBuf::from(b));
    let got = ui::filter_dupe_pairs(
        &groups,
        vec![
            p(r"D:\x.zip", r"C:\a\x.zip"),  // ok
            p(r"d:\X.ZIP", r"E:\x.zip"),    // same copy again: dropped
            p(r"E:\x.zip", r"D:\x.zip"),    // keeper is being removed: dropped
            p(r"C:\v.mp4", r"C:\a\x.zip"),  // different groups: dropped
            p(r"C:\Windows\win.ini", r"C:\a\x.zip"), // not in the scan: dropped
            p(r"\server\share\x.zip", r"C:\a\x.zip"), // UNC: dropped
            p(r"x.zip", r"C:\a\x.zip"),     // relative: dropped
            p(r"C:\a\x.zip", r"C:\A\X.ZIP"), // same path: dropped
            p(r"D:\v.mp4", r"C:\v.mp4"),    // ok
        ],
    );
    assert_eq!(got, [p(r"D:\x.zip", r"C:\a\x.zip"), p(r"D:\v.mp4", r"C:\v.mp4")]);
    // (A, B), (B, A): only the first survives the filter.
    let chain = ui::filter_dupe_pairs(&groups, vec![p(r"C:\v.mp4", r"D:\v.mp4"), p(r"D:\v.mp4", r"C:\v.mp4")]);
    assert_eq!(chain, [p(r"C:\v.mp4", r"D:\v.mp4")]);
}

#[test]
fn local_paths_only() {
    assert!(ui::is_local_absolute(std::path::Path::new(r"C:\Users\x")));
    assert!(!ui::is_local_absolute(std::path::Path::new(r"\server\share")));
    assert!(!ui::is_local_absolute(std::path::Path::new(r"\?\C:\x")));
    assert!(!ui::is_local_absolute(std::path::Path::new(r"x\y")));
    assert!(!ui::is_local_absolute(std::path::Path::new(r"\x")));
}

/// The History page learns for each file whether putting it back would work now.
#[test]
fn history_looks_at_the_files() {
    use nousort::core::{Action, Entry, HistoryQuery, Journal};
    use std::sync::atomic::AtomicBool;

    let dir = std::env::temp_dir().join(format!("nousort-test-history-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut j = Journal::detached(&dir.join("journal.jsonl"));
    let mut add = |time: i64, action: Action, from: PathBuf, to: PathBuf| {
        j.append(&Entry { session: 1, time, action, from, to: Some(to), size: 4 }).unwrap();
    };
    for (time, name, text) in [(1, "same.txt", "four"), (2, "changed.txt", "longer now")] {
        std::fs::write(dir.join(name), text).unwrap();
        add(time, Action::Moved, dir.join("old").join(name), dir.join(name));
    }
    add(3, Action::Moved, dir.join(r"old\gone.txt"), dir.join("gone.txt"));
    add(4, Action::Copied, dir.join(r"old\same.txt"), dir.join("same.txt"));
    let all = nousort::report::history(&j, &HistoryQuery::default(), 9, &AtomicBool::new(false));
    let now: Vec<&str> = (0..4).map(|r| all["sessions"][0]["rows"][r]["now"].as_str().unwrap()).collect();
    assert_eq!(now, ["no_original", "gone", "changed", "ok"], "newest first");
    let stopped = nousort::report::history(&j, &HistoryQuery::default(), 9, &AtomicBool::new(true));
    assert!(stopped.is_null());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn imported_rules_validated() {
    let base = Config::default_first_run(0);
    assert!(ui::validate_imported_rules(Vec::new(), &base).is_err());
    let rules = vec![Rule { id: 2, ..Rule::default() }, Rule { id: 2, ..Rule::default() }, Rule { id: 0, ..Rule::default() }];
    let ids: Vec<u32> = ui::validate_imported_rules(rules, &base).unwrap().iter().map(|r| r.id).collect();
    assert_eq!(ids, [12, 13, 14], "fresh ids after the 11 current rules");
    // A rule that could not be saved is refused with its position.
    let bad = Rule { dest: Some("D:\\{year}".parse().unwrap()), ..Rule::default() };
    let e = ui::validate_imported_rules(vec![Rule::default(), bad], &base).unwrap_err();
    assert!(e.starts_with("Rule 2:") && e.contains("{year}"), "{e}");
}

#[test]
fn confirm_dialog_lists_permanent_review_deletes() {
    let mut items = [item(r"C:\m\a.txt", true), item(r"C:\m\b.txt", false), item(r"C:\m\c.txt", true)];
    items[2].size = 2048;
    let all: Vec<PathBuf> = items.iter().map(|i| i.path.clone()).collect();
    let files = ui::permanent_delete_files(RemoveMode::Permanent, &items, &all);
    assert_eq!(files, vec![(PathBuf::from(r"C:\m\a.txt"), 1), (PathBuf::from(r"C:\m\c.txt"), 2048)]);
    assert!(ui::permanent_delete_files(RemoveMode::RecycleBin, &items, &all).is_empty());

    let list = ui::dialog_files(&files, 1);
    assert_eq!(list["total"], 2);
    assert_eq!(list["more"], 1);
    assert_eq!(list["items"].as_array().unwrap().len(), 1);
    assert_eq!(list["items"][0]["name"], "a.txt");
    assert_eq!(list["items"][0]["dir"], r"C:\m");
    assert_eq!(list["items"][0]["size"], 1);
    assert_eq!(ui::dialog_files(&files, 4)["more"], 0);
}

#[test]
fn confirm_dialog_sizes_scan_copies() {
    let groups = vec![vec![cached(r"C:\a\x.zip", 100), cached(r"D:\x.zip", 100)], vec![cached(r"C:\v.mp4", 10), cached(r"D:\v.mp4", 10)]];
    let pairs = vec![(PathBuf::from(r"d:\X.ZIP"), PathBuf::from(r"C:\a\x.zip")), (PathBuf::from(r"D:\v.mp4"), PathBuf::from(r"C:\v.mp4"))];
    let files = ui::dupe_files(&groups, &pairs);
    assert_eq!(files.iter().map(|f| f.1).collect::<Vec<_>>(), vec![100, 10]);
}

#[test]
fn scan_progress_phases_and_percent() {
    use nousort::scan::Phase;
    let walk = |d, l| Phase::Walking { dirs_done: d, dirs_left: l };
    assert_eq!(walk(0, 0).step(), 0);
    assert_eq!(Phase::Sizing { done: 0, total: 1 }.step(), 1);
    assert_eq!(Phase::Hashing { done: 0, total: 1 }.step(), 2);
    assert_eq!(Phase::Grouping.step(), 3);

    assert_eq!(walk(0, 10).percent(), 0);
    assert_eq!(walk(5, 5).percent(), 15);
    assert_eq!(walk(10, 0).percent(), 30);
    assert_eq!(Phase::Sizing { done: 0, total: 0 }.percent(), 40, "nothing to compare counts as done");
    assert_eq!(Phase::Hashing { done: 0, total: 100 }.percent(), 40);
    assert_eq!(Phase::Hashing { done: 50, total: 100 }.percent(), 68);
    assert_eq!(Phase::Hashing { done: 100, total: 100 }.percent(), 96);
    assert_eq!(Phase::Hashing { done: 500, total: 100 }.percent(), 96, "done is capped at total");
    assert_eq!(Phase::Grouping.percent(), 97);

    // Listing only estimates (new folders keep turning up): never backwards.
    let p = ui::next_percent(0, &walk(9, 1));
    assert_eq!(p, 27);
    assert_eq!(ui::next_percent(p, &walk(10, 90)), 27);
    assert_eq!(ui::next_percent(p, &Phase::Sizing { done: 1, total: 2 }), 35);

    let json = serde_json::to_value(Phase::Hashing { done: 3, total: 9 }).unwrap();
    assert_eq!(json, serde_json::json!({ "kind": "hashing", "done": 3, "total": 9 }));
    assert_eq!(serde_json::to_value(Phase::Grouping).unwrap(), serde_json::json!({ "kind": "grouping" }));
}
