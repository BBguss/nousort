//! Pure helpers behind the app loop: the `nousortctl status` line, tray
//! header text, toast content, settings merging and duplicate-scan bookkeeping.
//! Kept free of windows and threads so they are unit-tested directly.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use nousort_core::{tr, Config, Mode, RemoveMode, ReviewAction, ReviewItem, Rule, RuleProblem, WatchProblem, WatchedFolder};
use serde_json::Value;

use crate::engine::{ActivityItem, ActivityResult, StateSnapshot, ToastKind};
use crate::look::fold;
use crate::scan::{CachedFile, Phase};
use crate::toast::Toast;

/// "until resumed" / "for 42 more min".
fn pause_text(until: i64, now: i64) -> String {
    if until == i64::MAX {
        tr!("paused until resumed", "dijeda sampai dilanjutkan")
    } else {
        let mins = ((until - now).max(0) + 59) / 60;
        tr!("paused for {mins} more min", "dijeda {mins} menit lagi")
    }
}

fn is_paused(s: &StateSnapshot, now: i64) -> Option<i64> {
    s.paused_until.filter(|&t| t > now)
}

/// One line for `nousortctl status`.
pub fn status_line(s: &StateSnapshot, now: i64) -> String {
    let auto = s.folders.iter().filter(|f| f.mode == Mode::Automatic).count();
    let manual = s.folders.len() - auto;
    let watching = s.folders.iter().filter(|f| f.watching).count();
    let state = match is_paused(s, now) {
        Some(t) => pause_text(t, now),
        None => s.hold.as_ref().map_or_else(|| tr!("running", "berjalan"), |h| h.message.clone()),
    };
    let n = s.folders.len();
    let folders = if n == 1 { tr!("folder", "folder") } else { tr!("folders", "folder") };
    let dupes = if s.dupes_today == 1 { tr!("duplicate removed", "duplikat dihapus") } else { tr!("duplicates removed", "duplikat dihapus") };
    let mut line = tr!(
        "nousort {state} · watching {watching} of {n} {folders} ({auto} automatic, {manual} manual) · today: {} moved, {} {dupes}, {} skipped · {} in Review",
        "nousort {state} · memantau {watching} dari {n} {folders} ({auto} otomatis, {manual} manual) · hari ini: {} dipindah, {} {dupes}, {} dilewati · {} di Tinjau",
        s.moved_today,
        s.dupes_today,
        s.skipped_today,
        s.review_count
    );
    let warnings = s.warnings.len() + s.waiting.len();
    if warnings > 0 {
        line.push_str(&tr!(" · {warnings} warning(s)", " · {warnings} peringatan"));
    }
    line
}

/// Second line of the tray menu header.
pub fn tray_status(s: &StateSnapshot, now: i64) -> String {
    let n = s.folders.len();
    let moved = s.moved_today;
    let waits = is_paused(s, now).map(|t| pause_text(t, now)).or_else(|| s.hold.as_ref().map(|h| h.message.clone()));
    match waits {
        Some(why) => format!("{} · {}", capitalise(&why), tr!("{moved} moved today", "{moved} dipindah hari ini")),
        None if n == 1 => tr!("Watching 1 folder · {moved} moved today", "Memantau 1 folder · {moved} dipindah hari ini"),
        None => tr!("Watching {n} folders · {moved} moved today", "Memantau {n} folder · {moved} dipindah hari ini"),
    }
}

