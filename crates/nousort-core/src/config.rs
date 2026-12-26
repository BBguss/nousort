//! `config.toml`: watched folders, rules and settings. Saved atomically with the
//! previous file kept as `config.toml.bak`; a corrupt file falls back to it.

use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::cleanup::CleanUp;
use crate::hours::Schedule;
use crate::i18n::Language;
use crate::paths::{KnownFolder, PathSpec};
use crate::rules::{self, Rule};
use crate::statefile::{self, sibling, unique_sibling};

/// What happens to new files in a watched folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// Move as soon as the file is stable.
    Automatic,
    /// Collect in Review; move only after confirmation.
    #[default]
    Manual,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchedFolder {
    pub path: PathSpec,
    #[serde(default)]
    pub mode: Mode,
    #[serde(default)]
    pub subfolders: bool,
    /// When the folder started being watched (unix secs); older files are backlog.
    #[serde(default)]
    pub added_at: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoveMode {
    #[default]
    RecycleBin,
    Permanent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DupAction {
    #[default]
    Remove,
    Ask,
    KeepBoth,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScanSchedule {
    Off,
    #[default]
    Weekly,
    Monthly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Notify {
    Every,
    #[default]
    Summary,
    Off,
}

/// Colours of the settings window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Appearance {
    #[default]
    Dark,
    Light,
    /// Whatever Windows uses for apps.
    System,
}

impl Appearance {
    /// Light colours, if Windows itself uses `windows_light` ones?
    pub fn is_light(self, windows_light: bool) -> bool {
        match self {
            Appearance::Dark => false,
            Appearance::Light => true,
            Appearance::System => windows_light,
        }
    }

    fn is_default(&self) -> bool {
        *self == Appearance::default()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub remove: RemoveMode,
    /// Seconds a file's size and write time must stay unchanged before moving.
    pub stable_secs: u32,
    pub skip_open: bool,
    pub skip_projects: bool,
    /// Extensions (no dot) that are never touched.
    pub skip_exts: Vec<String>,
    pub check_dest_dupes: bool,
    pub dup_action: DupAction,
    pub scan_schedule: ScanSchedule,
    pub notify: Notify,
    pub autostart: bool,
    pub language: Language,
    #[serde(skip_serializing_if = "Appearance::is_default")]
    pub appearance: Appearance,
    /// Entries whose presence in a directory makes it a project root (`*` globs allowed).
    pub project_markers: Vec<String>,
    /// Folder names / patterns skipped by the full-drive duplicate scan.
    pub scan_exclusions: Vec<String>,
    /// How long the undo journal is kept.
    pub journal_days: u32,
    /// "Sort with nousort" in the Explorer menu.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub explorer_menu: bool,
    /// When nousort sorts by itself.
    #[serde(skip_serializing_if = "Schedule::is_default")]
    pub schedule: Schedule,
    /// Suggest old installers and archives in Review.
    #[serde(skip_serializing_if = "CleanUp::is_default")]
    pub cleanup: CleanUp,
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_string()).collect()
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            remove: RemoveMode::RecycleBin,
            stable_secs: 10,
            skip_open: true,
            skip_projects: true,
            skip_exts: strings(&["crdownload", "part", "tmp", "download", "lnk", "ini"]),
            check_dest_dupes: true,
            dup_action: DupAction::Remove,
            scan_schedule: ScanSchedule::Weekly,
            notify: Notify::Summary,
            autostart: true,
            language: Language::Auto,
            appearance: Appearance::Dark,
            project_markers: strings(&[
                ".git",
                "package.json",
                "Cargo.toml",
                "pubspec.yaml",
                "go.mod",
                "pyproject.toml",
                "requirements.txt",
                "*.sln",
                "*.csproj",
                "pom.xml",
                "build.gradle",
                "composer.json",
                ".vscode",
                ".idea",
            ]),
            scan_exclusions: strings(&[
                "Windows",
                "Program Files*",
                "ProgramData",
                "$Recycle.Bin",
                "System Volume Information",
                "AppData",
                "node_modules",
                ".git",
            ]),
            journal_days: 30,
            explorer_menu: false,
            schedule: Schedule::default(),
            cleanup: CleanUp::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Paused until this unix time (`i64::MAX` = until resumed).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub paused_until: Option<i64>,
    pub settings: Settings,
    pub folders: Vec<WatchedFolder>,
    pub rules: Vec<Rule>,
}

impl Default for Config {
    /// No folders, default rules and settings (used for missing keys).
    fn default() -> Self {
        Config { paused_until: None, settings: Settings::default(), folders: Vec::new(), rules: rules::default_rules() }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot read or write config: {0}")]
    Io(#[from] std::io::Error),
    #[error("config is not valid TOML: {0}")]
    Parse(#[from] toml::de::Error),
}

impl ConfigError {
    /// Neither the config nor its backup exists (first run).
    pub fn is_not_found(&self) -> bool {
        matches!(self, ConfigError::Io(e) if e.kind() == std::io::ErrorKind::NotFound)
    }
}

/// Where [`Config::load_checked`] got the config from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadSource {
    Main,
    /// The main file was missing or corrupt; `config.toml.bak` was used.
    Backup,
}

/// How [`Config::open`] got the settings.
#[derive(Debug)]
pub enum Opened {
    Main,
    /// There was no config yet.
    FirstRun,
    /// `config.toml` was missing or unusable; the backup is in use.
    /// `aside` = where the unusable file is now.
    Backup { aside: Option<PathBuf> },
    /// Neither the file nor its backup could be used.
    Defaults { aside: Option<PathBuf>, error: ConfigError },
}

impl Config {
    /// First-run config: Downloads (Automatic) and Desktop (Manual), default rules.
    pub fn default_first_run(now: i64) -> Config {
        let folder = |k: KnownFolder, mode: Mode| WatchedFolder {
            path: PathSpec::known(k, ""),
            mode,
            subfolders: false,
            added_at: now,
        };
        Config {
            folders: vec![folder(KnownFolder::Downloads, Mode::Automatic), folder(KnownFolder::Desktop, Mode::Manual)],
            ..Config::default()
        }
    }

    pub fn parse(text: &str) -> Result<Config, toml::de::Error> {
        toml::from_str(text)
    }

    pub fn to_toml(&self) -> String {
        toml::to_string_pretty(self).expect("config serializes")
    }

    /// Load `path`, falling back to `<path>.bak` when it is missing or corrupt.
    pub fn load(path: &Path) -> Result<Config, ConfigError> {
        Self::load_checked(path).map(|(c, _)| c)
    }

    /// Like [`Config::load`], also telling whether the backup was used.
    pub fn load_checked(path: &Path) -> Result<(Config, LoadSource), ConfigError> {
        let main_err = match Self::read(path) {
            Ok(c) => return Ok((c, LoadSource::Main)),
            Err(e) => e,
        };
        // A missing main file with no backup is a plain first run: report NotFound.
        match Self::read(&sibling(path, ".bak")) {
            Ok(c) => Ok((c, LoadSource::Backup)),
            Err(_) => Err(main_err),
        }
    }

    fn read(path: &Path) -> Result<Config, ConfigError> {
        let bytes = statefile::read(path)?.ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        let text = String::from_utf8(bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        Ok(Config::parse(&text)?)
    }

    /// Load `path` for the app: whatever state the files are in, there is a
    /// config afterwards, and an unusable `config.toml` is set aside
    /// (`config.toml.bad`, `.bad2`, …), never overwritten. The second value
    /// says what happened, the third is an error writing the new file.
    pub fn open(path: &Path, first_run: impl FnOnce() -> Config) -> (Config, Opened, Option<ConfigError>) {
        let set_aside = || if path.exists() { statefile::set_aside(path).ok() } else { None };
        let (config, how) = match Self::load_checked(path) {
            Ok((c, LoadSource::Main)) => return (c, Opened::Main, None),
            Ok((c, LoadSource::Backup)) => (c, Opened::Backup { aside: set_aside() }),
            Err(e) if e.is_not_found() => (first_run(), Opened::FirstRun),
            Err(error) => (first_run(), Opened::Defaults { aside: set_aside(), error }),
        };
        let failed = config.save(path).err();
        (config, how, failed)
    }

    /// Atomic save, safe to call from several threads or processes at once:
    /// write a uniquely named temp file, copy the current file to
    /// `<path>.bak` (best effort), then replace `<path>` with the temp file in
    /// one rename. The main file is never missing at any point.
    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        let tmp = statefile::write_temp(path, self.to_toml().as_bytes())?;
        // Only a file that can be read again is worth keeping: a damaged one
        // must not take the place of a good backup.
        if Self::read(path).is_ok() {
            // Copy (not rename) so the main file stays in place; a failed
            // backup never blocks the save.
            let bak_tmp = unique_sibling(path, "baktmp");
            if std::fs::copy(path, &bak_tmp).is_ok() {
                let _ = statefile::replace(&bak_tmp, &sibling(path, ".bak"));
            }
            let _ = std::fs::remove_file(&bak_tmp);
        }
        if let Err(e) = statefile::replace(&tmp, path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::rules::{Conflict, SizeCond};

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nousort-config-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn first_run_defaults() {
        let c = Config::default_first_run(1_700_000_000);
        assert_eq!(c.folders.len(), 2);
        let d = &c.folders[0];
        assert_eq!(d.path, PathSpec::known(KnownFolder::Downloads, ""));
        assert_eq!(d.mode, Mode::Automatic);
        let e = &c.folders[1];
        assert_eq!(e.path, PathSpec::known(KnownFolder::Desktop, ""));
        assert_eq!(e.mode, Mode::Manual);
        assert!(c.folders.iter().all(|f| !f.subfolders && f.added_at == 1_700_000_000));
        assert_eq!(c.rules.len(), 11);
        assert_eq!(c.rules, rules::default_rules());
        assert_eq!(c.paused_until, None);
    }

    #[test]
    fn default_settings_values() {
        let s = Settings::default();
        assert_eq!(s.remove, RemoveMode::RecycleBin);
        assert_eq!(s.stable_secs, 10);
        assert!(s.skip_open && s.skip_projects && s.check_dest_dupes && s.autostart);
        assert_eq!(s.skip_exts, strings(&["crdownload", "part", "tmp", "download", "lnk", "ini"]));
        assert_eq!(s.dup_action, DupAction::Remove);
        assert_eq!(s.scan_schedule, ScanSchedule::Weekly);
        assert_eq!(s.notify, Notify::Summary);
        assert_eq!(s.language, Language::Auto);
        assert_eq!(s.journal_days, 30);
        for m in [".git", "package.json", "Cargo.toml", "*.sln", "*.csproj", ".vscode", ".idea"] {
            assert!(s.project_markers.iter().any(|x| x == m), "{m}");
        }
        for x in ["Windows", "Program Files*", "AppData", "node_modules", "$Recycle.Bin"] {
            assert!(s.scan_exclusions.iter().any(|y| y == x), "{x}");
        }
    }

    #[test]
    fn toml_roundtrip_with_custom_rule() {
        let mut c = Config::default_first_run(42);
        c.paused_until = Some(99);
        c.settings.remove = RemoveMode::Permanent;
        c.rules.insert(
            9,
            Rule {
                id: 12,
                exts: vec!["zip".into()],
                size: SizeCond::GreaterThan(500 * 1024 * 1024),
                dest: Some(PathSpec::Absolute("D:\\Archives".into())),
                conflict: Conflict::Skip,
                ..Rule::default()
            },
        );
        let text = c.to_toml();
        assert!(text.contains("mode = \"automatic\""), "{text}");
        assert_eq!(Config::parse(&text).unwrap(), c, "{text}");
    }

    #[test]
    fn save_then_load_equal() {
        let dir = temp_dir("save");
        let path = dir.join("sub").join("config.toml");
        let mut c = Config::default_first_run(7);
        c.save(&path).unwrap();
        assert_eq!(Config::load(&path).unwrap(), c);
        assert!(!sibling(&path, ".bak").exists(), "first save has nothing to back up");

        c.settings.stable_secs = 30;
        c.save(&path).unwrap();
        assert_eq!(Config::load_checked(&path).unwrap(), (c, LoadSource::Main));
        let bak = Config::parse(&fs::read_to_string(sibling(&path, ".bak")).unwrap()).unwrap();
        assert_eq!(bak.settings.stable_secs, 10, "previous version kept as .bak");
        assert!(!sibling(&path, ".tmp").exists());
        let leftovers: Vec<_> = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with("tmp"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn concurrent_saves_never_lose_the_file() {
        let dir = temp_dir("concurrent");
        let path = dir.join("config.toml");
        Config::default_first_run(1).save(&path).unwrap();
        let threads: Vec<_> = (0..4u32)
            .map(|t| {
                let path = path.clone();
                std::thread::spawn(move || {
                    for i in 0..25u32 {
                        let mut c = Config::default_first_run(1);
                        c.settings.stable_secs = t * 100 + i + 1;
                        c.save(&path).unwrap();
                        // The main file is always there and always whole.
                        let text = fs::read_to_string(&path).expect("config.toml present");
                        Config::parse(&text).expect("config.toml complete");
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        assert!(Config::load_checked(&path).unwrap().1 == LoadSource::Main);
        let names: Vec<String> =
            fs::read_dir(&dir).unwrap().filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        assert!(names.iter().all(|n| n == "config.toml" || n == "config.toml.bak"), "{names:?}");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn corrupt_config_uses_bak() {
        let dir = temp_dir("corrupt");
        let path = dir.join("config.toml");
        let mut c = Config::default_first_run(7);
        c.save(&path).unwrap();
        c.settings.journal_days = 5;
        c.save(&path).unwrap(); // .bak now holds journal_days = 30
        fs::write(&path, "folders = [[[ not toml").unwrap();
        let (loaded, src) = Config::load_checked(&path).unwrap();
        assert_eq!(src, LoadSource::Backup);
        assert_eq!(loaded.settings.journal_days, 30);
        assert_eq!(loaded.folders.len(), 2);

        // main gone (deleted by hand) → backup too
        fs::remove_file(&path).unwrap();
        assert_eq!(Config::load_checked(&path).unwrap().1, LoadSource::Backup);

        // both corrupt → parse error, not a panic
        fs::write(&path, "x = [").unwrap();
        fs::write(sibling(&path, ".bak"), "y = [").unwrap();
        assert!(matches!(Config::load(&path), Err(ConfigError::Parse(_))));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn open_repairs_and_keeps_every_file() {
        let dir = temp_dir("open");
        let path = dir.join("config.toml");
        let first = || Config::default_first_run(7);
        let read = |p: &str| fs::read_to_string(dir.join(p)).unwrap();

        // No file yet: the first-run config, written.
        let (c, how, failed) = Config::open(&path, first);
        assert!(matches!(how, Opened::FirstRun) && failed.is_none());
        let mut newer = c.clone();
        newer.settings.journal_days = 5;
        newer.save(&path).unwrap(); // config.toml.bak = the first-run config

        // Damaged (not even UTF-8): the backup, and the damaged file is kept.
        fs::write(&path, b"folders = [[[\xff").unwrap();
        let (got, how, failed) = Config::open(&path, || panic!("not a first run"));
        assert_eq!(got, c);
        assert!(failed.is_none());
        let Opened::Backup { aside: Some(bad) } = how else { panic!("{how:?}") };
        assert_eq!(fs::read(&bad).unwrap(), b"folders = [[[\xff");
        // The repaired file is whole and the good backup was not replaced.
        assert_eq!(Config::load_checked(&path).unwrap(), (c.clone(), LoadSource::Main));
        assert_eq!(Config::parse(&read("config.toml.bak")).unwrap(), c);

        // Both damaged: defaults; the earlier damaged file is still there.
        fs::write(&path, "x = [").unwrap();
        fs::write(sibling(&path, ".bak"), "y = [").unwrap();
        let (_, how, _) = Config::open(&path, first);
        let Opened::Defaults { aside: Some(bad2), .. } = how else { panic!("{how:?}") };
        assert_ne!(bad, bad2);
        assert_eq!((fs::read_to_string(bad2).unwrap(), bad.exists()), ("x = [".to_string(), true));
        assert_eq!(Config::load_checked(&path).unwrap().1, LoadSource::Main);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn save_never_backs_up_a_damaged_file() {
        let dir = temp_dir("badbak");
        let path = dir.join("config.toml");
        let good = Config::default_first_run(7);
        good.save(&path).unwrap();
        good.save(&path).unwrap();
        fs::write(&path, "x = [").unwrap();
        good.save(&path).unwrap();
        let bak = fs::read_to_string(sibling(&path, ".bak")).unwrap();
        assert_eq!(Config::parse(&bak).unwrap(), good);
        let _ = fs::remove_dir_all(dir);
    }

    /// A config as 0.1.0 wrote it.
    const V0_1_0: &str = r#"
paused_until = 1794735072

[settings]
remove = "recycle_bin"
stable_secs = 10
skip_open = true
skip_projects = true
skip_exts = ["crdownload", "part"]
check_dest_dupes = true
dup_action = "ask"
scan_schedule = "weekly"
notify = "summary"
autostart = false
language = "id"
project_markers = [".git"]
scan_exclusions = ["Windows"]
journal_days = 30

[[folders]]
path = "{Downloads}"
mode = "automatic"
subfolders = false
added_at = 1794700000

[[rules]]
id = 1
enabled = true
category = "images"
exts = []
name_glob = "screenshot*|screen shot*"
size = "any"
dest = '{Pictures}\Screenshots\{yyyy-MM}'
conflict = "number"

[[rules]]
id = 2
enabled = false
exts = ["zip"]
dest = 'D:\Archive'
conflict = "skip"

[rules.size]
greater_than = 1048576
"#;

    #[test]
    fn config_of_0_1_0_still_loads() {
        let c = Config::parse(V0_1_0).unwrap();
        assert_eq!((c.folders.len(), c.rules.len(), c.settings.autostart), (1, 2, false));
        assert_eq!(
            c.rules[1],
            Rule {
                id: 2,
                enabled: false,
                exts: vec!["zip".into()],
                size: SizeCond::GreaterThan(1_048_576),
                dest: Some(PathSpec::Absolute("D:\\Archive".into())),
                conflict: Conflict::Skip,
                ..Rule::default()
            }
        );
        // Rules that use nothing new are written as before.
        let text = c.to_toml();
        let text = &text[text.find("[[rules]]").unwrap()..];
        for new in ["created", "modified", "sources", "name_regex", "rename", "action", "rules.folders"] {
            assert!(!text.contains(new), "{new} in\n{text}");
        }
        assert_eq!(Config::parse(&c.to_toml()).unwrap(), c);
    }

    #[test]
    fn new_settings_are_off_and_survive_a_save() {
        let c = Config::parse(V0_1_0).unwrap();
        assert!(c.settings.schedule.is_default() && !c.settings.cleanup.enabled && !c.settings.explorer_menu);
        assert_eq!(c.settings.appearance, Appearance::Dark);
        for new in ["schedule]", "cleanup", "explorer_menu", "appearance"] {
            assert!(!c.to_toml().contains(new), "{new}");
        }
        let text = r#"
[settings]
explorer_menu = true
appearance = "system"
[settings.schedule]
hours = [{ days = ["mon", "fri"], from = "08:00", to = "17:30" }]
quiet = [{ from = "22:00", to = "06:00" }]
hold_on_battery = true
[settings.cleanup]
enabled = true
days = 90
"#;
        let c = Config::parse(text).unwrap();
        assert_eq!(c.settings.schedule.hours[0].to.to_string(), "17:30");
        assert_eq!((c.settings.cleanup.days, c.settings.cleanup.installers), (90, true));
        let system = c.settings.appearance;
        assert_eq!((system, system.is_light(true), system.is_light(false)), (Appearance::System, true, false));
        assert!(Appearance::Light.is_light(false) && !Appearance::Dark.is_light(true));
        assert_eq!(Config::parse(&c.to_toml()).unwrap(), c, "{}", c.to_toml());
    }

    #[test]
    fn every_new_rule_field_survives_a_save() {
        let r = Rule {
            id: 9,
            name_regex: Some(r"^a\d+".into()),
            size: SizeCond::LessThan(5),
            created: crate::rules::AgeCond::OlderThan(30),
            modified: crate::rules::AgeCond::NewerThan(400),
            sources: vec!["github.com".into()],
            folders: vec![PathSpec::known(KnownFolder::Downloads, "")],
            dest: Some(PathSpec::known(KnownFolder::Pictures, "{taken:yyyy}")),
            rename: Some("{yyyy} {name}".into()),
            action: crate::rules::RuleAction::Copy,
            ..Rule::default()
        };
        let c = Config { rules: vec![r], ..Config::default() };
        assert_eq!(Config::parse(&c.to_toml()).unwrap(), c, "{}", c.to_toml());
    }

    #[test]
    fn missing_file_is_not_found() {
        let dir = temp_dir("missing");
        let err = Config::load(&dir.join("config.toml")).unwrap_err();
        assert!(err.is_not_found(), "{err}");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn missing_fields_use_defaults() {
        let text = "[[folders]]\npath = '{Downloads}'\nmode = 'automatic'\n\n[[folders]]\npath = 'E:\\Inbox'\n";
        let c = Config::parse(text).unwrap();
        assert_eq!(c.settings, Settings::default());
        assert_eq!(c.rules, rules::default_rules());
        assert_eq!(c.folders.len(), 2);
        assert_eq!(c.folders[0].mode, Mode::Automatic);
        assert_eq!(c.folders[1].path, PathSpec::Absolute("E:\\Inbox".into()));
        assert_eq!((c.folders[1].mode, c.folders[1].subfolders, c.folders[1].added_at), (Mode::Manual, false, 0));

        let c = Config::parse("[settings]\nstable_secs = 3\n").unwrap();
        assert_eq!(c.settings.stable_secs, 3);
        assert_eq!(c.settings.journal_days, 30);
    }
}
