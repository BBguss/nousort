//! The Review queue (`review.json`): files waiting for the user's confirmation.

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io;
use std::ops::Bound;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize, Serializer};

use crate::rules::{is_key_file, FileFacts};
use crate::statefile;

/// What "Process" does with a Review item that is not a duplicate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewAction {
    #[default]
    Move,
    /// Put a copy in the destination and leave the file.
    Copy,
    /// A clean-up suggestion: send the file to the Recycle Bin.
    CleanUp,
}

impl ReviewAction {
    pub fn is_move(&self) -> bool {
        *self == ReviewAction::Move
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewItem {
    pub path: PathBuf,
    /// The watched folder the file was found in.
    pub source_folder: PathBuf,
    pub size: u64,
    /// Where "Process" moves it; `None` = no matching rule yet.
    #[serde(default)]
    pub dest: Option<PathBuf>,
    /// The name it gets there, when a rule renames it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "ReviewAction::is_move")]
    pub action: ReviewAction,
    /// Set when the file is identical to one already in the destination.
    #[serde(default)]
    pub duplicate_of: Option<PathBuf>,
    pub checked: bool,
    /// Why it is here / why it is not processed (shown to the user).
    #[serde(default)]
    pub reason: Option<String>,
    /// Did the user pick `dest`? Then a change of the rules leaves it alone.
    /// `None` = not known (written by 0.1.0).
    #[serde(default)]
    pub dest_by_user: Option<bool>,
}

/// The queue, in the order the files came in.
///
/// Every change gets the next revision number, so a mirror of the queue (the
/// window's) is kept up to date with the changes only: [`ReviewQueue::changes_since`]
/// here, [`ReviewQueue::apply`] there.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(from = "ReviewFile")]
pub struct ReviewQueue {
    /// By the revision an item came in with, which is its id.
    items: BTreeMap<u64, Slot>,
    ids: HashMap<PathBuf, u64>,
    /// The latest change of each changed item: revision → id.
    changed: BTreeMap<u64, u64>,
    /// What went, by revision.
    gone: VecDeque<(u64, PathBuf)>,
    rev: u64,
    /// What went up to this revision is forgotten.
    forgotten: u64,
}

#[derive(Debug, Clone)]
struct Slot {
    item: ReviewItem,
    /// The key in `changed`, if any.
    changed: Option<u64>,
}

/// What happened to a queue since some revision; made for [`ReviewQueue::apply`].
/// A path in `removed` may be in `added` again.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ReviewChanges {
    /// The revision these lead to.
    pub rev: u64,
    /// `added` is the whole list, whatever was there before.
    pub all: bool,
    pub removed: Vec<PathBuf>,
    /// Items as they are now, in their old places.
    pub changed: Vec<ReviewItem>,
    /// New items for the end of the list, in order.
    pub added: Vec<ReviewItem>,
}

impl ReviewChanges {
    pub fn is_empty(&self) -> bool {
        !self.all && self.removed.is_empty() && self.changed.is_empty() && self.added.is_empty()
    }
}

#[derive(Deserialize)]
struct ReviewFile {
    items: Vec<ReviewItem>,
}

impl From<ReviewFile> for ReviewQueue {
    fn from(f: ReviewFile) -> Self {
        let mut q = ReviewQueue::new();
        for item in f.items {
            q.insert(item);
        }
        q
    }
}

impl Serialize for ReviewQueue {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct File<'a> {
            items: Vec<&'a ReviewItem>,
        }
        File { items: self.iter().collect() }.serialize(s)
    }
}

/// The same items in the same order.
impl PartialEq for ReviewQueue {
    fn eq(&self, other: &Self) -> bool {
        self.iter().eq(other.iter())
    }
}

impl Eq for ReviewQueue {}

impl ReviewQueue {
    pub fn new() -> Self {
        Self::default()
    }