fn capitalise(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// The toast for an engine notification. Click values: `undo:<session>`
/// (undo that session, refused if nothing of it is left), `activity`,
/// `move_all`, `review`, `dupes`.
pub fn toast_for(kind: &ToastKind) -> Toast {
    let undo_view = |session: u64| {
        vec![
            (tr!("Undo", "Urungkan"), format!("undo:{session}")),
            (tr!("View activity", "Lihat aktivitas"), "activity".to_string()),
        ]
    };
    match kind {
        ToastKind::Moved { name, dest, session } => Toast {
            title: tr!("Moved {name}", "{name} dipindah"),
            body: tr!("to {}", "ke {}", dest.display()),
            launch: "activity".into(),
            actions: undo_view(*session),
        },
        ToastKind::Summary { session, moved, dupes } => Toast {
            title: if *dupes == 1 {
                tr!("Tidied {moved} files · 1 duplicate removed", "{moved} file dirapikan · 1 duplikat dihapus")
            } else if *dupes > 0 {
                tr!("Tidied {moved} files · {dupes} duplicates removed", "{moved} file dirapikan · {dupes} duplikat dihapus")
            } else {
                tr!("Tidied {moved} files", "{moved} file dirapikan")
            },
            body: tr!("Automatic folders", "Folder otomatis"),
            launch: "activity".into(),
            actions: undo_view(*session),
        },
        ToastKind::ReviewWaiting { count } => Toast {
            title: tr!("{count} files waiting for review", "{count} file menunggu ditinjau"),
            body: tr!("Manual folders and files that were already there", "Folder manual dan file yang sudah ada sebelumnya"),
            launch: "review".into(),
            actions: vec![(tr!("Move all", "Pindahkan semua"), "move_all".into()), (tr!("Review", "Tinjau"), "review".into())],
        },
        ToastKind::TidyDone { session, moved, review } => Toast {
            title: tr!("Tidy up done: {moved} files moved", "Rapikan selesai: {moved} file dipindah"),
            body: if *review > 0 {
                tr!("{review} files waiting in Review", "{review} file menunggu di Tinjau")
            } else {
                tr!("Nothing waiting for review", "Tidak ada yang menunggu ditinjau")
            },
            launch: if *review > 0 { "review".into() } else { "activity".into() },
            actions: if *review > 0 {
                vec![(tr!("Review", "Tinjau"), "review".into()), (tr!("View activity", "Lihat aktivitas"), "activity".into())]
            } else {
                undo_view(*session)
            },
        },
        ToastKind::UndoStale => Toast {
            title: tr!("That session can no longer be undone from here", "Sesi itu tidak bisa diurungkan dari sini lagi"),
            body: tr!(
                "Nothing of it is left to undo. History shows what was put back.",
                "Tidak ada lagi yang bisa diurungkan. Riwayat menunjukkan apa yang sudah dikembalikan."
            ),
            launch: "activity".into(),
            actions: Vec::new(),
        },
        ToastKind::Undone { restored, failed, waiting, not_back } => Toast {
            title: if *restored == 0 && *failed == 0 {
                tr!("Nothing to undo", "Tidak ada yang bisa diurungkan")
            } else {
                tr!("Undo: {restored} files put back", "Urungkan: {restored} file dikembalikan")
            },
            body: if *waiting > 0 {
                tr!(
                    "{failed} could not be undone. Undo again once the drive is back or the file is closed.",
                    "{failed} tidak dapat diurungkan. Urungkan lagi setelah drive tersambung atau file ditutup."
                )
            } else if let (1, [f]) = (*failed, not_back.as_slice()) {
                let name = f.path.file_name().unwrap_or_default().to_string_lossy();
                tr!("{name} could not be undone: {}", "{name} tidak dapat diurungkan: {}", f.why)
            } else if *failed > 0 {
                tr!("{failed} could not be undone; Recent activity says why", "{failed} tidak dapat diurungkan; alasannya ada di Aktivitas terbaru")
            } else {
                String::new()
            },
            launch: "activity".into(),
            actions: Vec::new(),
        },
    }
}

/// The toast after a duplicate scan.
pub fn scan_toast(groups: usize, reclaimable: u64) -> Toast {
    Toast {
        title: if groups == 0 {
            tr!("Duplicate scan finished: no duplicates", "Pindai duplikat selesai: tidak ada duplikat")
        } else {
            tr!("Duplicate scan finished: {groups} groups", "Pindai duplikat selesai: {groups} grup")
        },
        body: if groups == 0 {
            String::new()
        } else {
            tr!("{} could be freed. Nothing is removed until you choose.", "{} bisa dikosongkan. Tidak ada yang dihapus sebelum Anda memilih.", human_bytes(reclaimable))
        },
        launch: "dupes".into(),
        actions: if groups == 0 { Vec::new() } else { vec![(tr!("Review duplicates", "Tinjau duplikat"), "dupes".into())] },
    }
}

/// More files were chosen in Explorer than are taken at once.
pub fn too_many_toast(why: String) -> Toast {
    Toast {
        title: tr!("Not all files were sorted", "Tidak semua file dirapikan"),
        body: why,
        launch: "home".into(),
        actions: Vec::new(),
    }
}

/// `1.4 GB`, `212 KB`, `12 B`.
pub fn human_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{n} B")
    } else if v < 10.0 {
        format!("{v:.1} {}", UNITS[u])
    } else {
        format!("{v:.0} {}", UNITS[u])
    }
}

