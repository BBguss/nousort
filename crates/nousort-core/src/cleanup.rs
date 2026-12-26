//! Clean-up suggestions: installers and archives that have been lying around
//! for a while. They only ever become unchecked items in Review; nothing here,
//! and nothing in the engine, removes one by itself.

use serde::{Deserialize, Serialize};

use crate::classify::{self, Category};
use crate::paths::PathSpec;
use crate::rules::Rule;
use crate::tr;

const DAY: i64 = 86_400;
/// Younger files are never suggested, whatever the settings say.
pub const MIN_DAYS: u32 = 7;

/// The `[settings.cleanup]` part of the config.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CleanUp {
    pub enabled: bool,
    pub installers: bool,
    pub archives: bool,
    /// Suggest files neither created nor changed for this many days.
    pub days: u32,
}

impl Default for CleanUp {
    fn default() -> Self {
        CleanUp { enabled: false, installers: true, archives: true, days: 60 }
    }
}

impl CleanUp {
    pub fn is_default(&self) -> bool {
        *self == CleanUp::default()
    }

    fn wants(&self, c: Category) -> bool {
        match c {
            Category::Installers => self.installers,
            Category::Archives => self.archives,
            _ => false,
        }
    }

    /// How many days the file has been lying there, if that makes it a
    /// suggestion. A time in the future or before 1980 (some archives and
    /// downloads carry nonsense) is no reason to suggest it.
    pub fn age(&self, name: &str, created: i64, modified: i64, now: i64) -> Option<u32> {
        const YEAR_1980: i64 = 315_532_800;
        let c = classify::extension(name).and_then(Category::of_ext)?;
        let newest = created.max(modified);
        if !self.enabled || !self.wants(c) || newest < YEAR_1980 || newest > now {
            return None;
        }
        let days = u32::try_from((now - newest) / DAY).ok()?;
        (days >= self.days.max(MIN_DAYS)).then_some(days)
    }

    /// Where such files pile up: the destinations of the enabled rules that
    /// take them (tokens still in place).
    pub fn places(&self, rules: &[Rule]) -> Vec<PathSpec> {
        let takes = |r: &&Rule| {
            let by_ext = r.exts.iter().filter_map(|e| Category::of_ext(e)).any(|c| self.wants(c));
            r.enabled && (r.category.is_some_and(|c| self.wants(c)) || by_ext)
        };
        let mut out: Vec<PathSpec> = Vec::new();
        for d in rules.iter().filter(takes).filter_map(|r| r.dest.clone()) {
            if !out.iter().any(|x| x.same_as(&d)) {
                out.push(d);
            }
        }
        out
    }
}

/// The note shown with a suggestion.
pub fn reason(name: &str, days: u32) -> String {
    match classify::extension(name).and_then(Category::of_ext) {
        Some(Category::Installers) => tr!("Old installer: unchanged for {days} days", "Installer lama: tidak berubah {days} hari"),
        _ => tr!("Old archive: unchanged for {days} days", "Arsip lama: tidak berubah {days} hari"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::default_rules;

    const NOW: i64 = 1_798_200_000;

    fn on() -> CleanUp {
        CleanUp { enabled: true, ..CleanUp::default() }
    }

    #[test]
    fn off_until_switched_on() {
        assert!(CleanUp::default().is_default());
        assert_eq!(CleanUp::default().age("setup.exe", 400_000_000, 400_000_000, NOW), None);
    }

    #[test]
    fn only_old_installers_and_archives() {
        let ago = |d: i64| NOW - d * DAY;
        let c = on();
        assert_eq!(c.age("Setup.MSI", ago(61), ago(200), NOW), Some(61), "the newer of the two times counts");
        assert_eq!(c.age("a.zip", ago(200), ago(60), NOW), Some(60));
        assert_eq!(c.age("a.zip", ago(200), ago(59), NOW), None);
        for name in ["photo.jpg", "report.pdf", "id.pem", "notes", "a.zip.part"] {
            assert_eq!(c.age(name, ago(900), ago(900), NOW), None, "{name}");
        }
        assert_eq!(CleanUp { installers: false, ..on() }.age("a.exe", ago(900), ago(900), NOW), None);
        assert_eq!(CleanUp { archives: false, ..on() }.age("a.zip", ago(900), ago(900), NOW), None);
        assert_eq!(CleanUp { days: 0, ..on() }.age("a.zip", ago(3), ago(3), NOW), None, "never within a week");
        assert_eq!(CleanUp { days: 0, ..on() }.age("a.zip", ago(7), ago(7), NOW), Some(7));
    }

    #[test]
    fn nonsense_times_are_no_reason() {
        assert_eq!(on().age("a.zip", 0, 0, NOW), None);
        assert_eq!(on().age("a.zip", 0, 86_400, NOW), None);
        assert_eq!(on().age("a.zip", NOW + 5, 0, NOW), None);
    }

    #[test]
    fn looks_where_the_rules_put_them() {
        let rules = default_rules();
        let text = |c: &CleanUp, r: &[Rule]| c.places(r).iter().map(PathSpec::to_string).collect::<Vec<_>>();
        assert_eq!(text(&on(), &rules), [r"{Downloads}\Installers", r"{Downloads}\Archives"]);
        assert_eq!(text(&CleanUp { archives: false, ..on() }, &rules), [r"{Downloads}\Installers"]);
        let mut rules = rules;
        rules[8].enabled = false;
        rules.push(Rule { exts: vec!["ZIP".into()], dest: "{Downloads}/archives/".parse().ok(), ..Rule::default() });
        assert_eq!(text(&on(), &rules), [r"{Downloads}\Archives"], "each place once");
    }
}