    fn insert(&mut self, item: ReviewItem) -> bool {
        let Entry::Vacant(id) = self.ids.entry(item.path.clone()) else { return false };
        self.rev += 1;
        id.insert(self.rev);
        self.items.insert(self.rev, Slot { item, changed: None });
        true
    }

    /// Add an item unless its path is already queued (the existing entry and the
    /// user's choices on it win). Key files and clean-up suggestions always
    /// start unchecked.
    /// Returns whether it was added.
    pub fn add(&mut self, mut item: ReviewItem) -> bool {
        let name = item.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if item.action == ReviewAction::CleanUp || is_key_file(&FileFacts { name: &name, size: item.size, modified: 0 }) {
            item.checked = false;
        }
        self.insert(item)
    }

    pub fn remove(&mut self, path: &Path) -> Option<ReviewItem> {
        let id = self.ids.remove(path)?;
        let slot = self.items.remove(&id)?;
        if let Some(at) = slot.changed {
            self.changed.remove(&at);
        }
        self.rev += 1;
        self.gone.push_back((self.rev, slot.item.path.clone()));
        // With more of them than items left the whole list is the shorter answer.
        while self.gone.len() > self.items.len() + 1_000 {
            self.forgotten = self.gone.pop_front().map_or(self.forgotten, |(rev, _)| rev);
        }
        Some(slot.item)
    }

    pub fn contains(&self, path: &Path) -> bool {
        self.ids.contains_key(path)
    }

    pub fn get(&self, path: &Path) -> Option<&ReviewItem> {
        Some(&self.items.get(self.ids.get(path)?)?.item)
    }

    /// Change an item in place. Returns whether it exists.
    fn edit(&mut self, path: &Path, change: impl FnOnce(&mut ReviewItem)) -> bool {
        let Some(&id) = self.ids.get(path) else { return false };
        let Some(slot) = self.items.get_mut(&id) else { return false };
        let before = slot.item.clone();
        change(&mut slot.item);
        if slot.item != before {
            self.rev += 1;
            if let Some(old) = slot.changed.replace(self.rev) {
                self.changed.remove(&old);
            }
            self.changed.insert(self.rev, id);
        }
        true
    }

    /// The user chose where the item goes. What was wrong with the old
    /// destination, or identical there, no longer matters: the file is moved.
    /// Returns whether the item exists.
    pub fn set_dest(&mut self, path: &Path, dest: Option<PathBuf>) -> bool {
        self.edit(path, |i| {
            i.dest = dest;
            i.dest_by_user = Some(true);
            i.reason = None;
            i.duplicate_of = None;
            if i.action == ReviewAction::CleanUp {
                i.action = ReviewAction::Move; // it is worth keeping after all
            }
        })
    }

    /// Say why the item was not processed; it keeps its place in the list.
    /// Returns whether the item exists.
    pub fn set_reason(&mut self, path: &Path, reason: Option<String>) -> bool {
        self.edit(path, |i| i.reason = reason)
    }

    /// Replace what the rules decided about an item (everything but its path
    /// and tick), in place. Returns whether the item exists.
    pub fn update(&mut self, new: ReviewItem) -> bool {
        let path = new.path.clone();
        self.edit(&path, |i| *i = ReviewItem { checked: i.checked, ..new })
    }

    /// Returns whether the item exists.
    pub fn set_checked(&mut self, path: &Path, checked: bool) -> bool {
        self.edit(path, |i| i.checked = checked)
    }