/// The config a first run writes: Downloads (Automatic) and Desktop
/// (Manual) with the default rules, or no watched folders at all in a
/// sandbox (`NOUSORT_CONFIG_DIR`), which must never touch the real ones.
pub fn first_run_config(now: i64, sandbox: bool) -> Config {
    let mut c = Config::default_first_run(now);
    if sandbox {
        c.folders.clear();
    }
    c
}

/// Settings coming from the page, made safe to save: the engine's pause state
/// replaces whatever the page sent (the page's copy may be stale), newly added
/// folders get their `added_at`, a folder whose Subfolders option was just
/// switched on gets a fresh `added_at` (files already in its subfolders are
/// backlog and go to Review), and rule ids are made unique and non-zero.
pub fn merge_settings(mut incoming: Config, previous: &Config, engine_paused_until: Option<i64>, now: i64) -> Config {
    incoming.paused_until = engine_paused_until;
    for f in &mut incoming.folders {
        if f.added_at <= 0 {
            f.added_at = now;
        }
        let before = previous.folders.iter().find(|p| p.path == f.path);
        if f.subfolders && before.is_some_and(|p| !p.subfolders) {
            f.added_at = now;
        }
    }
    let mut seen = std::collections::HashSet::new();
    let mut next = incoming.rules.iter().map(|r| r.id).max().unwrap_or(0) + 1;
    for r in &mut incoming.rules {
        if r.id == 0 || !seen.insert(r.id) {
            r.id = next;
            seen.insert(next);
            next += 1;
        }
    }
    incoming.settings.stable_secs = incoming.settings.stable_secs.clamp(1, 3600);
    incoming.settings.journal_days = incoming.settings.journal_days.clamp(1, 365);
    incoming
}

/// Rules from an imported file. They get fresh ids after the current ones, so
/// none is mistaken for an edited version of a rule already here. An empty
/// list and rules that could not be saved are refused.
pub fn validate_imported_rules(mut rules: Vec<Rule>, base: &Config) -> Result<Vec<Rule>, String> {
    if rules.is_empty() {
        return Err(tr!("The file contains no rules", "File tidak berisi aturan"));
    }
    if let Some(p) = rules.iter().enumerate().find_map(|(i, r)| Some((i, r.problem()?))) {
        return Err(rule_problem_text(p));
    }
    let first = base.rules.iter().map(|r| r.id).max().unwrap_or(0) + 1;
    for (r, id) in rules.iter_mut().zip(first..) {
        r.id = id;
    }
    Ok(rules)
}

/// "Rule 3: …" for a rule that cannot be saved (index in the list, problem).
pub fn rule_problem_text((index, problem): (usize, RuleProblem)) -> String {
    let (n, why) = (index + 1, problem.message());
    tr!("Rule {n}: {why}", "Aturan {n}: {why}")
}

