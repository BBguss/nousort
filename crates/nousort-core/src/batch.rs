//! Deciding many Review items at once, e.g. from the keyboard: one choice per
//! file, turned into the engine's existing steps (set destination, process,
//! keep). Nothing is confirmed here: whatever needs a confirmation when
//! processed still asks for it.

use std::collections::HashMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::review::{ReviewAction, ReviewQueue};

/// What to do with one file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Choice {
    /// Do what the item proposes.
    Accept,
    /// Put it in this folder instead.
    Dest(PathBuf),
    /// Leave the file where it is, for good.
    Keep,
    /// Decide later.
    Later,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pick {
    pub path: PathBuf,
    pub choice: Choice,
}

/// The steps for the engine, in this order.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Batch {
    pub set_dest: Vec<(PathBuf, PathBuf)>,
    pub process: Vec<PathBuf>,
    pub keep: Vec<PathBuf>,
    /// Picks that cannot be done: not in Review any more, or accepted without
    /// a destination.
    pub refused: Vec<PathBuf>,
}

/// Turn `picks` into steps. The last choice for a file wins.
pub fn plan(review: &ReviewQueue, picks: &[Pick]) -> Batch {
    let last: HashMap<&PathBuf, usize> = picks.iter().enumerate().map(|(n, p)| (&p.path, n)).collect();
    let mut b = Batch::default();
    for (_, p) in picks.iter().enumerate().filter(|(n, p)| last[&p.path] == *n) {
        let path = p.path.clone();
        let Some(item) = review.get(&path) else {
            b.refused.push(path);
            continue;
        };
        let ready = item.dest.is_some() || item.duplicate_of.is_some() || item.action == ReviewAction::CleanUp;
        match &p.choice {
            Choice::Accept if ready => b.process.push(path),
            Choice::Accept => b.refused.push(path),
            // A duplicate or an old file is not moved somewhere by a slip.
            Choice::Dest(_) if item.duplicate_of.is_some() || item.action == ReviewAction::CleanUp => b.refused.push(path),
            Choice::Dest(d) => {
                b.set_dest.push((path.clone(), d.clone()));
                b.process.push(path);
            }
            Choice::Keep => b.keep.push(path),
            Choice::Later => {}
        }
    }
    b
}

/// Which file gets the focus once `handled` are gone from `order`: the next
/// one after `current`, else the one before.
pub fn focus_after<'a>(order: &'a [PathBuf], handled: &[PathBuf], current: &PathBuf) -> Option<&'a PathBuf> {
    let at = order.iter().position(|p| p == current)?;
    let left = |p: &&PathBuf| !handled.contains(p);
    order[at..].iter().find(left).or_else(|| order[..at].iter().rev().find(left))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::review::ReviewItem;

    fn item(path: &str) -> ReviewItem {
        ReviewItem { path: path.into(), source_folder: "dl".into(), dest: Some("Docs".into()), ..ReviewItem::default() }
    }

    fn pick(path: &str, choice: Choice) -> Pick {
        Pick { path: path.into(), choice }
    }

    fn paths(p: &[&str]) -> Vec<PathBuf> {
        p.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn choices_become_steps() {
        let mut items = ReviewQueue::new();
        for i in [
            item("a"),
            item("b"),
            item("c"),
            item("d"),
            ReviewItem { dest: None, ..item("nowhere") },
            ReviewItem { dest: None, action: ReviewAction::CleanUp, ..item("old") },
            ReviewItem { dest: None, duplicate_of: Some("x".into()), ..item("dup") },
        ] {
            items.add(i);
        }
        let b = plan(
            &items,
            &[
                pick("a", Choice::Keep),
                pick("a", Choice::Accept),
                pick("b", Choice::Dest("Else".into())),
                pick("c", Choice::Keep),
                pick("d", Choice::Later),
                pick("nowhere", Choice::Accept),
                pick("old", Choice::Accept),
                pick("dup", Choice::Accept),
                pick("gone", Choice::Accept),
            ],
        );
        assert_eq!(b.process, paths(&["a", "b", "old", "dup"]));
        assert_eq!(b.set_dest, [("b".into(), "Else".into())]);
        assert_eq!(b.keep, paths(&["c"]));
        assert_eq!(b.refused, paths(&["nowhere", "gone"]));
        let b = plan(&items, &[pick("old", Choice::Dest("x".into())), pick("dup", Choice::Dest("x".into()))]);
        assert_eq!((b.refused.len(), b.process.len()), (2, 0));
    }

    #[test]
    fn choices_from_the_page() {
        let p: Vec<Pick> =
            serde_json::from_str(r#"[{"path":"a","choice":"accept"},{"path":"b","choice":{"dest":"D:\\x"}}]"#).unwrap();
        assert_eq!(p, [pick("a", Choice::Accept), pick("b", Choice::Dest(r"D:\x".into()))]);
    }

    #[test]
    fn focus_moves_on() {
        let order = paths(&["a", "b", "c", "d"]);
        let next = |handled: &[&str], cur: &str| focus_after(&order, &paths(handled), &cur.into()).map(|p| p.to_str().unwrap().to_string());
        assert_eq!(next(&["b"], "b").as_deref(), Some("c"));
        assert_eq!(next(&["b", "c"], "b").as_deref(), Some("d"));
        assert_eq!(next(&["c", "d"], "d").as_deref(), Some("b"));
        assert_eq!(next(&["a", "b", "c", "d"], "a"), None);
        assert_eq!(next(&["a"], "c").as_deref(), Some("c"));
    }
}