    /// In the order the files came in.
    pub fn iter(&self) -> impl Iterator<Item = &ReviewItem> {
        self.items.values().map(|s| &s.item)
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Goes up with every change.
    pub fn rev(&self) -> u64 {
        self.rev
    }

    /// What changed after revision `since`, for somebody who had the queue as it
    /// was then. 0 = nothing yet: the whole list.
    pub fn changes_since(&self, since: u64) -> ReviewChanges {
        if since == 0 || since < self.forgotten || since > self.rev {
            return ReviewChanges { rev: self.rev, all: true, added: self.iter().cloned().collect(), ..Default::default() };
        }
        let after = (Bound::Excluded(since), Bound::Unbounded);
        let item = |id: &u64| self.items.get(id).map(|s| s.item.clone());
        ReviewChanges {
            rev: self.rev,
            all: false,
            removed: self.gone.iter().rev().take_while(|(rev, _)| *rev > since).map(|(_, p)| p.clone()).collect(),
            // A new item that was changed is among the new ones, as it is now.
            changed: self.changed.range(after).filter(|(_, id)| **id <= since).filter_map(|(_, id)| item(id)).collect(),
            added: self.items.range(after).map(|(_, s)| s.item.clone()).collect(),
        }
    }

    /// Add to the state of the app what a page with revision `has` of the list
    /// (0 = it has nothing) needs: `review`, the whole list, or
    /// `review_changes`, the changes since then. Neither when nothing changed.
    pub fn add_to(&self, state: &mut serde_json::Value, has: u64) {
        state["review_rev"] = self.rev.into();
        let changes = self.changes_since(has);
        if changes.all {
            state["review"] = serde_json::json!(changes.added);
        } else if !changes.is_empty() || has != self.rev {
            state["review_changes"] = serde_json::json!(changes);
            state["review_changes"]["from"] = has.into();
        }
    }

    /// Bring a mirror up to date. The changes must be those since the revision
    /// it is at. It then has the same revision, so it can tell a third one what
    /// changed in the same way.
    pub fn apply(&mut self, changes: ReviewChanges) {
        if changes.all {
            *self = ReviewQueue::new();
        }
        for p in &changes.removed {
            self.remove(p);
        }
        for i in changes.changed {
            let path = i.path.clone();
            self.edit(&path, |old| *old = i);
        }
        for i in changes.added {
            self.insert(i);
        }
        // Never more steps than the original took.
        debug_assert!(self.rev <= changes.rev, "{} > {}", self.rev, changes.rev);
        self.rev = self.rev.max(changes.rev);
        if changes.all {
            self.forgotten = self.rev;
        }
    }

    /// Read `review.json`; a missing file is an empty queue.
    ///
    /// A corrupt file is renamed out of the way (`review.json.bad`, or
    /// `review.json.bad2`, … if that exists) so its data survives, and an empty
    /// queue is returned together with the new path for the caller to warn about.
    pub fn load(path: &Path) -> io::Result<(ReviewQueue, Option<PathBuf>)> {
        let (q, bad) = statefile::load_json(path)?;
        Ok((q.unwrap_or_default(), bad))
    }

    /// The list as it is on the disk now; empty if it cannot be read.
    pub fn read_only(path: &Path) -> ReviewQueue {
        statefile::peek_json(path).unwrap_or_default()
    }

    /// Write `review.json` atomically (temp file + rename).
    pub fn save(&self, path: &Path) -> io::Result<()> {
        statefile::write_atomic(path, &serde_json::to_vec_pretty(self).map_err(io::Error::other)?)
    }
}

/// What a second look at a Review item leads to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Recheck {
    /// Nothing to change, except that `dest_by_user` is now known.
    Keep { dest_by_user: bool },
    /// The rules send it somewhere else now, or the file has another size:
    /// look for a duplicate there again.
    Reroute { dest: PathBuf },
    /// No rule wants it any more (or it is in its destination): leave the file alone.
    Drop,
}