/// The message for a folder that must not be watched ([`crate::core::watch_problem`]).
pub fn watch_problem_text(path: &Path, problem: &WatchProblem) -> String {
    let p = path.display();
    match problem {
        WatchProblem::WholeDrive => tr!(
            "{} is a whole drive. Watch a folder on it instead.",
            "{} adalah seluruh drive. Pantau sebuah folder di dalamnya saja.",
            p
        ),
        WatchProblem::UserFolder => tr!(
            "{} holds your whole user folder. Watch a folder inside it, such as Downloads.",
            "{} memuat seluruh folder pengguna Anda. Pantau folder di dalamnya, misalnya Downloads.",
            p
        ),
        WatchProblem::SystemFolder => tr!(
            "{} belongs to Windows or to installed programs and cannot be watched.",
            "{} milik Windows atau program yang terpasang dan tidak boleh dipantau.",
            p
        ),
        WatchProblem::Project(root) => tr!(
            "{} is a project folder (see Skip project folders in Settings) and cannot be watched.",
            "{} adalah folder proyek (lihat Lewati folder proyek di Pengaturan) dan tidak boleh dipantau.",
            root.display()
        ),
    }
}

/// Folders of `new` that have to pass the safety check before they are saved:
/// new ones, and old ones that get more reach (Subfolders on, or Automatic).
/// A folder an older version accepted never blocks saving something else.
pub fn folders_to_check<'a>(new: &'a Config, old: &Config) -> Vec<&'a WatchedFolder> {
    let known = |f: &WatchedFolder| {
        old.folders.iter().any(|o| {
            o.path == f.path && (o.subfolders || !f.subfolders) && (o.mode == Mode::Automatic || f.mode == Mode::Manual)
        })
    };
    new.folders.iter().filter(|f| !known(f)).collect()
}

/// Groups, files and bytes the chosen removals touch (for the confirmation).
pub fn dupe_summary(groups: &[Vec<CachedFile>], pairs: &[(PathBuf, PathBuf)]) -> (usize, usize, u64) {
    let going: HashSet<String> = pairs.iter().map(|(r, _)| fold(r)).collect();
    let mut touched = 0usize;
    let mut bytes = 0u64;
    for g in groups {
        let mut hit = false;
        for f in g {
            if going.contains(&fold(&f.path)) {
                hit = true;
                bytes += f.size;
            }
        }
        touched += usize::from(hit);
    }
    (touched, pairs.len(), bytes)
}

/// A local absolute path: `C:\...`. UNC and device paths (`\\...`) and
/// relative paths are refused.
pub fn is_local_absolute(p: &Path) -> bool {
    let s = p.to_string_lossy();
    p.is_absolute() && !s.starts_with(r"\\") && !s.starts_with("//")
}

/// `pairs: [[remove, keep], ...]` from the page; malformed entries are dropped.
pub fn parse_pairs(args: &Value) -> Vec<(PathBuf, PathBuf)> {
    args.get("pairs")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|p| {
                    let p = p.as_array()?;
                    if p.len() != 2 {
                        return None;
                    }
                    Some((PathBuf::from(p[0].as_str()?), PathBuf::from(p[1].as_str()?)))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Keep only removals the scan showed: both paths local and absolute,
/// different, and in the same duplicate group. Each copy is removed at most
/// once, and a pair whose keeper is itself being removed is dropped, so a
/// group always keeps a copy.
pub fn filter_dupe_pairs(groups: &[Vec<CachedFile>], pairs: Vec<(PathBuf, PathBuf)>) -> Vec<(PathBuf, PathBuf)> {
    let group: HashMap<String, usize> =
        groups.iter().enumerate().flat_map(|(n, g)| g.iter().map(move |f| (fold(&f.path), n))).collect();
    let mut removing: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for (remove, keep) in pairs {
        let (going, staying) = (fold(&remove), fold(&keep));
        if !is_local_absolute(&remove) || !is_local_absolute(&keep) || going == staying {
            continue;
        }
        let same_group = group.get(&going).is_some_and(|n| group.get(&staying) == Some(n));
        if !same_group || removing.contains(&going) || removing.contains(&staying) {
            continue;
        }
        removing.insert(going);
        out.push((remove, keep));
    }
    out
}

/// The items at `paths`, in their own order.
fn picked<'a>(items: impl IntoIterator<Item = &'a ReviewItem>, paths: &[PathBuf]) -> impl Iterator<Item = &'a ReviewItem> {
    let paths: HashSet<String> = paths.iter().map(|p| fold(p)).collect();
    items.into_iter().filter(move |i| paths.contains(&fold(&i.path)))
}

