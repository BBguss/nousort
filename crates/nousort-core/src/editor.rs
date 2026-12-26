//! What the rule editor asks while a rule is being edited: is it right as it
//! stands, which rule would take a file of this name, and what would the rule
//! do with the files that are there now. Nothing here touches a file.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::Value;

use crate::facts::{Probe, Subject};
use crate::paths::{KnownFolder, PathSpec, PathSpecError};
use crate::plan::{Incoming, Planner, Stay, Step};
use crate::rules::{check_rules, decision, AgeCond, FileFacts, Rule, RuleProblem, SizeCond};

// ---------------------------------------------------------------- is it right

/// What is wrong with a rule, and in which field of the editor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DraftProblem {
    /// See [`RuleProblem::field`].
    pub field: &'static str,
    pub message: String,
}

impl From<RuleProblem> for DraftProblem {
    fn from(p: RuleProblem) -> Self {
        DraftProblem { field: p.field(), message: p.message() }
    }
}

/// The rule the editor holds, if it may be saved over the `saved` ones.
pub fn check_draft(draft: &Value, saved: &[Rule]) -> Result<Rule, DraftProblem> {
    // Told apart from other unreadable drafts: the user typed this one.
    if let Some(Err(PathSpecError::UnknownPlaceholder(name))) = draft["dest"].as_str().map(str::parse::<PathSpec>) {
        return Err(RuleProblem::UnknownToken(format!("{{{name}}}")).into());
    }
    let rule: Rule =
        serde_json::from_value(draft.clone()).map_err(|e| DraftProblem { field: "", message: e.to_string() })?;
    match check_rules(std::slice::from_ref(&rule), saved) {
        Ok(()) => Ok(rule),
        Err((_, p)) => Err(p.into()),
    }
}

// ---------------------------------------------------------------- a name to try

/// Which rule takes a file of some name, as far as the name tells.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct NameTest {
    /// Rules before the hit whose name and type fit, but which ask for more
    /// ("size", "age", "source", "folder"): position from 1, and what.
    pub maybe: Vec<(usize, Vec<&'static str>)>,
    pub hit: Option<NameHit>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NameHit {
    /// From 1.
    pub position: usize,
    /// `None`: the rule leaves the file in place.
    pub dest: Option<PathSpec>,
    /// The new name, if the rule gives it one.
    pub name: Option<String>,
}

pub fn test_name(rules: &[Rule], name: &str, now: i64, probe: &dyn Probe) -> NameTest {
    let s = Subject::plain(FileFacts { name, size: 0, modified: now }, probe);
    let mut out = NameTest::default();
    for (i, r) in rules.iter().enumerate().filter(|(_, r)| r.enabled) {
        let more: Vec<&str> = [
            (r.size != SizeCond::Any, "size"),
            (r.has_age_condition(), "age"),
            (!r.sources.is_empty(), "source"),
            (!r.folders.is_empty(), "folder"),
        ]
        .into_iter()
        .filter_map(|(set, what)| set.then_some(what))
        .collect();
        let by_name = Rule {
            size: SizeCond::Any,
            created: AgeCond::Any,
            modified: AgeCond::Any,
            sources: Vec::new(),
            folders: Vec::new(),
            ..r.clone()
        };
        if !by_name.matches_subject(&s) {
            continue;
        }
        if !more.is_empty() {
            out.maybe.push((i + 1, more));
            continue;
        }
        let d = decision(r, &s);
        let (dest, name) = d.map_or((None, None), |d| (Some(d.dest), d.name));
        out.hit = Some(NameHit { position: i + 1, dest, name });
        break;
    }
    out
}

// ---------------------------------------------------------------- what it would do

/// Files listed by name; the others are only counted.
pub const MAX_ROWS: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Row {
    pub path: PathBuf,
    pub size: u64,
    pub step: Step,
    /// The name it would get, when that is another one.
    pub name: Option<String>,
    pub why: Option<String>,
}

/// The files that would go to (or stay in) one folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Group {
    pub dir: PathBuf,
    pub count: usize,
    pub rows: Vec<Row>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct DryRun {
    /// Files the rule would act on (or leave in place, if that is its action).
    pub total: usize,
    pub groups: Vec<Group>,
    /// How many of them would wait in Review first.
    pub review: usize,
    /// How many of them are already in the destination: to the Recycle Bin.
    pub duplicates: usize,
    /// Files that fit and still stay where they are: why, and how many.
    pub staying: Vec<(String, usize)>,
    /// Files that fit, but a rule above takes them.
    pub taken: usize,
    /// The positions of those rules, from 1.
    pub taken_by: BTreeSet<usize>,
    /// Files that fit in everything but are not old enough yet.
    pub young: usize,
    /// How many of the files get another name, because theirs is taken.
    pub renamed: usize,
    /// There were too many files to look at all of them.
    pub partial: bool,
    /// Files in `groups` listed by name.
    #[serde(skip)]
    listed: usize,
}

/// The rule being edited, tried on file after file. It stands in the list
/// where it would be saved, so the rules above it still come first.
pub struct Trial<'a> {
    rules: &'a [Rule],
    index: usize,
    /// The rule without its "older than", to find the files that fit later.
    later: Option<Rule>,
    planner: Planner<'a>,
    known: &'a dyn Fn(KnownFolder) -> PathBuf,
    out: DryRun,
}

