//! What becomes of a file a rule matched, and the dry run built on it: the
//! engine and the preview take the same decision ([`verdict`]), so a preview
//! says what the engine would do. Nothing here touches a file.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::config::{DupAction, RemoveMode, Settings};
use crate::dupes::{is_duplicate_in_dir, Hasher};
use crate::naming::unique_name;
use crate::rules::{Conflict, Decision, Rule, RuleAction};
use crate::stability::Route;
use crate::{tr, Mode};

/// Why a file waits in Review.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// It was in the folder before the folder was watched.
    Backlog,
    KeyFile,
    /// The folder is in Manual mode.
    Manual,
    /// A duplicate, and the settings say to ask.
    Ask,
    /// A duplicate, and removing is permanent.
    Permanent,
    /// A duplicate whose removal could not be undone later.
    NoJournal,
    NoRecycleBin,
}

impl Why {
    /// The note shown with the file; nothing for a Manual folder or "ask".
    pub fn message(self) -> Option<String> {
        Some(match self {
            Why::Backlog => tr!("Was already here when the folder was added", "Sudah ada saat folder ditambahkan"),
            Why::KeyFile => tr!("Key file: needs your confirmation", "File kunci: perlu konfirmasi Anda"),
            Why::Manual | Why::Ask => return None,
            Why::Permanent => {
                tr!("Duplicate: permanent delete needs your confirmation", "Duplikat: hapus permanen perlu konfirmasi Anda")
            }
            Why::NoJournal => {
                tr!("Duplicate: the undo journal cannot be written", "Duplikat: jurnal pembatalan tidak dapat ditulis")
            }
            Why::NoRecycleBin => tr!(
                "Duplicate: this drive has no usable Recycle Bin, or the path is too long for it",
                "Duplikat: drive ini tidak punya Recycle Bin yang bisa dipakai, atau jalurnya terlalu panjang"
            ),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Move or copy it, as the rule says.
    Act,
    /// It is a duplicate: to the Recycle Bin.
    Remove,
    /// The copy the rule wants is already there.
    Nothing,
    Review(Why),
}

/// What is known about a file whose destination is there.
pub struct Situation<'a> {
    pub route: Route,
    /// It was in the folder before the folder was watched.
    pub backlog: bool,
    pub action: RuleAction,
    /// An identical file is already in the destination.
    pub duplicate: bool,
    pub journal_ok: bool,
    pub can_recycle: &'a dyn Fn() -> bool,
}

/// What happens to the file.
pub fn verdict(s: &Situation, settings: &Settings) -> Verdict {
    if s.action == RuleAction::Copy && s.duplicate {
        // The original is never a "duplicate" to remove: it is what was copied.
        return Verdict::Nothing;
    }
    match s.route {
        Route::Review if s.backlog => Verdict::Review(Why::Backlog),
        Route::Review => Verdict::Review(Why::KeyFile),
        Route::Act(Mode::Manual) => Verdict::Review(Why::Manual),
        Route::Act(Mode::Automatic) if !s.duplicate => Verdict::Act,
        Route::Act(Mode::Automatic) if settings.dup_action == DupAction::Ask => Verdict::Review(Why::Ask),
        // Never delete permanently in the background.
        Route::Act(Mode::Automatic) if settings.remove == RemoveMode::Permanent => Verdict::Review(Why::Permanent),
        Route::Act(Mode::Automatic) if !s.journal_ok => Verdict::Review(Why::NoJournal),
        Route::Act(Mode::Automatic) if !(s.can_recycle)() => Verdict::Review(Why::NoRecycleBin),
        Route::Act(Mode::Automatic) => Verdict::Remove,
    }
}

// ---------------------------------------------------------------- dry run

/// What would happen to one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    Move,
    Copy,
    /// Identical to a file in the destination: to the Recycle Bin.
    RemoveDuplicate,
    /// It would wait in Review.
    Review,
    Stay,
}

/// Why a file would stay where it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stay {
    NoRule,
    /// A rule says to leave it.
    Rule,
    InPlace,
    /// The name is taken and the rule says to skip.
    NameTaken,
    DriveMissing,
    /// The user put or left it there.
    Kept,
    InReview,
    Copied,
}