/// Does processing these Review items permanently delete anything? (Then
/// the user must confirm first.) Counts the duplicates that would go.
pub fn permanent_deletes<'a>(remove: RemoveMode, items: impl IntoIterator<Item = &'a ReviewItem>, paths: &[PathBuf]) -> usize {
    permanent_delete_files(remove, items, paths).len()
}

/// The Review duplicates (path, size) that processing `paths` would delete
/// permanently; empty unless removal is permanent.
pub fn permanent_delete_files<'a>(
    remove: RemoveMode,
    items: impl IntoIterator<Item = &'a ReviewItem>,
    paths: &[PathBuf],
) -> Vec<(PathBuf, u64)> {
    if remove != RemoveMode::Permanent {
        return Vec::new();
    }
    picked(items, paths).filter(|i| i.duplicate_of.is_some()).map(|i| (i.path.clone(), i.size)).collect()
}

/// The clean-up suggestions (path, size) among `paths`.
pub fn clean_up_files<'a>(items: impl IntoIterator<Item = &'a ReviewItem>, paths: &[PathBuf]) -> Vec<(PathBuf, u64)> {
    picked(items, paths).filter(|i| i.action == ReviewAction::CleanUp).map(|i| (i.path.clone(), i.size)).collect()
}

/// The copies (path, size) the chosen duplicate removals take away.
pub fn dupe_files(groups: &[Vec<CachedFile>], pairs: &[(PathBuf, PathBuf)]) -> Vec<(PathBuf, u64)> {
    let size: HashMap<String, u64> = groups.iter().flatten().map(|f| (fold(&f.path), f.size)).collect();
    pairs.iter().map(|(r, _)| (r.clone(), size.get(&fold(r)).copied().unwrap_or(0))).collect()
}

/// The file list of a confirm dialog: the first `limit` files as
/// `{name, dir, size}` and how many more there are.
pub fn dialog_files(files: &[(PathBuf, u64)], limit: usize) -> Value {
    let items: Vec<Value> = files
        .iter()
        .take(limit)
        .map(|(p, size)| {
            let name = p.file_name().map_or_else(|| p.to_string_lossy().into_owned(), |n| n.to_string_lossy().into_owned());
            let dir = p.parent().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
            serde_json::json!({ "name": name, "dir": dir, "size": size })
        })
        .collect();
    serde_json::json!({ "items": items, "more": files.len().saturating_sub(limit), "total": files.len() })
}

/// The scan's overall percentage after `phase`: never goes backwards while
/// a scan runs (listing can only estimate).
pub fn next_percent(prev: u8, phase: &Phase) -> u8 {
    prev.max(phase.percent())
}

/// Case-insensitive path equality (NTFS names).
pub fn same_path(a: &Path, b: &Path) -> bool {
    fold(a) == fold(b)
}

/// The file that is no longer where it was after `activity`, folded.
pub fn removed_path(activity: &ActivityItem) -> Option<String> {
    let gone = matches!(activity.result, ActivityResult::Duplicate | ActivityResult::Deleted | ActivityResult::Moved | ActivityResult::CleanedUp);
    gone.then(|| fold(&activity.from))
}

/// Drop the files at the folded paths `removed` from the duplicate-scan groups
/// (and groups left with one copy). Returns whether anything changed.
pub fn prune_groups(groups: &mut Vec<Vec<CachedFile>>, removed: &HashSet<String>) -> bool {
    let before: usize = groups.iter().map(Vec::len).sum();
    for g in groups.iter_mut() {
        g.retain(|f| !removed.contains(&fold(&f.path)));
    }
    groups.retain(|g| g.len() > 1);
    before != groups.iter().map(Vec::len).sum::<usize>()
}

/// Space the scan groups could free (all copies but one per group).
pub fn reclaimable(groups: &[Vec<CachedFile>]) -> u64 {
    groups.iter().map(|g| g.first().map_or(0, |f| f.size) * (g.len().saturating_sub(1) as u64)).sum()
}