/// Compare a Review item with what the rules say now. `rule_dest` is the
/// destination folder (`None` = no rule moves it), `size` the file's size now.
pub fn recheck(item: &ReviewItem, rule_dest: Option<PathBuf>, size: u64) -> Recheck {
    // 0.1.0 did not note who chose the destination, and never followed a
    // rule change: one that is not the rule's may be the user's. Keep it.
    let by_user = item.dest_by_user.unwrap_or(item.dest.is_some() && item.dest != rule_dest);
    if by_user {
        return Recheck::Keep { dest_by_user: true };
    }
    match rule_dest {
        None => Recheck::Drop,
        Some(d) if item.path.parent() == Some(d.as_path()) => Recheck::Drop,
        Some(d) if item.dest.as_ref() == Some(&d) && item.size == size => Recheck::Keep { dest_by_user: false },
        Some(dest) => Recheck::Reroute { dest },
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn item(path: &str, checked: bool) -> ReviewItem {
        ReviewItem {
            path: path.into(),
            source_folder: "dl".into(),
            size: 10,
            checked,
            dest_by_user: Some(false),
            ..ReviewItem::default()
        }
    }

    #[test]
    fn reason_and_reroute_keep_place_and_tick() {
        let mut q = ReviewQueue::new();
        for p in ["dl/a", "dl/b", "dl/c"] {
            q.add(item(p, p != "dl/a"));
        }
        assert!(q.set_reason(Path::new("dl/a"), Some("in use".into())));
        assert!(q.update(ReviewItem { dest: Some("New".into()), ..item("dl/a", true) }));
        assert!(!q.update(item("dl/none", true)));
        assert!(!q.set_reason(Path::new("dl/none"), None));
        let order: Vec<&Path> = q.iter().map(|i| i.path.as_path()).collect();
        assert_eq!(order, [Path::new("dl/a"), Path::new("dl/b"), Path::new("dl/c")]);
        let a = q.get(Path::new("dl/a")).unwrap();
        assert_eq!((a.dest.as_deref(), a.checked), (Some(Path::new("New")), false));
        // The user's choice clears a reason about the old destination.
        q.set_reason(Path::new("dl/b"), Some("drive missing".into()));
        q.set_dest(Path::new("dl/b"), Some("Mine".into()));
        let b = q.get(Path::new("dl/b")).unwrap();
        assert_eq!((b.reason.as_ref(), b.dest_by_user), (None, Some(true)));
        q.remove(Path::new("dl/b"));
        assert!(!q.contains(Path::new("dl/b")) && q.get(Path::new("dl/b")).is_none());
        assert!(q.add(item("dl/b", true)), "can come back");
    }

    #[test]
    fn recheck_follows_the_rules_but_not_over_the_user() {
        let rule = |d: &str| Some(PathBuf::from(d));
        let by_rule = ReviewItem { dest: rule("Pics"), ..item("dl/a.jpg", true) };
        assert_eq!(recheck(&by_rule, rule("Pics"), 10), Recheck::Keep { dest_by_user: false });
        assert_eq!(recheck(&by_rule, rule("Photos"), 10), Recheck::Reroute { dest: "Photos".into() });
        assert_eq!(recheck(&by_rule, rule("Pics"), 11), Recheck::Reroute { dest: "Pics".into() });
        assert_eq!(recheck(&by_rule, None, 10), Recheck::Drop);
        assert_eq!(recheck(&by_rule, rule("dl"), 10), Recheck::Drop);

        let by_user = ReviewItem { dest: rule("Mine"), dest_by_user: Some(true), ..by_rule.clone() };
        for d in [rule("Pics"), rule("Mine"), None] {
            assert_eq!(recheck(&by_user, d, 10), Recheck::Keep { dest_by_user: true });
        }
        // From 0.1.0: as the rule says = the rule's; anything else may be the user's.
        let old = ReviewItem { dest_by_user: None, ..by_rule };
        assert_eq!(recheck(&old, rule("Pics"), 10), Recheck::Keep { dest_by_user: false });
        assert_eq!(recheck(&old, rule("Photos"), 10), Recheck::Keep { dest_by_user: true });
    }

    #[test]
    fn review_file_of_0_1_0_still_loads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("review.json");
        let text = r#"{ "items": [
            { "path": "C:\\dl\\a.jpg", "source_folder": "C:\\dl", "size": 5, "dest": "C:\\Pictures",
              "duplicate_of": null, "checked": true, "reason": null },
            { "path": "C:\\dl\\id_rsa", "source_folder": "C:\\dl", "size": 6, "checked": false }
        ] }"#;
        fs::write(&path, text).unwrap();
        let (q, bad) = ReviewQueue::load(&path).unwrap();
        assert_eq!((q.len(), bad), (2, None));
        assert!(q.contains(Path::new("C:\\dl\\id_rsa")));
        assert_eq!(nth(&q, 0).dest_by_user, None);
        q.save(&path).unwrap();
        assert_eq!(ReviewQueue::load(&path).unwrap().0, q);
    }

    fn nth(q: &ReviewQueue, n: usize) -> &ReviewItem {
        q.iter().nth(n).unwrap()
    }

    #[test]
    fn long_queue_stays_quick() {
        let start = std::time::Instant::now();
        let mut q = ReviewQueue::new();
        let name = |n: usize| PathBuf::from(format!("dl/{n}.jpg"));
        for n in 0..50_000 {
            assert!(q.add(item(&format!("dl/{n}.jpg"), true)));
        }
        assert!(!q.add(item("dl/7.jpg", true)));
        assert_eq!(q.len(), 50_000);
        let mut seen = q.rev();
        for n in 0..50_000 {
            assert!(q.get(&name(n)).is_some() && q.set_checked(&name(n), false));
            assert_eq!(q.changes_since(seen).changed.len(), 1);
            seen = q.rev();
        }
        for n in (0..50_000).rev() {
            assert!(q.remove(&name(n)).is_some());
        }
        assert!(start.elapsed().as_secs() < 10, "{:?}", start.elapsed());
    }

    #[test]
    fn a_mirror_follows_with_the_changes_only() {
        let mut q = ReviewQueue::new();
        for p in ["dl/a", "dl/b", "dl/c", "dl/d"] {
            q.add(item(p, true));
        }
        let mut mirror = ReviewQueue::new();
        let first = q.changes_since(mirror.rev());
        assert!(first.all && first.added.len() == 4);
        mirror.apply(first);
        assert_eq!((&mirror, mirror.rev()), (&q, q.rev()));
        assert!(q.changes_since(mirror.rev()).is_empty());

        let seen = q.rev();
        q.set_reason(Path::new("dl/a"), Some("in use".into()));
        q.set_reason(Path::new("dl/a"), Some("in use".into())); // nothing new
        q.set_checked(Path::new("dl/c"), false);
        q.remove(Path::new("dl/b"));
        q.add(item("dl/e", true));
        q.set_checked(Path::new("dl/e"), false);
        q.remove(Path::new("dl/c"));
        q.add(item("dl/c", true)); // back, at the end
        q.add(item("dl/f", true));
        q.remove(Path::new("dl/f")); // came and went
        let c = q.changes_since(seen);
        let paths = |items: &[ReviewItem]| items.iter().map(|i| i.path.display().to_string()).collect::<Vec<_>>();
        assert!(!c.all);
        assert_eq!((paths(&c.changed), paths(&c.added)), (vec!["dl/a".into()], vec!["dl/e".into(), "dl/c".to_string()]));
        assert!(!c.added[0].checked);
        mirror.apply(c);
        assert_eq!((&mirror, mirror.rev()), (&q, q.rev()));
        // The mirror can tell the page what changed just as well.
        let mut page = ReviewQueue::new();
        page.apply(mirror.changes_since(0));
        assert_eq!(page, q);
        q.remove(Path::new("dl/a"));
        mirror.apply(q.changes_since(mirror.rev()));
        page.apply(mirror.changes_since(page.rev()));
        assert_eq!((&page, page.rev()), (&q, q.rev()));
        assert_eq!(q.changes_since(seen + 1_000), q.changes_since(0), "a revision that never was");
    }

    #[test]
    fn a_page_gets_the_list_once_and_then_the_changes() {
        let mut q = ReviewQueue::new();
        let state = |q: &ReviewQueue, has: u64| {
            let mut v = serde_json::json!({ "review_count": q.len() });
            q.add_to(&mut v, has);
            v
        };
        assert_eq!(state(&q, 0)["review"], serde_json::json!([]));
        for p in ["dl/a", "dl/b", "dl/c"] {
            q.add(item(p, true));
        }
        let first = state(&q, 0);
        assert_eq!((first["review"].as_array().unwrap().len(), &first["review_rev"]), (3, &q.rev().into()));
        assert!(first.get("review_changes").is_none());

        let has = q.rev();
        let same = state(&q, has);
        assert!(same.get("review").is_none() && same.get("review_changes").is_none());

        q.remove(Path::new("dl/a"));
        q.set_checked(Path::new("dl/c"), false);
        q.add(item("dl/d", true));
        q.remove(Path::new("dl/b"));
        q.add(item("dl/b", true)); // back, at the end
        let v = state(&q, has);
        assert!(v.get("review").is_none(), "only the changes");
        let c = &v["review_changes"];
        assert_eq!((&c["from"], &v["review_rev"]), (&has.into(), &q.rev().into()));
        let mut gone: Vec<_> = c["removed"].as_array().unwrap().iter().map(|p| p.as_str().unwrap()).collect();
        gone.sort();
        assert_eq!(gone, ["dl/a", "dl/b"]);
        assert_eq!((&c["changed"][0]["path"], &c["changed"][0]["checked"]), (&"dl/c".into(), &false.into()));
        assert_eq!((&c["added"][0]["path"], &c["added"][1]["path"]), (&"dl/d".into(), &"dl/b".into()));
        // A file that came and went leaves no change, but a new revision.
        let has = q.rev();
        q.add(item("dl/x", true));
        q.remove(Path::new("dl/x"));
        assert_eq!(state(&q, has)["review_changes"]["from"], has);
        assert!(state(&q, q.rev() + 9)["review"].is_array(), "a revision that never was");
    }

    #[test]
    fn a_mirror_that_is_far_behind_gets_the_whole_list() {
        let mut q = ReviewQueue::new();
        for n in 0..3_000 {
            q.add(item(&format!("dl/{n}"), true));
        }
        let seen = q.rev();
        for n in 0..2_500 {
            q.remove(Path::new(&format!("dl/{n}")));
        }
        let c = q.changes_since(seen);
        assert!(c.all && c.removed.is_empty());
        assert_eq!(c.added.len(), 500);
        assert!(q.gone.len() <= 1_500);
        let mut mirror = ReviewQueue::new();
        mirror.apply(c);
        assert_eq!(mirror, q);
        assert_eq!(q.changes_since(q.rev() - 3).removed.len(), 3);
    }

    #[test]
    fn review_dedupes_and_keys_unchecked() {
        let mut q = ReviewQueue::new();
        assert!(q.add(item("dl/a.jpg", true)));
        assert!(!q.add(item("dl/a.jpg", false)));
        assert_eq!(q.len(), 1);
        assert!(nth(&q, 0).checked, "first entry kept");
        assert!(q.add(item("dl/id_rsa.pem", true)));
        assert!(!nth(&q, 1).checked, "key files start unchecked");
    }

    #[test]
    fn edit_remove_and_persist() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nousort").join("review.json");
        assert_eq!(ReviewQueue::load(&path).unwrap(), (ReviewQueue::new(), None));

        let mut q = ReviewQueue::new();
        q.add(item("dl/a.jpg", true));
        q.add(item("dl/b.zip", true));
        assert!(q.set_dest(Path::new("dl/a.jpg"), Some("Pictures".into())));
        assert!(q.set_checked(Path::new("dl/b.zip"), false));
        assert!(!q.set_checked(Path::new("dl/none"), false));
        q.save(&path).unwrap();

        let (mut loaded, bad) = ReviewQueue::load(&path).unwrap();
        assert_eq!(bad, None);
        assert_eq!(loaded, q);
        assert_eq!(nth(&loaded, 0).dest, Some(PathBuf::from("Pictures")));
        assert!(!nth(&loaded, 1).checked);
        assert_eq!(loaded.remove(Path::new("dl/a.jpg")).map(|i| i.path), Some(PathBuf::from("dl/a.jpg")));
        assert_eq!(loaded.len(), 1);
        assert!(loaded.remove(Path::new("dl/a.jpg")).is_none());
    }

    #[test]
    fn clean_up_suggestions_start_unchecked() {
        let mut q = ReviewQueue::new();
        q.add(ReviewItem { action: ReviewAction::CleanUp, ..item("dl/setup.exe", true) });
        q.add(ReviewItem { action: ReviewAction::CleanUp, ..item("dl/old.zip", true) });
        // Given a destination, it is a file to move like any other.
        q.set_dest(Path::new("dl/old.zip"), Some("Archive".into()));
        assert_eq!(q.get(Path::new("dl/old.zip")).unwrap().action, ReviewAction::Move);
        assert!(!nth(&q, 0).checked);
    }

    #[test]
    fn a_chosen_folder_means_move_not_remove() {
        let mut q = ReviewQueue::new();
        q.add(ReviewItem { dest: Some("Pictures".into()), duplicate_of: Some("Pictures/a.jpg".into()), ..item("dl/a.jpg", true) });
        assert!(q.set_dest(Path::new("dl/a.jpg"), Some("Keep".into())));
        let a = q.get(Path::new("dl/a.jpg")).unwrap();
        assert_eq!((a.dest.as_deref(), a.duplicate_of.as_ref()), (Some(Path::new("Keep")), None));
    }

    #[test]
    fn queue_of_0_1_0_still_loads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("review.json");
        let old = r#"{ "items": [ { "path": "dl/a.jpg", "source_folder": "dl", "size": 10, "dest": "Pictures",
            "duplicate_of": null, "checked": true, "reason": "why" } ] }"#;
        fs::write(&path, old).unwrap();
        let (q, bad) = ReviewQueue::load(&path).unwrap();
        assert_eq!(bad, None);
        let want = ReviewItem { dest: Some("Pictures".into()), reason: Some("why".into()), dest_by_user: None, ..item("dl/a.jpg", true) };
        assert!(q.iter().eq([&want]));
        // Nothing new is written for an item that uses nothing new.
        let text = serde_json::to_string(&q).unwrap();
        assert!(!text.contains("action") && !text.contains("name"), "{text}");
    }

    #[test]
    fn corrupt_file_kept_aside() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("review.json");
        fs::write(&path, "{ not json").unwrap();
        let (q, bad) = ReviewQueue::load(&path).unwrap();
        assert!(q.is_empty());
        let bad = bad.expect("corruption reported");
        assert_eq!(bad, dir.path().join("review.json.bad"));
        assert_eq!(fs::read_to_string(&bad).unwrap(), "{ not json");
        assert!(!path.exists());

        // A second corrupt file does not overwrite the first backup.
        fs::write(&path, "[[[").unwrap();
        let (_, bad2) = ReviewQueue::load(&path).unwrap();
        assert_eq!(bad2, Some(dir.path().join("review.json.bad2")));
        assert_eq!(fs::read_to_string(&bad).unwrap(), "{ not json");

        // Saving afterwards writes a fresh file and leaves the backups alone.
        q.save(&path).unwrap();
        assert_eq!(ReviewQueue::load(&path).unwrap(), (ReviewQueue::new(), None));
        assert!(bad.exists());
    }
}