impl Stay {
    pub fn message(self) -> String {
        match self {
            Stay::NoRule => tr!("No rule matches", "Tidak ada aturan yang cocok"),
            Stay::Rule => tr!("A rule leaves it in place", "Aturan membiarkannya di tempat"),
            Stay::InPlace => tr!("Already in its destination", "Sudah di folder tujuannya"),
            Stay::NameTaken => tr!("A file with this name is already there", "File dengan nama ini sudah ada"),
            Stay::DriveMissing => tr!("Destination drive missing", "Drive tujuan tidak ada"),
            Stay::Kept => tr!("You left this file here", "Anda membiarkan file ini di sini"),
            Stay::InReview => tr!("Already waiting in Review", "Sudah menunggu di Tinjau"),
            Stay::Copied => tr!("Already copied", "Sudah disalin"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Planned {
    pub path: PathBuf,
    pub size: u64,
    pub step: Step,
    /// The rule that matched (its id).
    pub rule: Option<u32>,
    /// Full new path, when it would get one.
    pub to: Option<PathBuf>,
    pub duplicate_of: Option<PathBuf>,
    pub why: Option<String>,
}

/// (volume serial, file index) of a folder, or of the one a link leads to.
pub type FolderKey = (u64, u64);

/// Is `a` the folder `b`, be it by way of a link? What `key` cannot tell counts
/// as two folders, and so does index 0, which some network drives have for all.
pub fn same_folder(a: &Path, b: &Path, mut key: impl FnMut(&Path) -> Option<FolderKey>) -> bool {
    fold(a) == fold(b) || key(a).is_some_and(|k| k.1 != 0 && key(b) == Some(k))
}

/// What the dry run asks about the disk; it only ever reads.
pub trait Disk {
    /// Every name in `dir` (none when it does not exist).
    fn names(&self, dir: &Path) -> Vec<String>;
    /// Files of exactly `size` bytes in `dir`.
    fn files_of_size(&self, dir: &Path, size: u64) -> Vec<PathBuf>;
    fn drive_missing(&self, dir: &Path) -> bool;
    fn can_recycle(&self, file: &Path, size: u64) -> bool;
    /// Which folder `dir` really is ([`same_folder`]).
    fn folder_key(&self, _dir: &Path) -> Option<FolderKey> {
        None
    }
    /// Was this version of the file already copied there by a rule?
    fn copied(&self, _file: &Path, _dest: &Path) -> bool {
        false
    }
}

/// One file of a dry run.
pub struct Incoming<'a> {
    pub path: &'a Path,
    pub size: u64,
    pub route: Route,
    pub backlog: bool,
}

/// Plans file after file, keeping track of the names and copies the files
/// before it would leave in each destination.
pub struct Planner<'a> {
    settings: &'a Settings,
    disk: &'a dyn Disk,
    hasher: &'a dyn Hasher,
    taken: HashMap<String, HashSet<String>>,
    placed: HashMap<(String, u64), Vec<PathBuf>>,
    keys: HashMap<String, Option<FolderKey>>,
}

fn fold(p: &Path) -> String {
    p.to_string_lossy().trim_end_matches(['\\', '/']).to_lowercase()
}

fn name_of(p: &Path) -> String {
    let t = p.to_string_lossy();
    t.rsplit(['\\', '/']).next().unwrap_or(&t).to_string()
}

impl<'a> Planner<'a> {
    pub fn new(settings: &'a Settings, disk: &'a dyn Disk, hasher: &'a dyn Hasher) -> Planner<'a> {
        Planner { settings, disk, hasher, taken: HashMap::new(), placed: HashMap::new(), keys: HashMap::new() }
    }

    /// A file that stays where it is.
    pub fn stay(f: &Incoming, rule: Option<u32>, why: Stay) -> Planned {
        let path = f.path.to_path_buf();
        Planned { path, size: f.size, step: Step::Stay, rule, to: None, duplicate_of: None, why: Some(why.message()) }
    }

    /// What happens to `f`: `rule` is the first one matching it, `decision`
    /// what that rule wants, with its destination as a real folder.
    pub fn plan(&mut self, f: &Incoming, rule: Option<&Rule>, decision: Option<(&Decision, &Path)>) -> Planned {
        let id = rule.map(|r| r.id);
        let Some((d, dest)) = decision else {
            return Self::stay(f, id, if rule.is_some() { Stay::Rule } else { Stay::NoRule });
        };
        let parent = f.path.to_string_lossy();
        let parent = parent.rsplit_once(['\\', '/']).map_or("", |(dir, _)| dir);
        let (disk, keys) = (self.disk, &mut self.keys);
        if same_folder(Path::new(parent), dest, |d| *keys.entry(fold(d)).or_insert_with(|| disk.folder_key(d))) {
            return Self::stay(f, id, Stay::InPlace);
        }
        if self.disk.drive_missing(dest) {
            return Self::stay(f, id, Stay::DriveMissing);
        }
        if d.rule.action == RuleAction::Copy && self.disk.copied(f.path, dest) {
            return Self::stay(f, id, Stay::Copied);
        }
        let duplicate_of = self.duplicate(f, dest);
        let situation = Situation {
            route: f.route,
            backlog: f.backlog,
            action: d.rule.action,
            duplicate: duplicate_of.is_some(),
            journal_ok: true,
            can_recycle: &|| self.disk.can_recycle(f.path, f.size),
        };
        let verdict = verdict(&situation, self.settings);
        let name = d.name.clone().unwrap_or_else(|| name_of(f.path));
        let free = self.free_name(dest, &name, d.rule.conflict);
        let mut out = Planned {
            path: f.path.to_path_buf(),
            size: f.size,
            step: Step::Review,
            rule: id,
            to: free.as_ref().map(|n| dest.join(n)),
            duplicate_of,
            why: None,
        };
        match verdict {
            Verdict::Nothing => return Self::stay(f, id, Stay::Copied),
            Verdict::Review(why) => out.why = why.message(),
            Verdict::Remove => (out.step, out.to) = (Step::RemoveDuplicate, None),
            Verdict::Act => {
                let Some(free) = free else { return Self::stay(f, id, Stay::NameTaken) };
                out.step = if d.rule.action == RuleAction::Copy { Step::Copy } else { Step::Move };
                self.names(dest).insert(free.to_lowercase());
                self.placed.entry((fold(dest), f.size)).or_default().push(f.path.to_path_buf());
            }
        }
        out
    }

    fn names(&mut self, dest: &Path) -> &mut HashSet<String> {
        let disk = self.disk;
        self.taken.entry(fold(dest)).or_insert_with(|| disk.names(dest).iter().map(|n| n.to_lowercase()).collect())
    }

    /// The name the file gets in `dest`; `None` = taken, and the rule skips.
    fn free_name(&mut self, dest: &Path, name: &str, conflict: Conflict) -> Option<String> {
        let taken = self.names(dest);
        let pick = unique_name(&|n: &str| taken.contains(&n.to_lowercase()), name);
        (pick == name || conflict == Conflict::Number).then_some(pick)
    }

    /// An identical file that is in `dest`, or would be by now.
    fn duplicate(&self, f: &Incoming, dest: &Path) -> Option<PathBuf> {
        if !self.settings.check_dest_dupes || self.settings.dup_action == DupAction::KeepBoth {
            return None;
        }
        let mut same_size = self.disk.files_of_size(dest, f.size);
        same_size.extend(self.placed.get(&(fold(dest), f.size)).into_iter().flatten().cloned());
        same_size.retain(|p| fold(p) != fold(f.path));
        is_duplicate_in_dir(f.path, f.size, &same_size, self.hasher).ok().flatten()
    }
}

#[cfg(test)]
mod tests {
    use std::io;

    use super::*;
    use crate::paths::PathSpec;
    use crate::rules::{decision, FileFacts};
    use crate::{NoProbe, Subject};

    #[derive(Default)]
    struct Fake {
        /// (folder, name, content)
        files: Vec<(&'static str, &'static str, &'static str)>,
        missing: &'static str,
        no_bin: bool,
        copied: bool,
    }

    impl Disk for Fake {
        fn names(&self, dir: &Path) -> Vec<String> {
            self.files.iter().filter(|f| fold(Path::new(f.0)) == fold(dir)).map(|f| f.1.to_string()).collect()
        }
        fn files_of_size(&self, dir: &Path, size: u64) -> Vec<PathBuf> {
            let here = self.files.iter().filter(|f| fold(Path::new(f.0)) == fold(dir) && f.2.len() as u64 == size);
            here.map(|f| PathBuf::from(format!("{}\\{}", f.0, f.1))).collect()
        }
        fn drive_missing(&self, dir: &Path) -> bool {
            !self.missing.is_empty() && dir.to_string_lossy().starts_with(self.missing)
        }
        fn can_recycle(&self, _: &Path, _: u64) -> bool {
            !self.no_bin
        }
        fn copied(&self, _: &Path, _: &Path) -> bool {
            self.copied
        }
        /// `C:\link` leads to `C:\dl`.
        fn folder_key(&self, dir: &Path) -> Option<FolderKey> {
            [(r"c:\dl", 7), (r"c:\link", 7), (r"d:\docs", 8)].iter().find(|(d, _)| *d == fold(dir)).map(|(_, k)| (1, *k))
        }
    }

    impl Hasher for Fake {
        fn partial(&self, path: &Path) -> io::Result<[u8; 32]> {
            self.full(path)
        }
        fn full(&self, path: &Path) -> io::Result<[u8; 32]> {
            let hit = self.files.iter().find(|f| fold(Path::new(&format!("{}\\{}", f.0, f.1))) == fold(path));
            let text = hit.ok_or(io::ErrorKind::NotFound)?.2;
            Ok(*blake3::hash(text.as_bytes()).as_bytes())
        }
    }

    const AUTO: Route = Route::Act(Mode::Automatic);

    fn rule(dest: &str) -> Rule {
        Rule { id: 4, exts: vec!["pdf".into()], dest: Some(PathSpec::Absolute(dest.into())), ..Rule::default() }
    }

    fn run(disk: &Fake, settings: &Settings, r: &Rule, route: Route, names: &[&str]) -> Vec<Planned> {
        let mut p = Planner::new(settings, disk, disk);
        let one = |name: &&str| {
            let path = PathBuf::from(format!(r"C:\dl\{name}"));
            let size = disk.files.iter().find(|f| f.0 == r"C:\dl" && f.1 == *name).map_or(1, |f| f.2.len() as u64);
            let s = Subject::plain(FileFacts { name, size, modified: 0 }, &NoProbe);
            let d = decision(r, &s);
            let dest = d.as_ref().map(|d| PathBuf::from(d.dest.to_string()));
            let f = Incoming { path: &path, size, route, backlog: route == Route::Review };
            p.plan(&f, Some(r), d.as_ref().zip(dest.as_deref()))
        };
        names.iter().map(one).collect()
    }

    fn steps(p: &[Planned]) -> Vec<Step> {
        p.iter().map(|p| p.step).collect()
    }

    #[test]
    fn names_never_clash() {
        let disk = Fake {
            files: vec![(r"D:\Docs", "A.pdf", "old"), (r"C:\dl", "a.pdf", "one"), (r"C:\dl", "b.pdf", "two")],
            ..Fake::default()
        };
        let set = Settings::default();
        let r = Rule { rename: Some("a".into()), ..rule(r"D:\Docs\") };
        let p = run(&disk, &set, &r, AUTO, &["a.pdf", "b.pdf"]);
        assert_eq!(steps(&p), [Step::Move, Step::Move]);
        assert_eq!(p[0].to, Some(PathBuf::from(r"D:\Docs\").join("a (2).pdf")));
        assert_eq!(p[1].to, Some(PathBuf::from(r"D:\Docs\").join("a (3).pdf")), "the file before it counts");
        assert_eq!(p[0].rule, Some(4));

        let skip = Rule { conflict: Conflict::Skip, ..r };
        let p = run(&disk, &set, &skip, AUTO, &["a.pdf"]);
        assert_eq!((p[0].step, p[0].why.clone()), (Step::Stay, Some(Stay::NameTaken.message())));
    }

    #[test]
    fn a_link_to_the_own_folder_is_no_destination() {
        let disk = Fake::default();
        let r = Rule { rename: Some("1 {name}".into()), ..rule(r"C:\link") };
        let p = run(&disk, &Settings::default(), &r, AUTO, &["a.pdf"]);
        assert_eq!((p[0].step, p[0].why.clone()), (Step::Stay, Some(Stay::InPlace.message())));
        assert_eq!(steps(&run(&disk, &Settings::default(), &rule(r"D:\Docs"), AUTO, &["a.pdf"])), [Step::Move]);

        let same = |a: &str, b: &str, keys: [Option<FolderKey>; 2]| {
            let mut keys = keys.into_iter();
            same_folder(Path::new(a), Path::new(b), |_| keys.next().unwrap())
        };
        assert!(same(r"C:\dl", r"c:\DL\", [None, None]));
        assert!(same(r"C:\dl", r"C:\link", [Some((1, 7)), Some((1, 7))]));
        assert!(!same(r"C:\dl", r"C:\link", [Some((1, 7)), Some((2, 7))]));
        assert!(!same(r"C:\dl", r"C:\link", [None, None]), "not known: two folders");
        assert!(!same(r"N:\a", r"N:\b", [Some((1, 0)), Some((1, 0))]), "a drive that does not number its files");
    }

    #[test]
    fn duplicates_on_disk_and_among_the_files() {
        let disk = Fake {
            files: vec![
                (r"D:\Docs", "x.pdf", "same"),
                (r"C:\dl", "a.pdf", "same"),
                (r"C:\dl", "b.pdf", "new!"),
                (r"C:\dl", "c.pdf", "new!"),
            ],
            ..Fake::default()
        };
        let set = Settings::default();
        let p = run(&disk, &set, &rule(r"D:\Docs"), AUTO, &["a.pdf", "b.pdf", "c.pdf"]);
        assert_eq!(steps(&p), [Step::RemoveDuplicate, Step::Move, Step::RemoveDuplicate]);
        assert_eq!(p[0].duplicate_of, Some(r"D:\Docs\x.pdf".into()));
        assert_eq!(p[0].to, None);
        assert_eq!(p[2].duplicate_of, Some(r"C:\dl\b.pdf".into()));

        for set in [
            Settings { check_dest_dupes: false, ..Settings::default() },
            Settings { dup_action: DupAction::KeepBoth, ..Settings::default() },
        ] {
            assert_eq!(steps(&run(&disk, &set, &rule(r"D:\Docs"), AUTO, &["a.pdf"])), [Step::Move]);
        }
    }

    #[test]
    fn copies_never_remove_the_original() {
        let disk = Fake { files: vec![(r"D:\Docs", "x.pdf", "same"), (r"C:\dl", "a.pdf", "same")], ..Fake::default() };
        let copy = Rule { action: RuleAction::Copy, ..rule(r"D:\Docs") };
        for remove in [RemoveMode::RecycleBin, RemoveMode::Permanent] {
            let set = Settings { remove, ..Settings::default() };
            for route in [AUTO, Route::Act(Mode::Manual), Route::Review] {
                let p = run(&disk, &set, &copy, route, &["a.pdf"]);
                assert_eq!((p[0].step, p[0].why.clone()), (Step::Stay, Some(Stay::Copied.message())));
            }
        }
        assert_eq!(steps(&run(&disk, &Settings::default(), &copy, AUTO, &["new.pdf"])), [Step::Copy]);
        let again = Fake { copied: true, ..Fake::default() };
        assert_eq!(steps(&run(&again, &Settings::default(), &copy, AUTO, &["new.pdf"])), [Step::Stay]);
    }

    #[test]
    fn staying_put() {
        let set = Settings::default();
        let gone = Fake { missing: "D:", ..Fake::default() };
        let why = |p: Vec<Planned>| p[0].why.clone().unwrap();
        assert_eq!(why(run(&gone, &set, &rule(r"D:\Docs"), AUTO, &["a.pdf"])), Stay::DriveMissing.message());
        let disk = Fake::default();
        assert_eq!(why(run(&disk, &set, &rule(r"c:\DL\"), AUTO, &["a.pdf"])), Stay::InPlace.message());
        assert_eq!(why(run(&disk, &set, &Rule { dest: None, ..rule("x") }, AUTO, &["a.pdf"])), Stay::Rule.message());
        let f = Incoming { path: Path::new("a"), size: 1, route: AUTO, backlog: false };
        assert_eq!(Planner::new(&set, &disk, &disk).plan(&f, None, None).why, Some(Stay::NoRule.message()));
    }

    #[test]
    fn who_decides() {
        let ask = Settings { dup_action: DupAction::Ask, ..Settings::default() };
        let permanent = Settings { remove: RemoveMode::Permanent, ..Settings::default() };
        let plain = Settings::default();
        let s = |route, backlog, duplicate, journal_ok, bin: &'static dyn Fn() -> bool| Situation {
            route,
            backlog,
            action: RuleAction::Move,
            duplicate,
            journal_ok,
            can_recycle: bin,
        };
        let (yes, no): (&'static dyn Fn() -> bool, &'static dyn Fn() -> bool) = (&|| true, &|| false);
        assert_eq!(verdict(&s(AUTO, false, false, false, no), &permanent), Verdict::Act);
        assert_eq!(verdict(&s(AUTO, false, true, true, yes), &plain), Verdict::Remove);
        assert_eq!(verdict(&s(AUTO, false, true, true, yes), &ask), Verdict::Review(Why::Ask));
        assert_eq!(verdict(&s(AUTO, false, true, true, yes), &permanent), Verdict::Review(Why::Permanent));
        assert_eq!(verdict(&s(AUTO, false, true, false, yes), &plain), Verdict::Review(Why::NoJournal));
        assert_eq!(verdict(&s(AUTO, false, true, true, no), &plain), Verdict::Review(Why::NoRecycleBin));
        assert_eq!(verdict(&s(Route::Act(Mode::Manual), false, false, true, yes), &plain), Verdict::Review(Why::Manual));
        assert_eq!(verdict(&s(Route::Review, true, false, true, yes), &plain), Verdict::Review(Why::Backlog));
        assert_eq!(verdict(&s(Route::Review, false, false, true, yes), &plain), Verdict::Review(Why::KeyFile));
    }

    #[test]
    fn review_shows_where_it_would_go() {
        let disk = Fake::default();
        let p = run(&disk, &Settings::default(), &rule(r"D:\Docs"), Route::Review, &["a.pdf"]);
        assert_eq!((p[0].step, p[0].why.clone()), (Step::Review, Why::Backlog.message()));
        assert_eq!(p[0].to, Some(PathBuf::from(r"D:\Docs").join("a.pdf")));
    }
}
