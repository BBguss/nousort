//! What the page can ask for beyond the basics: the dry run, History and
//! statistics, cleaning up, presets and suggested rules, and deciding many
//! Review items at once.

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use nousort_core::history::{EntryRef, HistoryQuery};
use nousort_core::{batch, presets, request, suggest, tr, Category, Rule, Subject};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};

use crate::engine::{EngineCmd, PickedFile};
use crate::folders::{self, LargeQuery};
use crate::preview::{self, Limits};
use crate::probe::Look;
use crate::util::Hwnd;
use crate::{fsops, localtime, look, report, thumbnail, ui};

use super::{App, PendingAction, DIALOG_FILES};

/// Sessions of History sent at once, and files listed for each.
const HISTORY_SESSIONS: usize = 1_000;
const HISTORY_ROWS: u64 = 1_000;
/// Largest number of files the largest-files list shows.
const LARGE_ROWS: usize = 500;

fn arg<T: DeserializeOwned>(args: &Value, key: &str) -> Result<T, String> {
    serde_json::from_value(args[key].clone()).map_err(|e| format!("{key}: {e}"))
}

/// A list that may be left out.
fn list<T: DeserializeOwned>(args: &Value, key: &str) -> Result<Vec<T>, String> {
    if args[key].is_null() {
        Ok(Vec::new())
    } else {
        arg(args, key)
    }
}

/// Folders and files the page names must be full local paths.
fn local(paths: Vec<PathBuf>) -> Result<Vec<PathBuf>, String> {
    match paths.iter().find(|p| !ui::is_local_absolute(p)) {
        Some(p) => Err(tr!("Not a local path: {}", "Bukan path lokal: {}", p.display())),
        None => Ok(paths),
    }
}

/// The files and folders the user chose or dropped, not more than a request may have.
fn chosen(args: &Value) -> Result<Vec<PathBuf>, String> {
    let paths: Vec<PathBuf> = arg(args, "paths")?;
    match request::too_many(paths.len()) {
        Some(why) => Err(why),
        None => local(paths),
    }
}

fn root(args: &Value) -> Result<PathBuf, String> {
    let dir = local(vec![arg(args, "root")?])?.remove(0);
    if !dir.is_dir() {
        return Err(tr!("Folder not found: {}", "Folder tidak ditemukan: {}", dir.display()));
    }
    Ok(dir)
}

impl App {
    /// The slow ones, answered from another thread. `None`: not one of these.
    pub(super) fn feature_in_background(&mut self, cmd: &str, args: &Value, id: u64) -> Option<Result<(), String>> {
        Some(match cmd {
            "rules_plan" => self.start_rules_plan(args, id),
            "sort_plan" => chosen(args).map(|paths| {
                let config = self.config.clone();
                self.background.replace("chosen", id, move |stop| Ok(json!(preview::chosen(&config, &paths, Limits::PAGE, stop))));
            }),
            "history" => self.start_history(args, id),
            "stats" => {
                let weeks = args["weeks"].as_u64().unwrap_or(12).min(60) as u32;
                self.background.replace("stats", id, move |_| {
                    report::stats(weeks).map(|s| json!(s)).map_err(|e| e.to_string())
                });
                Ok(())
            }
            "large_files" => self.start_large(args, id),
            "empty_folders" => root(args).map(|root| {
                let config = self.config.clone();
                self.background.replace("empty", id, move |stop| {
                    Ok(json!(folders::empty(&root, &config, &|| stop.load(Ordering::Relaxed))))
                });
            }),
            "suggest_rule" => self.start_suggest(args, id),
            "thumbnail" => self.start_thumbnail(args, id),
            _ => return None,
        })
    }

    /// The quick ones. `None`: not one of these.
    pub(super) fn feature_command(&mut self, cmd: &str, args: &Value) -> Option<Result<Value, String>> {
        Some(match cmd {
            "search_stop" => {
                ["preview", "large", "empty"].into_iter().for_each(|lane| self.background.stop(lane));
                Ok(Value::Null)
            }
            "put_back" => arg::<Vec<EntryRef>>(args, "refs").map(|refs| {
                self.answer_in_page = true;
                self.send_engine(EngineCmd::PutBack(refs));
                Value::Null
            }),
            "put_back_session" => arg(args, "session").map(|session| {
                self.answer_in_page = true;
                self.send_engine(EngineCmd::PutBackSession(session));
                Value::Null
            }),
            "clean_up" => list(args, "files").and_then(|f| self.ask_clean_up(f, list(args, "folders")?)),
            "presets" => self.rules_or_saved(args).map(|rules| json!(presets::offers(&rules))),
            "pick_files" => Ok(self.pick_files()),
            "review_decide" => self.review_decide(args),
            "sort_once" => chosen(args).map(|paths| {
                self.sort_once(paths);
                Value::Null
            }),
            _ => return None,
        })
    }

    /// The rules on the page if it sent some, else the saved ones.
    fn rules_or_saved(&self, args: &Value) -> Result<Vec<Rule>, String> {
        if args["rules"].is_null() {
            Ok(self.config.rules.clone())
        } else {
            arg(args, "rules")
        }
    }

    /// What all rules on the page, saved or not, would do with the files there
    /// are. Nothing is moved.
    fn start_rules_plan(&mut self, args: &Value, id: u64) -> Result<(), String> {
        let rules = self.rules_or_saved(args)?;
        nousort_core::check_rules(&rules, &self.config.rules).map_err(ui::rule_problem_text)?;
        let config = self.config.clone();
        let review = self.review_paths();
        self.background.replace("preview", id, move |stop| Ok(json!(look::try_all(&config, &rules, &review, stop))));
        Ok(())
    }

