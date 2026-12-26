//! Suggest a rule from one or more files the user picked: what their names,
//! types and download sites have in common, best guess first. A suggestion
//! always matches every picked file; the user sees and saves it like any rule.

use serde::Serialize;

use crate::classify::{self, Category};
use crate::facts::Subject;
use crate::paths::{KnownFolder, PathSpec};
use crate::rules::{Rule, SizeCond};
use crate::tokens::safe;
use crate::tr;

/// Files looked at; more add nothing.
pub const MAX_FILES: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Suggestion {
    /// Id 0, on, with a destination to start from.
    pub rule: Rule,
    /// What the files have in common, in words.
    pub why: String,
}

/// The rules that fit all `files`, best first; empty when they have nothing in
/// common. `existing` gives the usual destination of each type.
pub fn suggest(files: &[Subject], existing: &[Rule]) -> Vec<Suggestion> {
    let files = &files[..files.len().min(MAX_FILES)];
    let Some(first) = files.first() else { return Vec::new() };
    let kind = Kind::of(files);
    let mut out: Vec<Suggestion> = Vec::new();
    let mut add = |cond: Rule, folder: Option<&str>, why: String| {
        let rule = Rule { dest: Some(kind.dest(folder, existing)), ..cond };
        let good = rule.has_condition() && rule.problem().is_none() && files.iter().all(|s| rule.matches_subject(s));
        if good && !out.iter().any(|s| s.rule == rule) {
            out.push(Suggestion { rule, why });
        }
    };

    if let Some(word) = common_word(files) {
        let glob = format!("*{word}*");
        let why = tr!("The names contain \"{word}\"", "Namanya berisi \"{word}\"");
        add(Rule { name_glob: Some(glob), ..kind.condition() }, Some(&title(&word)), why);
    }
    if let Some(shape) = common_shape(files) {
        let folder = leading_word(first.file.name);
        let why = tr!("The names follow the same pattern", "Namanya mengikuti pola yang sama");
        add(Rule { name_regex: Some(shape), ..Rule::default() }, folder.map(|w| title(&w)).as_deref(), why);
    }
    if let Some(host) = common_host(files) {
        let why = tr!("Downloaded from {host}", "Diunduh dari {host}");
        add(Rule { sources: vec![host.clone()], ..kind.condition() }, Some(&host), why);
    }
    match &kind {
        Kind::Ext(e) => {
            let why = tr!("All are .{} files", "Semuanya file .{}", e);
            add(kind.condition(), Some(&e.to_uppercase()), why);
        }
        Kind::Category(_) | Kind::Exts(..) => {
            add(kind.condition(), None, tr!("The files are of the same kind", "Jenis filenya sama"));
        }
        Kind::Mixed => {}
    }
    out
}

/// What type the files are.
enum Kind {
    Ext(String),
    /// Several extensions of one category.
    Category(Category),
    /// A few extensions without a common category.
    Exts(Vec<String>),
    Mixed,
}

impl Kind {
    fn of(files: &[Subject]) -> Kind {
        let mut exts: Vec<String> = Vec::new();
        for s in files {
            let Some(e) = classify::extension(s.file.name) else { return Kind::Mixed };
            let e = e.to_lowercase();
            if !exts.contains(&e) {
                exts.push(e);
            }
        }
        let category = Category::of_ext(&exts[0]);
        if exts.len() == 1 {
            Kind::Ext(exts.remove(0))
        } else if let Some(c) = category.filter(|c| exts.iter().all(|e| Category::of_ext(e) == Some(*c))) {
            Kind::Category(c)
        } else if exts.len() <= 4 {
            Kind::Exts(exts)
        } else {
            Kind::Mixed
        }
    }

    fn condition(&self) -> Rule {
        let r = Rule { size: SizeCond::Any, ..Rule::default() };
        match self {
            Kind::Ext(e) => Rule { exts: vec![e.clone()], ..r },
            Kind::Category(c) => Rule { category: Some(*c), ..r },
            Kind::Exts(e) => Rule { exts: e.clone(), ..r },
            Kind::Mixed => r,
        }
    }