fn without_minimum_age(r: &Rule) -> Option<Rule> {
    let relax = |a: AgeCond| if matches!(a, AgeCond::OlderThan(_)) { AgeCond::Any } else { a };
    let later = Rule { created: relax(r.created), modified: relax(r.modified), ..r.clone() };
    (later != *r).then_some(later)
}

/// The folder and the name of a path written with either separator.
fn split(p: &Path) -> (String, String) {
    let t = p.to_string_lossy();
    match t.rsplit_once(['\\', '/']) {
        Some((dir, name)) => (dir.to_string(), name.to_string()),
        None => (String::new(), t.into_owned()),
    }
}

impl<'a> Trial<'a> {
    /// Try the rule at `index` of `rules`; it may be switched off. `None`
    /// when there is no such rule.
    pub fn new(
        rules: &'a [Rule],
        index: usize,
        planner: Planner<'a>,
        known: &'a dyn Fn(KnownFolder) -> PathBuf,
    ) -> Option<Trial<'a>> {
        let later = without_minimum_age(rules.get(index)?);
        Some(Trial { rules, index, later, planner, known, out: DryRun::default() })
    }

    /// Look at one file. `kept`: the user put or left it where it is.
    pub fn look(&mut self, s: &Subject, f: &Incoming, kept: bool) {
        let rule = &self.rules[self.index];
        let fits = rule.matches_subject(s);
        if !fits && !self.later.as_ref().is_some_and(|r| r.matches_subject(s)) {
            return;
        }
        if let Some(above) = self.rules[..self.index].iter().position(|r| r.enabled && r.matches_subject(s)) {
            if fits {
                self.out.taken += 1;
                self.out.taken_by.insert(above + 1);
            }
            return;
        }
        if !fits {
            self.out.young += 1;
            return;
        }
        self.out.act(rule, s, f, kept, &mut self.planner, self.known, MAX_ROWS);
    }

    /// `partial`: not every file was looked at.
    pub fn finish(self, partial: bool) -> DryRun {
        DryRun { partial, ..self.out }
    }
}

impl DryRun {
    /// Add what `rule` does with a file it takes.
    #[allow(clippy::too_many_arguments)]
    fn act(
        &mut self,
        rule: &Rule,
        s: &Subject,
        f: &Incoming,
        kept: bool,
        planner: &mut Planner,
        known: &dyn Fn(KnownFolder) -> PathBuf,
        max_rows: usize,
    ) {
        let decision = decision(rule, s);
        let dest = decision.as_ref().map(|d| d.dest.resolve(known));
        let p = if kept && dest.is_some() {
            Planner::stay(f, Some(rule.id), Stay::Kept)
        } else {
            planner.plan(f, Some(rule), decision.as_ref().zip(dest.as_deref()))
        };
        let (home, name) = split(&p.path);
        match (p.step, &dest) {
            (Step::Stay, Some(_)) => {
                let why = p.why.unwrap_or_default();
                match self.staying.iter_mut().find(|(w, _)| *w == why) {
                    Some((_, n)) => *n += 1,
                    None => self.staying.push((why, 1)),
                }
                return;
            }
            (Step::Review, _) => self.review += 1,
            (Step::RemoveDuplicate, _) => self.duplicates += 1,
            _ => {}
        }
        let new_name = p.to.as_deref().map(|to| split(to).1);
        let wanted = decision.and_then(|d| d.name).unwrap_or_else(|| name.clone());
        self.renamed += usize::from(new_name.as_ref().is_some_and(|n| *n != wanted));
        // "A rule leaves it in place" is what the user is reading already.
        let why = p.why.filter(|_| dest.is_some());
        let row = Row { path: p.path, size: p.size, step: p.step, name: new_name.filter(|n| *n != name), why };
        self.add(dest.unwrap_or_else(|| home.into()), row, max_rows);
    }

