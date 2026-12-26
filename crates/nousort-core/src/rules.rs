//! Rule model and first-match evaluation.

use serde::{Deserialize, Serialize};

use crate::calendar::DateTime;
use crate::classify::{self, Category};
use crate::facts::{Probe, Subject};
use crate::paths::{KnownFolder, PathSpec};
use crate::{pattern, rename, source, tokens, tr};

/// Size condition of a rule, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SizeCond {
    #[default]
    Any,
    LessThan(u64),
    GreaterThan(u64),
}

/// Age condition of a rule, in days before now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgeCond {
    #[default]
    Any,
    OlderThan(u32),
    NewerThan(u32),
}

impl AgeCond {
    fn is_any(&self) -> bool {
        *self == AgeCond::Any
    }

    /// Does the condition hold for a file dated `at`? An unknown date only
    /// passes when there is no condition; one in the future counts as new.
    fn holds(self, at: Option<i64>, now: i64) -> bool {
        let days = |n: u32| i64::from(n) * 86_400;
        match (self, at) {
            (AgeCond::Any, _) => true,
            (_, None) => false,
            (AgeCond::OlderThan(n), Some(t)) => now - t > days(n),
            (AgeCond::NewerThan(n), Some(t)) => now - t < days(n),
        }
    }
}

/// What to do when the destination already has a file with the same name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Conflict {
    /// Keep both: ` (2)`, ` (3)`, …
    #[default]
    Number,
    Skip,
}

/// What a rule does with a matching file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleAction {
    #[default]
    Move,
    /// Put a copy in the destination; the file itself stays where it is.
    Copy,
}

impl RuleAction {
    pub fn is_move(&self) -> bool {
        *self == RuleAction::Move
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Rule {
    pub id: u32,
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<Category>,
    /// Extra extensions (no dot), case-insensitive.
    pub exts: Vec<String>,
    /// `|`-separated globs (`*`, `?`) matched case-insensitively against the file name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name_glob: Option<String>,
    /// Regular expression looked for in the file name ([`crate::pattern`]);
    /// with a glob set too, both must match.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name_regex: Option<String>,
    pub size: SizeCond,
    /// How long ago the file was created on this drive (when it was downloaded
    /// or copied here).
    #[serde(skip_serializing_if = "AgeCond::is_any")]
    pub created: AgeCond,
    /// How long ago the file was last changed.
    #[serde(skip_serializing_if = "AgeCond::is_any")]
    pub modified: AgeCond,
    /// Sites the file was downloaded from (host names; subdomains count). One
    /// of them must match.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<String>,
    /// Only for files found in these watched folders; empty = in all of them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub folders: Vec<PathSpec>,
    /// `None` = leave the file in place.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dest: Option<PathSpec>,
    /// New file name ([`crate::rename`]); `None` keeps the name. Only used
    /// together with a destination.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rename: Option<String>,
    #[serde(skip_serializing_if = "RuleAction::is_move")]
    pub action: RuleAction,
    pub conflict: Conflict,
}

impl Default for Rule {
    fn default() -> Self {
        Rule {
            id: 0,
            enabled: true,
            category: None,
            exts: Vec::new(),
            name_glob: None,
            name_regex: None,
            size: SizeCond::Any,
            created: AgeCond::Any,
            modified: AgeCond::Any,
            sources: Vec::new(),
            folders: Vec::new(),
            dest: None,
            rename: None,
            action: RuleAction::Move,
            conflict: Conflict::Number,
        }
    }
}

/// What the rules look at.
#[derive(Debug, Clone, Copy)]
pub struct FileFacts<'a> {
    pub name: &'a str,
    pub size: u64,
    /// Last-write time, unix seconds.
    pub modified: i64,
}

/// Why a rule cannot be saved.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RuleProblem {
    /// The destination holds `{…}` text that is not one of [`KNOWN_TOKENS`].
    #[error("unknown token {0} in the destination")]
    UnknownToken(String),
    /// The destination can never be a folder (bad character, bare drive letter).
    #[error("{0} is not a folder path")]
    BadPath(String),
    /// The new name holds `{…}` text that is not one of [`rename::known_tokens`].
    #[error("unknown token {0} in the new name")]
    UnknownNameToken(String),
    /// The new name is empty or holds a character no file name may have.
    #[error("the new name cannot be a file name")]
    BadName,
    /// A new name or a copy without a destination: nothing would happen.
    #[error("the rule needs a destination")]
    NoDestination,
    /// "Larger than" / "smaller than" without a size.
    #[error("the size limit is empty")]
    NoSize,
    /// This download source is no host name.
    #[error("{0} is not a site name")]
    BadSource(String),
    /// "Older than" / "newer than" without a number of days.
    #[error("the number of days is empty")]
    NoAge,
    /// The regular expression cannot be read (the reason is English).
    #[error("bad regular expression: {0}")]
    BadRegex(String),
    /// No category, extension, name pattern or size: it would match every file.
    #[error("the rule has no condition")]
    NoCondition,
}