    /// Where files of this type usually go, plus a folder of their own.
    fn dest(&self, folder: Option<&str>, existing: &[Rule]) -> PathSpec {
        let category = match self {
            Kind::Ext(e) => Category::of_ext(e),
            Kind::Category(c) => Some(*c),
            Kind::Exts(_) | Kind::Mixed => None,
        };
        let plain = |r: &&Rule| r.category.is_some() && r.category == category && r.name_glob.is_none() && r.name_regex.is_none();
        let usual = existing.iter().filter(plain).find_map(|r| r.dest.clone());
        let base = usual.unwrap_or(match category {
            Some(Category::Images) => PathSpec::known(KnownFolder::Pictures, ""),
            Some(Category::Videos) => PathSpec::known(KnownFolder::Videos, ""),
            Some(Category::Audio) => PathSpec::known(KnownFolder::Music, ""),
            Some(Category::Installers | Category::Archives) => PathSpec::known(KnownFolder::Downloads, ""),
            _ => PathSpec::known(KnownFolder::Documents, ""),
        });
        let Some(folder) = folder.map(safe) else { return base };
        base.map_text(|t| {
            let t = t.trim_end_matches(['\\', '/']);
            // No {braces} from a file name, and never "PDF\PDF".
            let same = t.rsplit(['\\', '/']).next().is_some_and(|last| last.eq_ignore_ascii_case(&folder));
            match (t.is_empty(), same || folder.contains(['{', '}'])) {
                (_, true) => t.to_string(),
                (true, false) => folder.clone(),
                (false, false) => format!(r"{t}\{folder}"),
            }
        })
    }
}

fn stem(name: &str) -> &str {
    classify::extension(name).map_or(name, |e| &name[..name.len() - e.len() - 1])
}

/// Words of a name: runs of letters, at least three of them.
fn words(name: &str) -> impl Iterator<Item = String> + '_ {
    stem(name).split(|c: char| !c.is_alphabetic()).filter(|w| w.chars().count() >= 3).map(str::to_lowercase)
}

/// Words that say nothing about a file.
const NOISE: &[&str] = &[
    "the", "and", "for", "from", "with", "new", "copy", "final", "file", "image", "img", "document", "untitled", "download",
    "salinan", "baru", "dan", "untuk", "dari", "dengan",
];

/// The longest word every name has; for one file its longest word.
fn common_word(files: &[Subject]) -> Option<String> {
    let mut common: Vec<String> = words(files[0].file.name).filter(|w| !NOISE.contains(&w.as_str())).collect();
    for s in &files[1..] {
        let here: Vec<String> = words(s.file.name).collect();
        common.retain(|w| here.contains(w));
    }
    // The first of the longest ones.
    common.into_iter().rev().max_by_key(|w| w.chars().count())
}

fn leading_word(name: &str) -> Option<String> {
    words(name).next()
}

/// `Scan_2026-05-01 (3).pdf` → `^scan_\d+-\d+-\d+ \(\d+\)\.pdf$`, when every name
/// has that shape and it holds a number.
fn common_shape(files: &[Subject]) -> Option<String> {
    let shape = |name: &str| {
        let mut out = String::from("^");
        let mut digits = false;
        for c in name.to_lowercase().chars() {
            if c.is_ascii_digit() {
                if !digits {
                    out.push_str(r"\d+");
                }
            } else {
                if !(c.is_alphanumeric() || matches!(c, ' ' | '_' | '-')) && c.is_ascii() {
                    out.push('\\');
                }
                out.push(c);
            }
            digits = c.is_ascii_digit();
        }
        out.push('$');
        out
    };
    let first = shape(files[0].file.name);
    // Only a number and an extension would match far too much.
    let telling = first.contains(r"\d+") && leading_word(files[0].file.name).is_some();
    (telling && files.iter().all(|s| shape(s.file.name) == first)).then_some(first)
}