    fn add(&mut self, dir: PathBuf, row: Row, max_rows: usize) {
        self.total += 1;
        let at = self.groups.iter().position(|g| g.dir == dir).unwrap_or_else(|| {
            self.groups.push(Group { dir, count: 0, rows: Vec::new() });
            self.groups.len() - 1
        });
        let g = &mut self.groups[at];
        g.count += 1;
        if self.listed < max_rows {
            self.listed += 1;
            g.rows.push(row);
        }
    }
}

// ---------------------------------------------------------------- what all rules would do

/// Files listed by name for each rule when all rules are tried.
pub const MAX_ROWS_EACH: usize = 50;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Overview {
    /// One for each rule, in the order of the list. For a rule that is
    /// switched off it is empty.
    pub rules: Vec<DryRun>,
    /// Files no rule takes, by the folder they are in.
    pub unmatched: DryRun,
    /// Files looked at.
    pub files: usize,
    /// There were too many files to look at all of them.
    pub partial: bool,
}

/// All rules together, tried on file after file: the first one that fits takes
/// the file.
pub struct Survey<'a> {
    rules: &'a [Rule],
    planner: Planner<'a>,
    known: &'a dyn Fn(KnownFolder) -> PathBuf,
    out: Overview,
}

impl<'a> Survey<'a> {
    pub fn new(rules: &'a [Rule], planner: Planner<'a>, known: &'a dyn Fn(KnownFolder) -> PathBuf) -> Survey<'a> {
        let out = Overview { rules: vec![DryRun::default(); rules.len()], ..Overview::default() };
        Survey { rules, planner, known, out }
    }

    /// Look at one file. `kept`: the user put or left it where it is.
    pub fn look(&mut self, s: &Subject, f: &Incoming, kept: bool) {
        self.out.files += 1;
        let mut fits = self.rules.iter().enumerate().filter(|(_, r)| r.enabled && r.matches_subject(s));
        let Some((first, rule)) = fits.next() else {
            let row = Row { path: f.path.to_path_buf(), size: f.size, step: Step::Stay, name: None, why: None };
            self.out.unmatched.add(split(f.path).0.into(), row, MAX_ROWS_EACH);
            return;
        };
        for (below, _) in fits {
            self.out.rules[below].taken += 1;
            self.out.rules[below].taken_by.insert(first + 1);
        }
        self.out.rules[first].act(rule, s, f, kept, &mut self.planner, self.known, MAX_ROWS_EACH);
    }

    /// `partial`: not every file was looked at.
    pub fn finish(self, partial: bool) -> Overview {
        Overview { partial, ..self.out }
    }
}

#[cfg(test)]
mod tests {
    use std::io;

    use super::*;
    use crate::config::Settings;
    use crate::dupes::Hasher;
    use crate::plan::Disk;
    use crate::rules::Conflict;
    use crate::stability::Route;
    use crate::{Category, Mode, NoProbe};

    const DAY: i64 = 86_400;
    const NOW: i64 = 1_794_735_072;

    /// `D:\Pdf` holds `a.pdf` with 7 bytes, the same as every other file of 7 bytes.
    struct Fake;

    impl Disk for Fake {
        fn names(&self, dir: &Path) -> Vec<String> {
            if dir == Path::new(r"D:\Pdf") { vec!["a.pdf".into()] } else { Vec::new() }
        }
        fn files_of_size(&self, dir: &Path, size: u64) -> Vec<PathBuf> {
            if dir == Path::new(r"D:\Pdf") && size == 7 { vec![r"D:\Pdf\a.pdf".into()] } else { Vec::new() }
        }
        fn drive_missing(&self, dir: &Path) -> bool {
            dir.starts_with(r"X:\") || dir.to_string_lossy().starts_with("X:")
        }
        fn can_recycle(&self, _: &Path, _: u64) -> bool {
            true
        }
    }