    /// `rows`: files listed for each session. A question about one session does
    /// not take the place of the one about the whole list.
    fn start_history(&mut self, args: &Value, id: u64) -> Result<(), String> {
        let mut query: HistoryQuery = arg(args, "query")?;
        query.limit = query.limit.clamp(1, HISTORY_SESSIONS);
        let rows = args["rows"].as_u64().unwrap_or(0).min(HISTORY_ROWS) as usize;
        let lane = if query.session.is_some() { "session" } else { "history" };
        self.background.replace(lane, id, move |stop| {
            let journal = report::journal().map_err(|e| e.to_string())?;
            Ok(report::history(&journal, &query, rows, stop))
        });
        Ok(())
    }

    fn start_large(&mut self, args: &Value, id: u64) -> Result<(), String> {
        let root = root(args)?;
        let category: Option<Category> = arg(args, "category")?;
        let limit = args["limit"].as_u64().unwrap_or(100).clamp(1, LARGE_ROWS as u64) as usize;
        let q = LargeQuery { limit, min_size: args["min_size"].as_u64().unwrap_or(0), category };
        let config = self.config.clone();
        self.background.replace("large", id, move |stop| {
            Ok(json!(folders::largest(&root, &q, &config, &|| stop.load(Ordering::Relaxed))))
        });
        Ok(())
    }

    fn start_suggest(&mut self, args: &Value, id: u64) -> Result<(), String> {
        let paths = local(arg(args, "paths")?)?;
        let rules = self.rules_or_saved(args)?;
        self.background.replace("suggest", id, move |_| {
            let now = localtime::now();
            let look = |p: &PathBuf| {
                let seen = fsops::observe(p).ok().filter(|_| p.is_file())?;
                Some(Look::new(p, seen.size, seen.modified, None, now))
            };
            let looks: Vec<Look> = paths.iter().take(suggest::MAX_FILES).filter_map(look).collect();
            if looks.is_empty() {
                return Err(tr!("Choose at least one file", "Pilih minimal satu file"));
            }
            let subjects: Vec<Subject> = looks.iter().map(Look::subject).collect();
            Ok(json!(suggest::suggest(&subjects, &rules)))
        });
        Ok(())
    }

    /// `null` when the file has no picture. Only for files in Review.
    fn start_thumbnail(&mut self, args: &Value, id: u64) -> Result<(), String> {
        let path: PathBuf = arg(args, "path")?;
        if !self.review.contains(&path) {
            return Err(tr!("Not in Review any more", "Sudah tidak ada di Tinjau"));
        }
        let side = args["side"].as_u64().unwrap_or(96).min(u64::from(u32::MAX)) as u32;
        let cache = Arc::clone(&self.thumbnails);
        self.background.queue("thumbnails", id, move |_| {
            let Some(key) = thumbnail::key(&path, side) else { return Ok(Value::Null) };
            let lock = || cache.lock().unwrap_or_else(|e| e.into_inner());
            let known = lock().get(&key);
            Ok(json!(known.unwrap_or_else(|| {
                let picture = thumbnail::load(&key);
                lock().put(key, picture.clone());
                picture
            })))
        });
        Ok(())
    }

    fn pick_files(&self) -> Value {
        let dialog = rfd::FileDialog::new()
            .set_title(tr!("Choose files", "Pilih file"))
            .set_parent(&Hwnd(self.parent()));
        json!(dialog.pick_files())
    }

    /// One choice for each file (see [`batch`]). The answer is
    /// `{refused, confirm}`: files that cannot be done like that, and the
    /// dialog to show when something would be deleted permanently.
    fn review_decide(&mut self, args: &Value) -> Result<Value, String> {
        let picks: Vec<batch::Pick> = arg(args, "picks")?;
        let b = batch::plan(&self.review, &picks);
        if let Some((_, d)) = b.set_dest.iter().find(|(_, d)| !ui::is_local_absolute(d)) {
            return Err(tr!("Not a local path: {}", "Bukan path lokal: {}", d.display()));
        }
        for (path, dest) in b.set_dest {
            self.send_engine(EngineCmd::ReviewSetDest(path, dest));
        }
        if !b.keep.is_empty() {
            self.send_engine(EngineCmd::ReviewSkip(b.keep));
        }
        let answer = self.review_process(b.process)?;
        Ok(json!({ "refused": b.refused, "confirm": answer.get("confirm") }))
    }

    /// Files (as `large_files` listed them) and empty folders go to the Recycle
    /// Bin after the page asked: the answer is `{confirm: dialog}`. In the
    /// dialog `files` counts everything, `folders` the folders among it.
    fn ask_clean_up(&mut self, files: Vec<PickedFile>, folders: Vec<PathBuf>) -> Result<Value, String> {
        let mut all: Vec<(PathBuf, u64)> = files.iter().map(|f| (f.path.clone(), f.size)).collect();
        all.extend(folders.iter().map(|p| (p.clone(), 0)));
        if all.is_empty() {
            return Ok(Value::Null);
        }
        local(all.iter().map(|(p, _)| p.clone()).collect())?;
        let mut dialog = json!({
            "kind": if files.is_empty() { "folders" } else { "cleanup" },
            "permanent": false,
            "files": all.len(),
            "folders": folders.len(),
            "bytes": files.iter().map(|f| f.size).sum::<u64>(),
        });
        dialog["list"] = ui::dialog_files(&all, DIALOG_FILES);
        Ok(json!({ "confirm": self.ask(PendingAction::CleanUp { files, folders }, dialog)? }))
    }
}