impl RuleProblem {
    /// The editor field the problem is about: `"dest"`, `"size"`, `"age"`, `"regex"`,
    /// `"source"`, `"rename"` or `"cond"`.
    pub fn field(&self) -> &'static str {
        match self {
            RuleProblem::UnknownToken(_) | RuleProblem::BadPath(_) | RuleProblem::NoDestination => "dest",
            RuleProblem::UnknownNameToken(_) | RuleProblem::BadName => "rename",
            RuleProblem::NoSize => "size",
            RuleProblem::NoAge => "age",
            RuleProblem::BadSource(_) => "source",
            RuleProblem::BadRegex(_) => "regex",
            RuleProblem::NoCondition => "cond",
        }
    }

    /// The text shown to the user.
    pub fn message(&self) -> String {
        let list = |tokens: &mut dyn Iterator<Item = &'static str>| {
            tokens.map(|k| format!("{{{k}}}")).collect::<Vec<_>>().join(" ")
        };
        match self {
            RuleProblem::UnknownToken(t) => tr!(
                "{} is not a known token in a destination. Known: {}",
                "{} bukan token yang dikenal di folder tujuan. Yang dikenal: {}",
                t,
                list(&mut KNOWN_TOKENS.iter().copied())
            ),
            RuleProblem::UnknownNameToken(t) => tr!(
                "{} is not a known token in a new name. Known: {}",
                "{} bukan token yang dikenal di nama baru. Yang dikenal: {}",
                t,
                list(&mut rename::known_tokens())
            ),
            RuleProblem::BadName => tr!(
                "The new name cannot be empty or hold any of < > : \" / \\ | ? *",
                "Nama baru tidak boleh kosong atau berisi < > : \" / \\ | ? *"
            ),
            RuleProblem::NoDestination => tr!(
                "Choose a destination: renaming and copying need one",
                "Pilih folder tujuan: ganti nama dan salin memerlukannya"
            ),
            RuleProblem::BadPath(p) => tr!(
                "{} is not a valid folder path. Example: D:\\Archive",
                "{} bukan jalur folder yang benar. Contoh: D:\\Arsip",
                p
            ),
            RuleProblem::NoSize => tr!("Enter a size above 0", "Isi ukuran lebih dari 0"),
            RuleProblem::BadSource(s) => tr!(
                "{} is not a site name. Example: github.com",
                "{} bukan nama situs. Contoh: github.com",
                s
            ),
            RuleProblem::NoAge => tr!("Enter a number of days above 0", "Isi jumlah hari lebih dari 0"),
            RuleProblem::BadRegex(why) => tr!(
                "The regular expression cannot be used: {}",
                "Ekspresi reguler ini tidak dapat dipakai: {}",
                why
            ),
            RuleProblem::NoCondition => tr!(
                "Give the rule a category, extensions, a name pattern or a size",
                "Beri aturan kategori, ekstensi, pola nama, atau ukuran"
            ),
        }
    }
}

impl Rule {
    /// Does the rule look at anything at all? Without a condition it matches
    /// every file ("anything else", meant for the end of the list).
    pub fn has_condition(&self) -> bool {
        self.category.is_some()
            || !self.exts.is_empty()
            || self.name_glob.as_ref().is_some_and(|g| !g.trim().is_empty())
            || self.name_regex.as_ref().is_some_and(|r| !r.is_empty())
            || self.size != SizeCond::Any
            || self.has_age_condition()
            || !self.sources.is_empty()
            || !self.folders.is_empty()
    }

    /// Can the rule start to match a file only because time passes?
    pub fn has_age_condition(&self) -> bool {
        !self.created.is_any() || !self.modified.is_any()
    }

    /// Is the rule wrong in itself, whatever the other rules are?
    pub fn problem(&self) -> Option<RuleProblem> {
        if matches!(self.size, SizeCond::LessThan(0) | SizeCond::GreaterThan(0)) {
            return Some(RuleProblem::NoSize);
        }
        if [self.created, self.modified].iter().any(|a| matches!(a, AgeCond::OlderThan(0) | AgeCond::NewerThan(0))) {
            return Some(RuleProblem::NoAge);
        }
        if let Some(s) = self.sources.iter().find(|s| source::clean_host(s).is_none()) {
            return Some(RuleProblem::BadSource(s.clone()));
        }
        if let Some(why) = self.name_regex.as_ref().and_then(|r| pattern::compile(r).err()) {
            return Some(RuleProblem::BadRegex(why));
        }
        match self.rename.as_ref().and_then(|t| rename::check(t)) {
            Some(rename::TemplateProblem::UnknownToken(t)) => return Some(RuleProblem::UnknownNameToken(t)),
            Some(rename::TemplateProblem::BadName) => return Some(RuleProblem::BadName),
            None => {}
        }
        if self.dest.is_none() && (self.rename.is_some() || !self.action.is_move()) {
            return Some(RuleProblem::NoDestination);
        }
        let dest = self.dest.as_ref()?;
        let text = match dest {
            PathSpec::Known { rest, .. } => rest,
            PathSpec::Absolute(p) => p,
        };
        if let Some(token) = unknown_token(text) {
            return Some(RuleProblem::UnknownToken(token));
        }
        (!dest.map_text(without_tokens).is_well_formed()).then(|| RuleProblem::BadPath(dest.to_string()))
    }