    impl Hasher for Fake {
        fn partial(&self, _: &Path) -> io::Result<[u8; 32]> {
            Ok([1; 32])
        }
        fn full(&self, _: &Path) -> io::Result<[u8; 32]> {
            Ok([1; 32])
        }
    }

    fn known(_: KnownFolder) -> PathBuf {
        PathBuf::from("unused")
    }

    /// (name, size, days since the last change, route, left there by the user)
    type File = (&'static str, u64, i64, Route, bool);

    const AUTO: Route = Route::Act(Mode::Automatic);

    fn each(files: &[File], look: &mut dyn FnMut(&Subject, &Incoming, bool)) {
        for &(name, size, age, route, kept) in files {
            let path = PathBuf::from(format!(r"C:\In\{name}"));
            let file = FileFacts { name, size, modified: NOW - age * DAY };
            let s = Subject { created: Some(file.modified), now: NOW, ..Subject::plain(file, &NoProbe) };
            look(&s, &Incoming { path: &path, size, route, backlog: false }, kept);
        }
    }

    fn run(rules: &[Rule], index: usize, files: &[File]) -> DryRun {
        let settings = Settings::default();
        let mut t = Trial::new(rules, index, Planner::new(&settings, &Fake, &Fake), &known).unwrap();
        each(files, &mut |s, f, kept| t.look(s, f, kept));
        t.finish(false)
    }

    fn all(rules: &[Rule], files: &[File]) -> Overview {
        let settings = Settings::default();
        let mut t = Survey::new(rules, Planner::new(&settings, &Fake, &Fake), &known);
        each(files, &mut |s, f, kept| t.look(s, f, kept));
        t.finish(false)
    }

    fn pdf(id: u32, dest: &str) -> Rule {
        Rule { id, category: Some(Category::Pdf), dest: Some(PathSpec::Absolute(dest.into())), ..Rule::default() }
    }

    #[test]
    fn counts_what_would_move_and_why_others_stay() {
        let files = [
            ("a.pdf", 5, 1, AUTO, false),
            ("b.pdf", 7, 1, AUTO, false),
            ("c.pdf", 9, 1, Route::Act(Mode::Manual), false),
            ("d.pdf", 9, 1, AUTO, true),
            ("e.txt", 9, 1, AUTO, false),
        ];
        let d = run(&[pdf(1, r"D:\Pdf")], 0, &files);
        assert_eq!((d.total, d.duplicates, d.review), (3, 1, 1));
        assert_eq!(d.staying, [(Stay::Kept.message(), 1)]);
        assert_eq!(d.groups.len(), 1);
        let g = &d.groups[0];
        assert_eq!((g.dir.as_path(), g.count), (Path::new(r"D:\Pdf"), 3));
        let steps: Vec<_> = g.rows.iter().map(|r| (r.step, r.name.as_deref())).collect();
        // The name is taken there, so the file gets another one.
        assert_eq!(steps, [(Step::Move, Some("a (2).pdf")), (Step::RemoveDuplicate, None), (Step::Review, None)]);
    }

    #[test]
    fn rules_above_come_first_unless_they_are_off() {
        let word = Rule { name_glob: Some("bill*".into()), ..pdf(1, r"D:\Bills") };
        let files = [("bill.pdf", 5, 1, AUTO, false), ("x.pdf", 5, 1, AUTO, false)];
        let d = run(&[word.clone(), pdf(2, r"D:\Pdf")], 1, &files);
        assert_eq!((d.total, d.taken, d.taken_by.into_iter().collect::<Vec<_>>()), (1, 1, vec![1]));
        let off = Rule { enabled: false, ..word };
        assert_eq!(run(&[off, pdf(2, r"D:\Pdf")], 1, &files).total, 2);
        // The rule being edited is tried even while it is switched off.
        assert_eq!(run(&[Rule { enabled: false, ..pdf(2, r"D:\Pdf") }], 0, &files).total, 2);
    }

    #[test]
    fn files_that_are_too_new_are_counted_apart() {
        let old = Rule { modified: AgeCond::OlderThan(30), ..pdf(1, r"D:\Old") };
        let files = [("a.pdf", 5, 40, AUTO, false), ("b.pdf", 5, 2, AUTO, false), ("c.txt", 5, 2, AUTO, false)];
        let d = run(std::slice::from_ref(&old), 0, &files);
        assert_eq!((d.total, d.young), (1, 1));
        // Not when a rule above takes the file anyway.
        assert_eq!(run(&[pdf(2, r"D:\Pdf"), old], 1, &files).young, 0);
        let new = Rule { modified: AgeCond::NewerThan(30), ..pdf(1, r"D:\New") };
        assert_eq!(run(&[new], 0, &files).young, 0);
    }

    #[test]
    fn leave_in_place_lists_the_files_by_their_folder() {
        let leave = Rule { dest: None, ..pdf(1, "") };
        let d = run(&[leave], 0, &[("a.pdf", 5, 1, AUTO, false), ("b.pdf", 5, 1, AUTO, true)]);
        assert_eq!((d.total, d.staying.len()), (2, 0));
        assert_eq!(d.groups[0].dir, Path::new(r"C:\In"));
        assert!(d.groups[0].rows.iter().all(|r| r.step == Step::Stay && r.why.is_none()));
    }

    #[test]
    fn a_missing_drive_and_a_taken_name_leave_the_file() {
        let d = run(&[pdf(1, r"X:\Pdf")], 0, &[("a.pdf", 5, 1, AUTO, false)]);
        assert_eq!((d.total, d.staying), (0, vec![(Stay::DriveMissing.message(), 1)]));
        let skip = Rule { conflict: Conflict::Skip, ..pdf(1, r"D:\Pdf") };
        let d = run(&[skip], 0, &[("a.pdf", 5, 1, AUTO, false)]);
        assert_eq!((d.total, d.staying), (0, vec![(Stay::NameTaken.message(), 1)]));
    }

    #[test]
    fn long_lists_are_counted_but_not_listed() {
        let names: Vec<String> = (0..MAX_ROWS + 5).map(|i| format!("f{i}.pdf")).collect();
        let files: Vec<File> = names.iter().map(|n| (&*Box::leak(n.clone().into_boxed_str()), 5, 1, AUTO, false)).collect();
        let d = run(&[pdf(1, r"D:\Other")], 0, &files);
        assert_eq!((d.total, d.groups[0].count, d.groups[0].rows.len()), (MAX_ROWS + 5, MAX_ROWS + 5, MAX_ROWS));
    }

    #[test]
    fn all_rules_together_share_the_files_out() {
        let bill = Rule { name_glob: Some("bill*".into()), ..pdf(1, r"D:\Bills") };
        let off = Rule { enabled: false, ..pdf(2, r"D:\Off") };
        let keep = Rule { dest: None, category: None, exts: vec!["txt".into()], ..pdf(4, "") };
        let files = [
            ("bill.pdf", 5, 1, AUTO, false),
            ("a.pdf", 5, 1, AUTO, false),
            ("b.pdf", 7, 1, AUTO, false),
            ("c.pdf", 9, 1, Route::Review, false),
            ("d.pdf", 9, 1, AUTO, true),
            ("e.txt", 9, 1, AUTO, false),
            ("f.bin", 9, 1, AUTO, false),
        ];
        let o = all(&[bill, off, pdf(3, r"D:\Pdf"), keep], &files);
        assert_eq!((o.files, o.rules.len(), o.partial), (7, 4, false));
        assert_eq!((o.rules[0].total, o.rules[0].renamed), (1, 0));
        assert_eq!(o.rules[1], DryRun::default(), "a rule that is off takes nothing and is not in the way");
        let r = &o.rules[2];
        // a.pdf is there already with other content, b.pdf with the same.
        assert_eq!((r.total, r.renamed, r.duplicates, r.review), (3, 1, 1, 1));
        assert_eq!(r.staying, [(Stay::Kept.message(), 1)]);
        assert_eq!((r.taken, r.taken_by.iter().copied().collect::<Vec<_>>()), (1, vec![1]), "bill.pdf fits here too");
        assert_eq!((o.rules[3].total, o.rules[3].groups[0].dir.as_path()), (1, Path::new(r"C:\In")));
        assert_eq!((o.unmatched.total, o.unmatched.groups[0].rows[0].path.as_path()), (1, Path::new(r"C:\In\f.bin")));
    }

    #[test]
    fn all_rules_see_the_names_the_rules_before_them_took() {
        let to = |id, glob: &str| Rule { name_glob: Some(glob.into()), rename: Some("same".into()), ..pdf(id, r"D:\New") };
        let o = all(&[to(1, "x*"), to(2, "y*")], &[("x.pdf", 5, 1, AUTO, false), ("y.pdf", 6, 1, AUTO, false)]);
        let name = |i: usize| o.rules[i].groups[0].rows[0].name.clone().unwrap();
        assert_eq!((name(0), o.rules[0].renamed), ("same.pdf".to_string(), 0));
        assert_eq!((name(1), o.rules[1].renamed), ("same (2).pdf".to_string(), 1));
    }

    #[test]
    fn long_lists_of_all_rules_are_cut_for_each_rule() {
        let names: Vec<String> = (0..MAX_ROWS_EACH + 5).map(|i| format!("f{i}")).collect();
        let leak = |ext: &str| names.iter().map(|n| &*Box::leak(format!("{n}.{ext}").into_boxed_str())).collect::<Vec<_>>();
        let files: Vec<File> = leak("pdf").into_iter().chain(leak("bin")).map(|n| (n, 5, 1, AUTO, false)).collect();
        let o = all(&[pdf(1, r"D:\Other")], &files);
        let rows = |d: &DryRun| d.groups.iter().map(|g| g.rows.len()).sum::<usize>();
        assert_eq!((o.rules[0].total, rows(&o.rules[0])), (MAX_ROWS_EACH + 5, MAX_ROWS_EACH));
        assert_eq!((o.unmatched.total, rows(&o.unmatched)), (MAX_ROWS_EACH + 5, MAX_ROWS_EACH));
    }

    #[test]
    fn drafts_are_checked_like_a_save() {
        let check = |draft: Value| check_draft(&draft, &[]).map_err(|p| p.field);
        let ok = serde_json::json!({ "category": "pdf", "dest": "{Documents}\\Bills\\{yyyy}" });
        assert_eq!(check(ok).unwrap().dest.unwrap().to_string(), r"{Documents}\Bills\{yyyy}");
        for (draft, field) in [
            (serde_json::json!({ "category": "pdf", "dest": "{Dokuments}\\Bills" }), "dest"),
            (serde_json::json!({ "category": "pdf", "dest": "D:\\x\\{year}" }), "dest"),
            (serde_json::json!({ "category": "pdf", "dest": "D:\\x", "rename": "a/b" }), "rename"),
            (serde_json::json!({ "category": "pdf", "dest": "D:\\x", "size": { "greater_than": 0 } }), "size"),
            (serde_json::json!({ "category": "pdf", "dest": "D:\\x", "modified": { "older_than": 0 } }), "age"),
            (serde_json::json!({ "dest": "D:\\x", "name_regex": "(" }), "regex"),
            (serde_json::json!({ "dest": "D:\\x", "sources": ["not a site"] }), "source"),
            (serde_json::json!({ "dest": "D:\\x" }), "cond"),
            (serde_json::json!({ "dest": 5 }), ""),
        ] {
            assert_eq!(check(draft.clone()).unwrap_err(), field, "{draft}");
        }
        // The "anything else" rule at the end may stay without conditions.
        let last = Rule { id: 11, ..Rule::default() };
        assert!(check_draft(&serde_json::to_value(&last).unwrap(), &[last]).is_ok());
    }

    #[test]
    fn a_name_alone_tells_only_so_much() {
        let big = Rule { size: SizeCond::LessThan(10), sources: vec!["example.com".into()], ..pdf(1, r"D:\Big") };
        let off = Rule { enabled: false, ..pdf(2, r"D:\Off") };
        let named = Rule { rename: Some("x {name}".into()), ..pdf(3, r"D:\{yyyy}") };
        let t = test_name(&[big.clone(), off, named], "a.pdf", NOW, &NoProbe);
        assert_eq!(t.maybe, [(1, vec!["size", "source"])]);
        let hit = t.hit.unwrap();
        assert_eq!((hit.position, hit.name.as_deref()), (3, Some("x a.pdf")));
        assert_eq!(hit.dest, Some(PathSpec::Absolute(r"D:\2026".into())));
        let t = test_name(&[big, Rule::default()], "a.txt", NOW, &NoProbe);
        assert_eq!((t.maybe.len(), t.hit), (0, Some(NameHit { position: 2, dest: None, name: None })));
        assert_eq!(test_name(&[pdf(1, "D:\\x")], "a.txt", NOW, &NoProbe), NameTest::default());
    }

    #[test]
    fn no_such_rule() {
        let settings = Settings::default();
        assert!(Trial::new(&[], 0, Planner::new(&settings, &Fake, &Fake), &known).is_none());
    }
}
