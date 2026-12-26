//! The `nousortctl` commands that only look: `preview`, `history`, `stats`,
//! `large` and `empty`. They read the disk and nousort's own files themselves,
//! change nothing, and work while the engine is stopped.

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;

use serde::Serialize;

use crate::core::history::{query, HistoryQuery};
use crate::core::plan::Step;
use crate::core::{tr, Action, Config};
use crate::folders::{self, LargeQuery};
use crate::preview::{self, Limits, Preview};
use crate::ui::human_bytes;
use crate::{localtime, paths, report};

/// Lines of a list for people; `--json` gives everything.
const ROWS: usize = 50;

/// Run `words` if it is one of these commands.
pub fn run(words: &[&str], json: bool) -> Option<ExitCode> {
    let (verb, args) = words.split_first()?;
    let out = match (*verb, args) {
        ("preview", []) => preview(json),
        ("history", _) => history(&args.join(" "), json),
        ("stats", []) => stats(json),
        ("large", [dir]) => large(dir, json),
        ("empty", [dir]) => empty(dir, json),
        ("preview" | "stats", _) => Err(tr!("{verb} takes no arguments", "{verb} tidak menerima argumen")),
        ("large" | "empty", _) => Err(tr!("{verb} needs one folder", "{verb} perlu satu folder")),
        _ => return None,
    };
    Some(match out {
        Ok(text) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{e}");
            ExitCode::from(1)
        }
    })
}

fn pretty(v: &impl Serialize) -> Result<String, String> {
    serde_json::to_string_pretty(v).map_err(|e| e.to_string())
}

/// The settings; nousort's own standard ones before its first start.
fn config() -> Result<Config, String> {
    let file = paths::config_file();
    if !file.exists() {
        return Ok(Config::default());
    }
    Config::load_checked(&file).map(|(c, _)| c).map_err(|e| format!("{}: {e}", file.display()))
}

fn folder(dir: &str) -> Result<PathBuf, String> {
    let full = std::path::absolute(dir).map_err(|e| e.to_string())?;
    if full.is_dir() {
        Ok(full)
    } else {
        Err(tr!("not a folder: {}", "bukan folder: {}", full.display()))
    }
}

fn preview(json: bool) -> Result<String, String> {
    let c = config()?;
    let plan = preview::run(&c, &c.rules, Limits::ALL, &AtomicBool::new(false));
    if json {
        pretty(&plan)
    } else {
        Ok(preview_text(&plan))
    }
}

fn step_text(s: Step) -> String {
    match s {
        Step::Move => tr!("move", "pindah"),
        Step::Copy => tr!("copy", "salin"),
        Step::RemoveDuplicate => tr!("duplicate, to the Recycle Bin", "duplikat, ke Recycle Bin"),
        Step::Review => tr!("to Review", "ke Tinjau"),
        Step::Stay => tr!("stays", "tetap"),
    }
}

/// One line for each file something would happen to, then the totals.
fn preview_text(p: &Preview) -> String {
    let mut out = Vec::new();
    for f in p.files.iter().filter(|f| f.step != Step::Stay) {
        let mut line = format!("{}: {}", step_text(f.step), f.path.display());
        if let Some(to) = &f.to {
            line.push_str(&format!(" -> {}", to.display()));
        }
        if let Some(why) = &f.why {
            line.push_str(&format!(" ({why})"));
        }
        out.push(line);
    }
    if p.counts.is_empty() {
        out.push(tr!("No files in the watched folders.", "Tidak ada file di folder yang dipantau."));
    }
    for c in &p.counts {
        out.push(format!("{}: {} ({})", step_text(c.step), c.files, human_bytes(c.bytes)));
    }
    out.push(tr!("Nothing was changed.", "Tidak ada yang diubah."));
    out.join("\n")
}

fn action_text(a: Action) -> String {
    match a {
        Action::Moved => tr!("moved", "dipindah"),
        Action::Copied => tr!("copied", "disalin"),
        Action::Recycled => tr!("duplicate removed", "duplikat dihapus"),
        Action::Deleted => tr!("deleted", "dihapus permanen"),
        Action::CleanedUp => tr!("cleaned up", "dibersihkan"),
        Action::FolderRemoved => tr!("empty folder removed", "folder kosong dihapus"),
    }
}

fn history(text: &str, json: bool) -> Result<String, String> {
    let journal = report::journal().map_err(|e| e.to_string())?;
    let limit = if json { 0 } else { ROWS };
    let page = query(&journal, &HistoryQuery { text: text.to_string(), limit, ..HistoryQuery::default() });
    if json {
        return pretty(&page);
    }
    let mut out = Vec::new();
    for r in &page.rows {
        let t = localtime::local(r.id.time);
        let mut line = format!(
            "{:04}-{:02}-{:02} {:02}:{:02}  [{}] {}: {}",
            t.year, t.month, t.day, t.hour, t.minute, r.id.session, action_text(r.action), r.from.display()
        );
        if let Some(to) = &r.to {
            line.push_str(&format!(" -> {}", to.display()));
        }
        if r.undone {
            line.push_str(&tr!(" (put back)", " (dikembalikan)"));
        } else if r.unsure {
            line.push_str(&tr!(" (interrupted: not known whether it was done)", " (terputus: tidak diketahui apakah selesai)"));
        }
        out.push(line);
    }
    out.push(tr!("{} of {}", "{} dari {}", page.rows.len(), page.total));
    Ok(out.join("\n"))
}

fn stats(json: bool) -> Result<String, String> {
    let s = report::stats(12).map_err(|e| e.to_string())?;
    if json {
        return pretty(&s);
    }
    let line = |name: String, c: &crate::core::stats::Counts| {
        tr!(
            "{name}: {} moved, {} copied, {} removed, {} freed",
            "{name}: {} dipindah, {} disalin, {} dihapus, {} dibebaskan",
            c.moved,
            c.copied,
            c.removed,
            human_bytes(c.freed)
        )
    };
    let week = s.weeks.last().map(|w| w.total).unwrap_or_default();
    let mut out = vec![
        line(tr!("today", "hari ini"), &s.today.total),
        line(tr!("this week", "minggu ini"), &week),
        line(tr!("since {}", "sejak {}", s.all.from), &s.all.total),
    ];
    out.extend(s.all.by_category.iter().map(|(name, c)| line(format!("  {name}"), c)));
    Ok(out.join("\n"))
}

fn large(dir: &str, json: bool) -> Result<String, String> {
    let q = LargeQuery { limit: if json { 1_000 } else { ROWS }, ..LargeQuery::default() };
    let found = folders::largest(&folder(dir)?, &q, &config()?, &|| false);
    if json {
        return pretty(&found);
    }
    let mut out: Vec<String> = found.files.iter().map(|f| format!("{:>10}  {}", human_bytes(f.file.size), f.file.path.display())).collect();
    out.push(tr!("{} files, {}", "{} file, {}", found.count, human_bytes(found.bytes)));
    Ok(out.join("\n"))
}

fn empty(dir: &str, json: bool) -> Result<String, String> {
    let found = folders::empty(&folder(dir)?, &config()?, &|| false);
    if json {
        return pretty(&found);
    }
    let mut out: Vec<String> = found.folders.iter().map(|f| f.path.display().to_string()).collect();
    out.push(tr!("{} empty folder(s); nothing was changed", "{} folder kosong; tidak ada yang diubah", found.folders.len()));
    Ok(out.join("\n"))
}