    /// Does every condition this rule sets hold for `f`? A condition on
    /// something `f` does not tell (source, folder, creation time) fails.
    pub fn matches(&self, f: &FileFacts) -> bool {
        self.matches_subject(&Subject::plain(*f, &crate::facts::NoProbe))
    }

    /// Does every condition this rule sets hold for `s`?
    pub fn matches_subject(&self, s: &Subject) -> bool {
        let f = &s.file;
        self.type_matches(f.name)
            && self.name_matches(f.name)
            && self.size_matches(f.size)
            && self.folder_matches(s)
            && self.created.holds(s.created, s.now)
            && self.modified.holds(Some(f.modified), s.now)
            // Last: it reads the file's download note.
            && self.source_matches(s)
    }

    fn folder_matches(&self, s: &Subject) -> bool {
        self.folders.is_empty() || s.folder.is_some_and(|f| self.folders.iter().any(|x| x.same_as(f)))
    }

    fn source_matches(&self, s: &Subject) -> bool {
        self.sources.is_empty() || s.probe.source().is_some_and(|x| self.sources.iter().any(|h| x.matches(h)))
    }

    /// Category OR extension list; passes when neither is set.
    fn type_matches(&self, name: &str) -> bool {
        if self.category.is_none() && self.exts.is_empty() {
            return true;
        }
        let Some(ext) = classify::extension(name) else {
            return false;
        };
        let by_category = self.category.is_some_and(|c| Category::of_ext(ext) == Some(c));
        let by_ext = self.exts.iter().any(|e| e.trim_start_matches('.').eq_ignore_ascii_case(ext));
        by_category || by_ext
    }

    fn name_matches(&self, name: &str) -> bool {
        self.glob_matches(name) && self.name_regex.as_ref().is_none_or(|r| pattern::matches(r, name))
    }

    fn glob_matches(&self, name: &str) -> bool {
        match &self.name_glob {
            None => true,
            Some(globs) => {
                let name: Vec<char> = name.to_lowercase().chars().collect();
                globs
                    .split('|')
                    .map(str::trim)
                    .filter(|g| !g.is_empty())
                    .any(|g| glob_match(&g.to_lowercase().chars().collect::<Vec<_>>(), &name))
            }
        }
    }

    fn size_matches(&self, size: u64) -> bool {
        match self.size {
            SizeCond::Any => true,
            SizeCond::LessThan(n) => size < n,
            SizeCond::GreaterThan(n) => size > n,
        }
    }
}

/// `*` = any run of characters, `?` = exactly one; everything else literal.
pub(crate) fn glob_match(pat: &[char], s: &[char]) -> bool {
    let (mut p, mut i) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while i < s.len() {
        if p < pat.len() && (pat[p] == '?' || pat[p] == s[i]) {
            p += 1;
            i += 1;
        } else if p < pat.len() && pat[p] == '*' {
            star = Some((p, i));
            p += 1;
        } else if let Some((sp, si)) = star {
            p = sp + 1;
            i = si + 1;
            star = Some((sp, si + 1));
        } else {
            return false;
        }
    }
    pat[p..].iter().all(|&c| c == '*')
}

/// `(year, month)` of a unix timestamp, UTC (Howard Hinnant's civil_from_days).
pub fn year_month_utc(secs: i64) -> (i64, u32) {
    let z = secs.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month as u32)
}

/// Every token a destination may contain (written in braces, replaced for each
/// file). This is the only list: a new token goes here and gets its value in
/// [`tokens::value`]; checks, import and the settings page then accept it.
pub const KNOWN_TOKENS: &[&str] = &[
    "yyyy-MM",
    "yyyy",
    "MM",
    "dd",
    "taken:yyyy-MM",
    "taken:yyyy",
    "taken:MM",
    "taken:dd",
    "ext",
    "category",
    "source",
];