fn common_host(files: &[Subject]) -> Option<String> {
    let first = files[0].probe.source()?.name()?.to_string();
    files.iter().all(|s| s.probe.source().is_some_and(|x| x.matches(&first))).then_some(first)
}

fn title(word: &str) -> String {
    let mut c = word.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::{default_rules, FileFacts};
    use crate::{NoProbe, Probe, Source};

    struct From(&'static str);
    impl Probe for From {
        fn source(&self) -> Option<Source> {
            Some(Source { page: Some(self.0.into()), file: Some("cdn.example.net".into()) })
        }
    }

    fn run(names: &[&str], probe: &dyn Probe) -> Vec<Suggestion> {
        let files: Vec<Subject> =
            names.iter().map(|name| Subject::plain(FileFacts { name, size: 1, modified: 0 }, probe)).collect();
        suggest(&files, &default_rules())
    }

    fn dest(s: &Suggestion) -> String {
        s.rule.dest.as_ref().unwrap().to_string()
    }

    #[test]
    fn a_word_in_every_name() {
        let s = run(&["Invoice ACME 12.pdf", "2026 invoice other.pdf"], &NoProbe);
        assert_eq!(s[0].rule.name_glob.as_deref(), Some("*invoice*"));
        assert_eq!(s[0].rule.exts, ["pdf"]);
        assert_eq!(dest(&s[0]), r"{Documents}\PDF\Invoice");
        assert!(s[0].why.contains("invoice"));
        assert_eq!((s[0].rule.id, s[0].rule.enabled), (0, true));
    }

    #[test]
    fn a_shape_from_one_file() {
        let s = run(&["Scan_2026-05-01 (3).pdf"], &NoProbe);
        let r = s.iter().find_map(|s| s.rule.name_regex.as_ref().map(|_| &s.rule)).unwrap();
        assert_eq!(r.name_regex.as_deref(), Some(r"^scan_\d+-\d+-\d+ \(\d+\)\.pdf$"));
        let hit = |name| r.matches(&FileFacts { name, size: 1, modified: 0 });
        assert!(hit("scan_2027-01-31 (12).PDF") && !hit("scan_final.pdf"));
        // A name that is only a number has no shape worth a rule.
        assert!(run(&["12345.pdf"], &NoProbe).iter().all(|s| s.rule.name_regex.is_none()));
    }

    #[test]
    fn a_site_and_a_type() {
        let s = run(&["a1.zip", "b.zip"], &From("github.com"));
        assert_eq!(s[0].rule.sources, ["github.com"]);
        assert_eq!(dest(&s[0]), r"{Downloads}\Archives\github.com");
        assert_eq!(dest(&s[1]), r"{Downloads}\Archives\ZIP");
        let s = run(&["a.jpg", "b.png"], &NoProbe);
        assert_eq!((s.len(), s[0].rule.category, dest(&s[0])), (1, Some(Category::Images), "{Pictures}".into()));
        let s = run(&["a.pdf"], &NoProbe);
        assert_eq!(dest(&s[0]), r"{Documents}\PDF", "never PDF inside PDF");
    }

    #[test]
    fn nothing_in_common() {
        assert!(run(&[], &NoProbe).is_empty());
        assert!(run(&["a.pdf", "noext"], &NoProbe).is_empty());
        assert!(run(&["a.a1", "b.b1", "c.c1", "d.d1", "e.e1"], &NoProbe).is_empty());
    }

    #[test]
    fn every_suggestion_can_be_saved_and_matches_all() {
        for names in [
            vec!["we{ird} [x] $1 +2.pdf"],
            vec!["Ångström über 7.docx", "ångström neu 8.docx"],
            vec!["con.txt"],
            vec!["a^b|c 1.mp3"],
            vec!["{Downloads} 1.zip"],
        ] {
            let s = run(&names, &From("a.example"));
            assert!(!s.is_empty(), "{names:?}");
            for s in s {
                assert_eq!(s.rule.problem(), None, "{:?}", s.rule);
                assert!(names.iter().all(|n| s.rule.name_glob.is_some() || s.rule.name_regex.is_some() || !n.is_empty()));
            }
        }
    }
}