/// The first `{…}` in `text` that is not a known token, braces included; also
/// a brace without its partner. Tokens are case-sensitive (`MM` is a month).
pub fn unknown_token(text: &str) -> Option<String> {
    let mut rest = text;
    while let Some(i) = rest.find(['{', '}']) {
        let tail = &rest[i..];
        let end = tail.find('}').filter(|_| tail.starts_with('{'));
        let Some(end) = end else { return Some(tail.split(['\\', '/']).next().unwrap_or(tail).to_string()) };
        if !KNOWN_TOKENS.contains(&&tail[1..end]) {
            return Some(tail[..=end].to_string());
        }
        rest = &tail[end + 1..];
    }
    None
}

/// `text` with every known token replaced by a harmless `x`, for checking the
/// rest of it (a token may hold characters a path may not).
pub(crate) fn without_tokens(text: &str) -> String {
    rename::known_tokens().fold(text.to_string(), |s, t| s.replace(&format!("{{{t}}}"), "x"))
}

/// Check the rules of a settings save. Rules that are the same as in `saved`
/// are passed over, so an old rule with a problem never blocks other changes.
/// A rule without conditions is refused when it is new (`id` 0) or had
/// conditions before; an existing "anything else" rule may stay and change.
/// The error names the position in the list.
pub fn check_rules(rules: &[Rule], saved: &[Rule]) -> Result<(), (usize, RuleProblem)> {
    for (i, r) in rules.iter().enumerate() {
        let before = saved.iter().find(|s| r.id != 0 && s.id == r.id);
        if before == Some(r) {
            continue;
        }
        if let Some(p) = r.problem() {
            return Err((i, p));
        }
        if !r.has_condition() && (r.id == 0 || before.is_some_and(Rule::has_condition)) {
            return Err((i, RuleProblem::NoCondition));
        }
    }
    Ok(())
}

/// What the first matching rule wants for a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision<'r> {
    pub rule: &'r Rule,
    /// Destination folder, tokens replaced.
    pub dest: PathSpec,
    /// The file's name there, when the rule changes it.
    pub name: Option<String>,
}

/// The first enabled rule matching `s`.
pub fn first_match<'r>(rules: &'r [Rule], s: &Subject) -> Option<&'r Rule> {
    rules.iter().find(|r| r.enabled && r.matches_subject(s))
}

/// What the first enabled rule matching `s` wants. `None` when nothing
/// matches or the rule leaves the file in place.
pub fn decide<'r>(rules: &'r [Rule], s: &Subject) -> Option<Decision<'r>> {
    first_match(rules, s).and_then(|r| decision(r, s))
}

/// What `rule` wants for `s`, which it matches; `None` = leave it in place.
pub fn decision<'r>(rule: &'r Rule, s: &Subject) -> Option<Decision<'r>> {
    let dest = rule.dest.as_ref()?.map_text(|t| tokens::expand_path(t, s));
    let name = rule.rename.as_ref().map(|t| rename::new_name(t, s)).filter(|n| n != s.file.name);
    Some(Decision { rule, dest, name })
}

/// [`decide`] for a file known by name, size and write time only (dates in UTC).
pub fn evaluate<'r>(rules: &'r [Rule], f: &FileFacts) -> Option<(&'r Rule, PathSpec)> {
    evaluate_with(rules, f, &DateTime::utc)
}

/// [`evaluate`] with dates from `local`, e.g. the local calendar.
pub fn evaluate_with<'r>(rules: &'r [Rule], f: &FileFacts, local: &dyn Fn(i64) -> DateTime) -> Option<(&'r Rule, PathSpec)> {
    struct Local<'a>(&'a dyn Fn(i64) -> DateTime);
    impl Probe for Local<'_> {
        fn local(&self, unix: i64) -> DateTime {
            (self.0)(unix)
        }
    }
    decide(rules, &Subject::plain(*f, &Local(local))).map(|d| (d.rule, d.dest))
}

/// Key/certificate files are never moved without the user's confirmation.
pub fn is_key_file(f: &FileFacts) -> bool {
    classify::extension(f.name).and_then(Category::of_ext) == Some(Category::Keys)
}

/// The 11 default rules of the spec, in order.
pub fn default_rules() -> Vec<Rule> {
    use KnownFolder::*;
    let by_cat = |id: u32, c: Category, folder: KnownFolder, rest: &str| Rule {
        id,
        category: Some(c),
        dest: Some(PathSpec::known(folder, rest)),
        ..Rule::default()
    };
    vec![
        Rule {
            name_glob: Some("screenshot*|screen shot*".into()),
            ..by_cat(1, Category::Images, Pictures, "Screenshots\\{yyyy-MM}")
        },
        by_cat(2, Category::Images, Pictures, ""),
        by_cat(3, Category::Videos, Videos, ""),
        by_cat(4, Category::Audio, Music, ""),
        by_cat(5, Category::Pdf, Documents, "PDF"),
        by_cat(6, Category::Office, Documents, "Office"),
        by_cat(7, Category::Text, Documents, "Text"),
        by_cat(8, Category::Keys, Documents, "Keys"),
        by_cat(9, Category::Installers, Downloads, "Installers"),
        by_cat(10, Category::Archives, Downloads, "Archives"),
        Rule { id: 11, ..Rule::default() },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1024 * 1024;
    /// 2026-11-15T09:31:12Z
    const NOV_15_2026: i64 = 1_794_735_072;

    fn facts(name: &str) -> FileFacts<'_> {
        FileFacts { name, size: 1000, modified: NOV_15_2026 }
    }

    fn dest_of(rules: &[Rule], f: &FileFacts) -> Option<(u32, PathSpec)> {
        evaluate(rules, f).map(|(r, d)| (r.id, d))
    }

    #[test]
    fn default_rules_shape() {
        let rules = default_rules();
        assert_eq!(rules.len(), 11);
        assert_eq!(rules.iter().map(|r| r.id).collect::<Vec<_>>(), (1..=11).collect::<Vec<_>>());
        assert!(rules.iter().all(|r| r.enabled && r.conflict == Conflict::Number));
        let last = &rules[10];
        assert_eq!((last.category, last.exts.is_empty(), &last.name_glob, last.dest.as_ref()), (None, true, &None, None));
        assert_eq!(rules[0].dest, Some(PathSpec::known(KnownFolder::Pictures, "Screenshots\\{yyyy-MM}")));
        assert_eq!(rules[8].dest, Some(PathSpec::known(KnownFolder::Downloads, "Installers")));
        assert_eq!(rules[9].size, SizeCond::Any);
    }

    #[test]
    fn screenshot_goes_to_month_folder() {
        let r = default_rules();
        let f = facts("Screenshot 2026-11-15 093112.png");
        assert_eq!(dest_of(&r, &f), Some((1, PathSpec::known(KnownFolder::Pictures, "Screenshots\\2026-11"))));
        let f = facts("screen shot 1.JPG");
        assert_eq!(dest_of(&r, &f).map(|d| d.0), Some(1));
    }

    #[test]
    fn month_token_uses_utc_month_boundaries() {
        let r = default_rules();
        // 2026-12-31T23:59:59Z and 2027-01-01T00:00:00Z
        let mut f = facts("Screenshot.png");
        f.modified = 1_798_761_599;
        assert_eq!(dest_of(&r, &f).unwrap().1, PathSpec::known(KnownFolder::Pictures, "Screenshots\\2026-12"));
        f.modified = 1_798_761_600;
        assert_eq!(dest_of(&r, &f).unwrap().1, PathSpec::known(KnownFolder::Pictures, "Screenshots\\2027-01"));
        // 2024-02-29 (leap day)
        f.modified = 1_709_164_800;
        assert_eq!(dest_of(&r, &f).unwrap().1, PathSpec::known(KnownFolder::Pictures, "Screenshots\\2024-02"));
    }

    #[test]
    fn month_token_follows_given_calendar() {
        let r = default_rules();
        // 2026-12-31T23:59:59Z is already January in UTC+7.
        let mut f = facts("Screenshot.png");
        f.modified = 1_798_761_599;
        let plus7 = |t: i64| DateTime::utc(t + 7 * 3600);
        assert_eq!(evaluate_with(&r, &f, &plus7).unwrap().1, PathSpec::known(KnownFolder::Pictures, "Screenshots\\2027-01"));
    }

    #[test]
    fn first_match_wins() {
        let r = default_rules();
        // a screenshot png matches rule 2 too, but rule 1 comes first
        assert_eq!(dest_of(&r, &facts("Screenshot (4).png")).unwrap().0, 1);
        // a plain png goes to rule 2
        assert_eq!(dest_of(&r, &facts("cat.png")), Some((2, PathSpec::known(KnownFolder::Pictures, ""))));
        // the screenshot glob needs an image: a screenshot pdf is rule 5
        assert_eq!(dest_of(&r, &facts("screenshot.pdf")).unwrap().0, 5);
    }

    #[test]
    fn video_by_ext_case_insensitive() {
        let r = default_rules();
        assert_eq!(dest_of(&r, &facts("A.MP4")), Some((3, PathSpec::known(KnownFolder::Videos, ""))));
    }

    #[test]
    fn every_default_category_destination() {
        let r = default_rules();
        let cases = [
            ("song.flac", 4, PathSpec::known(KnownFolder::Music, "")),
            ("paper.pdf", 5, PathSpec::known(KnownFolder::Documents, "PDF")),
            ("sheet.xlsx", 6, PathSpec::known(KnownFolder::Documents, "Office")),
            ("notes.md", 7, PathSpec::known(KnownFolder::Documents, "Text")),
            ("vpn.ovpn", 8, PathSpec::known(KnownFolder::Documents, "Keys")),
            ("setup.msi", 9, PathSpec::known(KnownFolder::Downloads, "Installers")),
            ("src.tar.gz", 10, PathSpec::known(KnownFolder::Downloads, "Archives")),
        ];
        for (name, id, dest) in cases {
            assert_eq!(dest_of(&r, &facts(name)), Some((id, dest)), "{name}");
        }
    }

    #[test]
    fn size_condition() {
        let mut r = default_rules();
        let big = Rule {
            id: 100,
            exts: vec!["zip".into()],
            size: SizeCond::GreaterThan(500 * MB),
            dest: Some(PathSpec::Absolute("D:\\Archives".into())),
            ..Rule::default()
        };
        r.insert(9, big);
        let mut f = facts("dump.zip");
        f.size = 600 * MB;
        assert_eq!(dest_of(&r, &f), Some((100, PathSpec::Absolute("D:\\Archives".into()))));
        f.size = 10 * MB;
        assert_eq!(dest_of(&r, &f).unwrap().0, 10);

        let small = Rule { size: SizeCond::LessThan(10), ..Rule::default() };
        assert!(small.matches(&FileFacts { name: "x", size: 9, modified: 0 }));
        assert!(!small.matches(&FileFacts { name: "x", size: 10, modified: 0 }));
    }

    #[test]
    fn category_or_exts() {
        let rule = Rule { category: Some(Category::Pdf), exts: vec![".XPS".into()], ..Rule::default() };
        assert!(rule.matches(&facts("a.pdf")));
        assert!(rule.matches(&facts("a.xps")));
        assert!(!rule.matches(&facts("a.txt")));
        assert!(!rule.matches(&facts("noext")));
    }

    #[test]
    fn glob_matching() {
        let rule = Rule { name_glob: Some("invoice-??.*| report *".into()), ..Rule::default() };
        assert!(rule.matches(&facts("Invoice-07.pdf")));
        assert!(!rule.matches(&facts("invoice-7.pdf")));
        assert!(rule.matches(&facts("REPORT final.docx")));
        assert!(!rule.matches(&facts("myreport.docx")));
    }

    const DAY: i64 = 86_400;

    #[test]
    fn age_conditions() {
        let now = NOV_15_2026;
        let aged = |created_days: Option<i64>, modified_days: i64| Subject {
            file: FileFacts { name: "a.exe", size: 1, modified: now - modified_days * DAY },
            created: created_days.map(|d| now - d * DAY),
            now,
            folder: None,
            probe: &crate::facts::NoProbe,
        };
        let old = Rule { created: AgeCond::OlderThan(30), ..Rule::default() };
        assert!(old.has_condition() && old.has_age_condition());
        assert!(old.matches_subject(&aged(Some(31), 400)));
        assert!(!old.matches_subject(&aged(Some(30), 400)), "exactly 30 days is not older than 30 days");
        assert!(!old.matches_subject(&aged(None, 400)), "unknown creation time never matches");
        let fresh = Rule { modified: AgeCond::NewerThan(7), ..Rule::default() };
        assert!(fresh.matches_subject(&aged(None, 6)));
        assert!(!fresh.matches_subject(&aged(None, 7)));
        assert!(fresh.matches_subject(&aged(None, -2)), "a date in the future is new");
        let both = Rule { modified: AgeCond::OlderThan(365), ..old };
        assert!(both.matches_subject(&aged(Some(31), 400)));
        assert!(!both.matches_subject(&aged(Some(31), 100)));
    }

    #[test]
    fn age_without_days_is_refused() {
        for r in [
            Rule { created: AgeCond::OlderThan(0), ..Rule::default() },
            Rule { modified: AgeCond::NewerThan(0), ..Rule::default() },
        ] {
            assert_eq!(r.problem(), Some(RuleProblem::NoAge));
            assert_eq!(r.problem().unwrap().field(), "age");
        }
    }

    #[test]
    fn source_condition() {
        struct Web(std::cell::Cell<u32>);
        impl Probe for Web {
            fn source(&self) -> Option<crate::source::Source> {
                self.0.set(self.0.get() + 1);
                crate::source::parse_zone(b"HostUrl=https://dl.example.com/a?token=1")
            }
        }
        let web = Web(0.into());
        let s = Subject::plain(facts("a.zip"), &web);
        let rule = Rule { exts: vec!["zip".into()], sources: vec!["other.org".into(), "example.com".into()], ..Rule::default() };
        assert!(rule.has_condition());
        assert_eq!(rule.problem(), None);
        assert!(rule.matches_subject(&s));
        assert!(!rule.matches(&facts("a.zip")), "no note, no match");
        assert_eq!(web.0.get(), 1);
        let other = Rule { exts: vec!["pdf".into()], ..rule };
        assert!(!other.matches_subject(&s));
        assert_eq!(web.0.get(), 1, "the note is read only when the rest matches");
        let bad = Rule { sources: vec!["not a site".into()], ..Rule::default() };
        assert_eq!(bad.problem().unwrap().field(), "source");
    }

    #[test]
    fn folder_limit() {
        let downloads = PathSpec::known(KnownFolder::Downloads, "");
        let other = PathSpec::Absolute("D:\\Scans".into());
        let mut rules = default_rules();
        rules.insert(
            0,
            Rule {
                id: 60,
                exts: vec!["pdf".into()],
                folders: vec![PathSpec::Absolute("d:/scans/".into())],
                dest: Some(PathSpec::known(KnownFolder::Documents, "Scans")),
                ..Rule::default()
            },
        );
        let file = facts("a.pdf");
        let at = |folder| Subject { folder, ..Subject::plain(file, &crate::facts::NoProbe) };
        assert_eq!(decide(&rules, &at(Some(&other))).unwrap().rule.id, 60);
        assert_eq!(decide(&rules, &at(Some(&downloads))).unwrap().rule.id, 5, "elsewhere the next rule decides");
        assert_eq!(decide(&rules, &at(None)).unwrap().rule.id, 5);
        // "Everything in this folder" is a condition of its own.
        assert!(Rule { folders: vec![other], ..Rule::default() }.has_condition());
    }

    #[test]
    fn rename_on_move() {
        let r = [Rule { rename: Some("{yyyy}-{MM}-{dd} {name}".into()), ..to("D:\\Archive") }];
        assert_eq!(r[0].problem(), None);
        let f = facts("backup.zip");
        let d = decide(&r, &Subject::plain(f, &crate::facts::NoProbe)).unwrap();
        assert_eq!(d.name.as_deref(), Some("2026-11-15 backup.zip"));
        // A template that gives the same name is no rename.
        let same = [Rule { rename: Some("{name}.{ext}".into()), ..to("D:\\Archive") }];
        assert_eq!(decide(&same, &Subject::plain(f, &crate::facts::NoProbe)).unwrap().name, None);
        let bad = |t: &str, dest: Option<PathSpec>| Rule { rename: Some(t.into()), dest, ..to("D:\\A") }.problem();
        let there = Some(PathSpec::Absolute("D:\\A".into()));
        assert_eq!(bad("{who} {name}", there.clone()), Some(RuleProblem::UnknownNameToken("{who}".into())));
        assert_eq!(bad("a\\b", there), Some(RuleProblem::BadName));
        assert_eq!(bad("{name}", None), Some(RuleProblem::NoDestination));
        assert!(RuleProblem::UnknownNameToken("{x}".into()).message().contains("{name}"));
    }

    #[test]
    fn copy_needs_a_destination() {
        let r = Rule { action: RuleAction::Copy, ..to("D:\\Backup") };
        assert_eq!(r.problem(), None);
        assert_eq!(Rule { dest: None, ..r }.problem(), Some(RuleProblem::NoDestination));
    }

    #[test]
    fn regex_condition() {
        let rule = Rule { name_regex: Some(r"^inv(oice)?[-_ ]\d+".into()), ..Rule::default() };
        assert!(rule.has_condition());
        assert_eq!(rule.problem(), None);
        assert!(rule.matches(&facts("Invoice 0042.pdf")));
        assert!(!rule.matches(&facts("my invoice 0042.pdf")));
        // Next to a glob and an extension all of them must hold.
        let rule = Rule { name_glob: Some("*final*".into()), exts: vec!["pdf".into()], ..rule };
        assert!(rule.matches(&facts("inv_7 final.pdf")));
        assert!(!rule.matches(&facts("inv_7.pdf")));
        assert!(!rule.matches(&facts("inv_7 final.docx")));
    }

    #[test]
    fn broken_regex_is_refused_and_matches_nothing() {
        let rule = Rule { name_regex: Some("inv(".into()), ..Rule::default() };
        let p = rule.problem().unwrap();
        assert_eq!(p.field(), "regex");
        assert!(p.message().len() > "The regular expression cannot be used: ".len(), "{}", p.message());
        assert!(!rule.matches(&facts("inv(")), "a hand-edited config never turns it into 'every file'");
    }

    #[test]
    fn unknown_ext_left_in_place() {
        let r = default_rules();
        assert_eq!(dest_of(&r, &facts("x.xyz")), None);
        assert_eq!(dest_of(&r, &facts("Makefile")), None);
        // rule 11 still matches: it is the one that leaves the file alone
        assert_eq!(r.iter().find(|x| x.matches(&facts("x.xyz"))).map(|x| x.id), Some(11));
    }

    #[test]
    fn disabled_rule_skipped() {
        let mut r = default_rules();
        r[2].enabled = false;
        assert_eq!(dest_of(&r, &facts("a.mp4")), None);
        r[0].enabled = false;
        assert_eq!(dest_of(&r, &facts("Screenshot.png")).unwrap().0, 2);
    }

    #[test]
    fn every_known_token_is_replaced() {
        for t in KNOWN_TOKENS {
            let text = format!("A\\{{{t}}}\\B");
            let s = facts("photo.jpg");
            let out = tokens::expand(&text, &Subject::plain(s, &crate::facts::NoProbe));
            assert!(!out.contains('{'), "{t} is listed but not replaced: {out}");
        }
    }

    #[test]
    fn unknown_tokens_found() {
        assert_eq!(unknown_token("Screenshots\\{yyyy-MM}"), None);
        assert_eq!(unknown_token("plain"), None);
        assert_eq!(unknown_token("{yyyy-MM}\\{year}"), Some("{year}".into()));
        assert_eq!(unknown_token("{YYYY-mm}"), Some("{YYYY-mm}".into()));
        assert_eq!(unknown_token("{Downloads}"), Some("{Downloads}".into()));
        assert_eq!(unknown_token("{}"), Some("{}".into()));
        assert_eq!(unknown_token("a{yyyy-MM\\b"), Some("{yyyy-MM".into()));
        assert_eq!(unknown_token("yyyy-MM}\\b"), Some("}".into()));
    }

    fn to(dest: &str) -> Rule {
        Rule { id: 50, exts: vec!["zip".into()], dest: Some(dest.parse().unwrap()), ..Rule::default() }
    }

    #[test]
    fn rule_problems_name_the_field() {
        assert!(default_rules().iter().all(|r| r.problem().is_none()));
        assert_eq!(to("{Pictures}\\{yyyy-MM}").problem(), None);
        assert_eq!(to("D:\\Archive").problem(), None);
        assert_eq!(to("Stuff\\Old").problem(), None);
        assert_eq!(to("{Pictures}\\{taken:yyyy}\\{taken:yyyy-MM}").problem(), None, "the colon is part of the token");
        let p = to("D:\\{year}").problem().unwrap();
        assert_eq!((p.field(), &p), ("dest", &RuleProblem::UnknownToken("{year}".into())));
        assert!(p.message().contains("{yyyy-MM}"), "the message lists what is allowed: {}", p.message());
        for bad in ["D:", "D:Archive", "D:\\a?b", "{Documents}\\a|b", "D:\\x\\C:\\y"] {
            assert_eq!(to(bad).problem().map(|p| p.field()), Some("dest"), "{bad}");
        }
        for size in [SizeCond::GreaterThan(0), SizeCond::LessThan(0)] {
            assert_eq!(Rule { size, ..to("D:\\Big") }.problem(), Some(RuleProblem::NoSize));
        }
    }

    #[test]
    fn check_rules_blocks_only_what_changed() {
        let saved = default_rules();
        assert_eq!(check_rules(&saved, &saved), Ok(()));
        // "Anything else" (rule 11) may get a destination.
        let mut r = saved.clone();
        r[10].dest = Some(PathSpec::Absolute("D:\\Rest".into()));
        assert_eq!(check_rules(&r, &saved), Ok(()));
        // Emptying a rule that had conditions is refused, and so is a new empty rule.
        r = saved.clone();
        r[2].category = None;
        assert_eq!(check_rules(&r, &saved), Err((2, RuleProblem::NoCondition)));
        r = saved.clone();
        r.insert(0, Rule { dest: Some(PathSpec::Absolute("D:\\All".into())), ..Rule::default() });
        assert_eq!(check_rules(&r, &saved), Err((0, RuleProblem::NoCondition)));
        // A blank name pattern is no condition.
        r[0].name_glob = Some("  ".into());
        assert_eq!(check_rules(&r, &saved), Err((0, RuleProblem::NoCondition)));
        // A rule 0.1.0 accepted never blocks other changes, only its own edit.
        let mut old = saved.clone();
        old[3].dest = Some(PathSpec::known(KnownFolder::Music, "{artist}"));
        let mut new = old.clone();
        new[0].enabled = false;
        new.swap(3, 5);
        assert_eq!(check_rules(&new, &old), Ok(()));
        new[5].exts.push("opus".into());
        assert_eq!(check_rules(&new, &old), Err((5, RuleProblem::UnknownToken("{artist}".into()))));
    }

    #[test]
    fn keys_detected() {
        assert!(is_key_file(&facts("server-cert.pem")));
        assert!(is_key_file(&facts("ID.PFX")));
        assert!(!is_key_file(&facts("server-cert.txt")));
    }
}
