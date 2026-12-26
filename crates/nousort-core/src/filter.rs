//! Which files the watcher must leave alone (pipeline step 2, "Filter").
//!
//! Paths are handled as text split on both `\` and `/`, compared without regard
//! to ASCII case, so Windows paths behave the same when tested on Linux.

use std::path::{Path, PathBuf};

use crate::config::Settings;

/// What the platform side knows about a directory entry.
#[derive(Debug, Clone, Copy)]
pub struct EntryFacts<'a> {
    pub path: &'a Path,
    pub hidden: bool,
    pub system: bool,
    /// Cloud placeholder (`FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS` / offline).
    pub offline_placeholder: bool,
}

/// Why a file is skipped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Skip {
    HiddenOrSystem,
    /// Always-skipped extension (or `desktop.ini` / `.lnk`).
    Extension,
    CloudPlaceholder,
    /// Inside the project rooted at this directory.
    ProjectFolder(PathBuf),
    /// Inside a system/profile internal folder such as `AppData`.
    Excluded,
    /// The file is in (or under) a rule destination.
    InsideDestination,
    /// Inside a folder whose name starts with `.`.
    Dotfolder,
}

/// Folder names never descended into, whatever the settings say: profile
/// internals and the operating system's own folders.
pub const EXCLUDED_DIRS: &[&str] = &[
    "AppData",
    "Windows",
    "Windows.old",
    "Program Files",
    "Program Files (x86)",
    "ProgramData",
    "$Recycle.Bin",
    "System Volume Information",
];

/// Is `name` one of [`EXCLUDED_DIRS`] (ignoring case)?
pub fn is_excluded_dir(name: &str) -> bool {
    EXCLUDED_DIRS.iter().any(|x| eq_ci(x, name))
}

fn is_sep(c: char) -> bool {
    c == '\\' || c == '/'
}

/// Non-empty components of a path, split on either separator.
fn components(s: &str) -> Vec<&str> {
    s.split(is_sep).filter(|c| !c.is_empty()).collect()
}

/// Same name ignoring case (Unicode lowercase, close to NTFS behaviour).
fn eq_ci(a: &str, b: &str) -> bool {
    a == b || a.to_lowercase() == b.to_lowercase()
}

/// Do the component lists match from the start, ignoring case?
fn starts_with_ci(path: &[&str], prefix: &[&str]) -> bool {
    prefix.len() <= path.len() && prefix.iter().zip(path).all(|(a, b)| eq_ci(a, b))
}

/// Byte length of a Win32 verbatim prefix to ignore when comparing paths:
/// `\\?\C:\x` → 4 (leaves `C:\x`), `\\?\UNC\srv\share` → 7 (leaves
/// `\srv\share`). The prefix is kept in paths handed to callbacks.
fn verbatim_prefix_len(s: &str) -> usize {
    let b = s.as_bytes();
    let sep = |c: u8| c == b'\\' || c == b'/';
    if b.len() >= 4 && sep(b[0]) && sep(b[1]) && b[2] == b'?' && sep(b[3]) {
        if b.len() >= 8 && b[4..7].eq_ignore_ascii_case(b"UNC") && sep(b[7]) {
            return 7;
        }
        return 4;
    }
    0
}

/// The path text with any verbatim prefix removed.
fn normalized(s: &str) -> &str {
    &s[verbatim_prefix_len(s)..]
}

/// Byte offsets just past each directory component of `s` (the end of every
/// proper ancestor), outermost first. `C:\a\b.txt` → ends of `C:` and `C:\a`.
fn ancestor_ends(s: &str) -> Vec<usize> {
    let mut ends = Vec::new();
    let mut in_comp = false;
    let mut comp_end = 0;
    for (i, c) in s.char_indices() {
        if is_sep(c) {
            if in_comp {
                ends.push(comp_end);
            }
            in_comp = false;
        } else {
            in_comp = true;
            comp_end = i + c.len_utf8();
        }
    }
    ends
}

fn file_name(s: &str) -> &str {
    s.rsplit(is_sep).next().unwrap_or(s)
}

/// Decide whether the watcher must leave the file alone.
///
/// Checks, in order: attributes, placeholder, extension (plus `desktop.ini` and
/// `.lnk` always). Then, only for files under `watch_root` (verbatim `\\?\`
/// prefixes ignored on either side): rule destinations strictly below the root,
/// and every ancestor directory strictly below the root (outermost first) for
/// dot-prefixed names, `AppData`, and project roots (only when
/// `s.skip_projects`). Folders at or above the root are never judged.
pub fn should_skip(
    e: &EntryFacts,
    s: &Settings,
    is_project_root: &dyn Fn(&Path) -> bool,
    destinations: &[PathBuf],
    watch_root: &Path,
) -> Option<Skip> {
    if e.hidden || e.system {
        return Some(Skip::HiddenOrSystem);
    }
    if e.offline_placeholder {
        return Some(Skip::CloudPlaceholder);
    }
    let text = e.path.to_string_lossy();
    let name = file_name(&text);
    let ext = crate::classify::extension(name);
    let always = name.eq_ignore_ascii_case("desktop.ini") || ext.is_some_and(|x| x.eq_ignore_ascii_case("lnk"));
    let listed = ext.is_some_and(|x| s.skip_exts.iter().any(|k| k.trim_start_matches('.').eq_ignore_ascii_case(x)));
    if always || listed {
        return Some(Skip::Extension);
    }

    let skip_prefix = verbatim_prefix_len(&text);
    let plain = &text[skip_prefix..];
    let comps = components(plain);
    let root = watch_root.to_string_lossy();
    let root_comps = components(normalized(&root));
    if !starts_with_ci(&comps, &root_comps) {
        // Not under the watch root: never judge folders above it.
        return None;
    }

    // Only destinations strictly below the root count; one at or above the
    // root would otherwise swallow the whole watched folder.
    if destinations.iter().any(|d| {
        let d = d.to_string_lossy();
        let dc = components(normalized(&d));
        dc.len() > root_comps.len() && starts_with_ci(&dc, &root_comps) && starts_with_ci(&comps, &dc)
    }) {
        return Some(Skip::InsideDestination);
    }

    // Ancestors strictly between the watch root and the file.
    for end in ancestor_ends(plain).into_iter().skip(root_comps.len()) {
        let dir = &text[..skip_prefix + end];
        let dir_name = file_name(dir);
        if dir_name.starts_with('.') {
            return Some(Skip::Dotfolder);
        }
        if is_excluded_dir(dir_name) {
            return Some(Skip::Excluded);
        }
        if s.skip_projects && is_project_root(Path::new(dir)) {
            return Some(Skip::ProjectFolder(PathBuf::from(dir)));
        }
    }
    None
}

/// Is `path`, in the watched folder `root`, a link (junction, symbolic link), or
/// in a folder that is one? What is there belongs to another place. `is_link`
/// is asked about each folder below the root and about `path`, outermost first;
/// the root itself may be a link, since the user chose it.
pub fn behind_link(root: &Path, path: &Path, is_link: &dyn Fn(&Path) -> bool) -> bool {
    let text = path.to_string_lossy();
    let prefix = verbatim_prefix_len(&text);
    let plain = &text[prefix..];
    let root = root.to_string_lossy();
    let root = components(normalized(&root));
    if !starts_with_ci(&components(plain), &root) {
        return false;
    }
    let ends = ancestor_ends(plain).into_iter().chain([plain.trim_end_matches(is_sep).len()]);
    ends.skip(root.len()).any(|end| is_link(Path::new(&text[..prefix + end])))
}

/// Real locations [`watch_problem`] compares with.
#[derive(Debug, Clone, Default)]
pub struct Places {
    /// The user's folder (`C:\Users\me`).
    pub profile: PathBuf,
    /// Downloads, Desktop, …: a project marker in one of these was dropped
    /// there and does not make it a project.
    pub known: Vec<PathBuf>,
    /// Windows, Program Files, ProgramData, wherever they are.
    pub system: Vec<PathBuf>,
}

/// Why a folder must not be watched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchProblem {
    WholeDrive,
    /// The user's folder, or one above it.
    UserFolder,
    /// A folder of the system or of programs, or inside one.
    SystemFolder,
    /// In the project rooted at this folder (or that folder itself).
    Project(PathBuf),
}

/// May `path` become a watched folder? A drive or share root, the user's whole
/// folder and everything in system, program and `AppData` folders may not, and
/// neither may project folders (`is_project_root`; pass `|_| false` when the
/// user turned that protection off). Folders above the user's folder and the
/// user's own standard folders are never taken for a project.
pub fn watch_problem(path: &Path, places: &Places, is_project_root: &dyn Fn(&Path) -> bool) -> Option<WatchProblem> {
    let text = path.to_string_lossy();
    let prefix = verbatim_prefix_len(&text);
    let plain = &text[prefix..];
    let comps = components(plain);
    // `\\server\share` is a root like `C:\`.
    let unc = prefix == 7 || (prefix == 0 && plain.chars().take_while(|&c| is_sep(c)).count() >= 2);
    let root_len = if unc { 2 } else { 1 };
    if comps.len() <= root_len {
        return Some(WatchProblem::WholeDrive);
    }
    let place = |p: &Path| p.to_string_lossy().into_owned();
    let profile = place(&places.profile);
    let profile = components(normalized(&profile));
    if !profile.is_empty() && starts_with_ci(&profile, &comps) {
        return Some(WatchProblem::UserFolder);
    }
    let in_system = places.system.iter().any(|s| {
        let s = place(s);
        let s = components(normalized(&s));
        !s.is_empty() && starts_with_ci(&comps, &s)
    });
    if in_system || is_excluded_dir(comps[root_len]) || comps.iter().any(|c| eq_ci(c, "AppData")) {
        return Some(WatchProblem::SystemFolder);
    }
    let above = if starts_with_ci(&comps, &profile) { profile.len().max(root_len) } else { root_len };
    let ends = ancestor_ends(plain).into_iter().chain([plain.trim_end_matches(is_sep).len()]);
    for end in ends.skip(above) {
        let dir = Path::new(&text[..prefix + end]);
        let is_known = places.known.iter().any(|k| {
            let (k, d) = (place(k), place(dir));
            let (k, d) = (components(normalized(&k)), components(normalized(&d)));
            k.len() == d.len() && starts_with_ci(&k, &d)
        });
        if !is_known && is_project_root(dir) {
            return Some(WatchProblem::Project(dir.to_path_buf()));
        }
    }
    None
}

/// Does a directory holding `entries` (names only) count as a project root?
/// Markers may use `*` / `?` globs (`*.sln`); matching ignores case.
pub fn is_project_dir(entries: &[String], markers: &[String]) -> bool {
    let markers: Vec<Vec<char>> = markers.iter().map(|m| m.to_lowercase().chars().collect()).collect();
    entries.iter().any(|e| {
        let e: Vec<char> = e.to_lowercase().chars().collect();
        markers.iter().any(|m| crate::rules::glob_match(m, &e))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(p: &str) -> EntryFacts<'_> {
        EntryFacts { path: Path::new(p), hidden: false, system: false, offline_placeholder: false }
    }

    fn skip(p: &str, project: &dyn Fn(&Path) -> bool, dests: &[PathBuf], root: &str) -> Option<Skip> {
        should_skip(&facts(p), &Settings::default(), project, dests, Path::new(root))
    }

    fn no_project(_: &Path) -> bool {
        false
    }

    #[test]
    fn links_in_a_watched_folder_lead_out_of_it() {
        // A junction `In\Link` to another folder, and a link to a file.
        let behind = |root: &str, path: &str| {
            behind_link(Path::new(root), Path::new(path), &|p| {
                [r"C:\In", r"C:\In\Link", r"c:\in\link", r"\\?\C:\In\Link", r"C:\In\a\note.txt", r"\\nas\s\in\Link"].iter().any(|l| p == Path::new(l))
            })
        };
        assert!(behind(r"C:\In", r"C:\In\Link"), "the link itself");
        assert!(behind(r"C:\In", r"C:\In\Link\note.txt"), "a file whose folder is a link");
        assert!(behind(r"C:\In", r"C:\In\Link\deep\er\note.txt"));
        assert!(behind(r"C:\IN\", r"c:\in\link\note.txt"));
        assert!(behind(r"C:\In", r"C:\In\a\note.txt"), "a link to a file");
        assert!(behind(r"C:\In", r"\\?\C:\In\Link\note.txt"));
        assert!(behind(r"\\nas\s\in", r"\\nas\s\in\Link\x"));
        // The watched folder may be a link itself: the user chose it.
        assert!(!behind(r"C:\In", r"C:\In\note.txt"));
        assert!(!behind(r"C:\In", r"C:\In\a\b\note.txt"));
        assert!(!behind(r"C:\In\Link", r"C:\In\Link\note.txt"));
        assert!(!behind(r"C:\In", r"C:\Other\note.txt"), "not in it at all");
        assert!(!behind(r"C:\In", r"C:\In"));
    }

    #[test]
    fn unsafe_folders_are_not_watched() {
        let places = Places {
            profile: r"C:\Users\me".into(),
            known: vec![r"C:\Users\me\Downloads".into(), r"D:\OneDrive\Desktop".into()],
            system: vec![r"C:\Windows".into(), r"E:\Apps\Program Files".into()],
        };
        let is_project = |d: &Path| {
            [r"C:\", r"C:\Users", r"C:\Users\me", r"C:\Users\me\Downloads", r"C:\Users\me\code\app", r"D:\OneDrive\Desktop", r"D:\work\site"]
                .iter()
                .any(|p| Path::new(p) == d)
        };
        let check = |p: &str| watch_problem(Path::new(p), &places, &is_project);
        use WatchProblem::*;
        for p in [r"C:\", "C:", r"D:\", r"\\?\D:\", r"\\nas\share", r"\\nas\share\", r"\\?\UNC\nas\share", ""] {
            assert_eq!(check(p), Some(WholeDrive), "{p}");
        }
        for p in [r"c:\users\ME\", r"C:\Users", r"\\?\C:\Users\me"] {
            assert_eq!(check(p), Some(UserFolder), "{p}");
        }
        for p in [
            r"C:\WINDOWS",
            r"C:\Windows\Temp",
            r"D:\Windows.old\Users",
            r"C:\Program Files (x86)\Tool",
            r"C:\ProgramData\x",
            r"D:\$RECYCLE.BIN\S-1-5",
            r"D:\System Volume Information",
            r"C:\Users\me\AppData\Local\Temp",
            r"C:\Users\other\appdata",
            r"E:\Apps\Program Files\Tool",
        ] {
            assert_eq!(check(p), Some(SystemFolder), "{p}");
        }
        let project = |p: &str| Some(Project(PathBuf::from(p)));
        assert_eq!(check(r"C:\Users\me\code\app"), project(r"C:\Users\me\code\app"));
        assert_eq!(check(r"C:\Users\me\code\app\"), project(r"C:\Users\me\code\app"));
        assert_eq!(check(r"D:\work\site\public\img"), project(r"D:\work\site"));
        assert_eq!(check(r"\\?\D:\work\site\a"), None, "the test's own list has no such spelling");
        // `.vscode` in the user folder, a package.json saved to Downloads, …
        for p in [
            r"C:\Users\me\Downloads",
            r"C:\Users\me\Downloads\in",
            r"C:\Users\me\code",
            r"D:\OneDrive\Desktop",
            r"D:\Backup\Windows",
            r"C:\WindowsApps-not-really",
            r"\\nas\share\inbox",
        ] {
            assert_eq!(check(p), None, "{p}");
        }
        // Protection off.
        assert_eq!(watch_problem(Path::new(r"D:\work\site"), &places, &|_| false), None);
    }

    #[test]
    fn crdownload_skipped() {
        assert_eq!(skip(r"C:\Users\u\Downloads\big.iso.crdownload", &no_project, &[], r"C:\Users\u\Downloads"), Some(Skip::Extension));
        assert_eq!(skip(r"C:\Users\u\Downloads\BIG.PART", &no_project, &[], r"C:\Users\u\Downloads"), Some(Skip::Extension));
        assert_eq!(skip(r"C:\Users\u\Downloads\photo.png", &no_project, &[], r"C:\Users\u\Downloads"), None);
    }

    #[test]
    fn desktop_ini_and_lnk_always_skipped() {
        let mut s = Settings::default();
        s.skip_exts.clear();
        let root = Path::new(r"C:\Users\u\Desktop");
        for p in [r"C:\Users\u\Desktop\desktop.ini", r"C:\Users\u\Desktop\App.lnk"] {
            assert_eq!(should_skip(&facts(p), &s, &no_project, &[], root), Some(Skip::Extension), "{p}");
        }
    }

    #[test]
    fn attributes_and_placeholders_skipped() {
        let s = Settings::default();
        let root = Path::new(r"C:\dl");
        let mut f = facts(r"C:\dl\a.png");
        f.hidden = true;
        assert_eq!(should_skip(&f, &s, &no_project, &[], root), Some(Skip::HiddenOrSystem));
        let mut f = facts(r"C:\dl\a.png");
        f.system = true;
        assert_eq!(should_skip(&f, &s, &no_project, &[], root), Some(Skip::HiddenOrSystem));
        let mut f = facts(r"C:\dl\a.png");
        f.offline_placeholder = true;
        assert_eq!(should_skip(&f, &s, &no_project, &[], root), Some(Skip::CloudPlaceholder));
    }

    #[test]
    fn inside_git_project_skipped() {
        let project = |p: &Path| p == Path::new(r"C:\dl\site");
        assert_eq!(
            skip(r"C:\dl\site\src\a.png", &project, &[], r"C:\dl"),
            Some(Skip::ProjectFolder(PathBuf::from(r"C:\dl\site")))
        );
        assert_eq!(skip(r"C:\dl\other\a.png", &project, &[], r"C:\dl"), None);
    }

    #[test]
    fn watch_root_itself_not_checked_as_project() {
        let project = |p: &Path| p == Path::new(r"C:\dl");
        assert_eq!(skip(r"C:\dl\a.png", &project, &[], r"C:\dl"), None);
    }

    #[test]
    fn project_check_follows_setting() {
        let s = Settings { skip_projects: false, ..Settings::default() };
        let project = |_: &Path| true;
        assert_eq!(should_skip(&facts(r"C:\dl\site\a.png"), &s, &project, &[], Path::new(r"C:\dl")), None);
    }

    #[test]
    fn inside_destination_skipped() {
        let dests = vec![PathBuf::from(r"C:\Users\u\Downloads\Installers"), PathBuf::from(r"C:\Users\u\Pictures")];
        let root = r"C:\Users\u\Downloads";
        assert_eq!(skip(r"C:\Users\u\Downloads\Installers\x.exe", &no_project, &dests, root), Some(Skip::InsideDestination));
        assert_eq!(skip(r"c:\users\u\downloads\installers\sub\x.exe", &no_project, &dests, root), Some(Skip::InsideDestination));
        assert_eq!(skip(r"C:\Users\u\Downloads\InstallersOld\x.exe", &no_project, &dests, root), None);
        assert_eq!(skip(r"C:\Users\u\Downloads\x.exe", &no_project, &dests, root), None);
    }

    #[test]
    fn destination_at_or_above_root_not_skipped() {
        assert_eq!(skip(r"C:\dl\a.png", &no_project, &[PathBuf::from(r"C:\dl")], r"C:\dl"), None);
        let docs = [PathBuf::from(r"C:\Users\u\Documents")];
        assert_eq!(skip(r"C:\Users\u\Documents\Inbox\a.pdf", &no_project, &docs, r"C:\Users\u\Documents\Inbox"), None);
    }

    #[test]
    fn verbatim_prefix_ignored_and_parents_of_root_never_checked() {
        let project = |p: &Path| {
            let t = p.to_string_lossy();
            t == r"C:\Users\u" || t == r"\\?\C:\Users\u"
        };
        let root = r"C:\Users\u\Downloads";
        assert_eq!(skip(r"\\?\C:\Users\u\Downloads\a.png", &project, &[], root), None);
        assert_eq!(skip(r"C:\Users\u\Downloads\a.png", &project, &[], r"\\?\C:\Users\u\Downloads"), None);
        // A file outside the root is not judged by the root's parents.
        assert_eq!(skip(r"C:\Users\u\Other\a.png", &project, &[], root), None);
        // Inside the root the verbatim prefix is kept in the callback path.
        let inner = |p: &Path| p.to_string_lossy() == r"\\?\C:\Users\u\Downloads\site";
        assert_eq!(
            skip(r"\\?\C:\Users\u\Downloads\site\a.png", &inner, &[], root),
            Some(Skip::ProjectFolder(PathBuf::from(r"\\?\C:\Users\u\Downloads\site")))
        );
        // UNC verbatim form against a plain UNC root and destination.
        let dests = [PathBuf::from(r"\\srv\share\dl\Installers")];
        assert_eq!(
            skip(r"\\?\UNC\srv\share\dl\Installers\x.exe", &no_project, &dests, r"\\srv\share\dl"),
            Some(Skip::InsideDestination)
        );
    }

    #[test]
    fn unicode_case_insensitive_components() {
        let dests = [PathBuf::from(r"C:\dl\ÉTÉ")];
        assert_eq!(skip(r"C:\DL\été\a.png", &no_project, &dests, r"C:\dl"), Some(Skip::InsideDestination));
        assert_eq!(skip(r"C:\Users\u\APPDATA\x\a.png", &no_project, &[], r"C:\Users\u"), Some(Skip::Excluded));
    }

    #[test]
    fn dotfolder_skipped() {
        assert_eq!(skip(r"C:\dl\.cache\a.png", &no_project, &[], r"C:\dl"), Some(Skip::Dotfolder));
        assert_eq!(skip(r"C:\dl\x\.git\objects\a.png", &no_project, &[], r"C:\dl"), Some(Skip::Dotfolder));
        // A dot in the watch root itself does not count.
        assert_eq!(skip(r"C:\Users\u\.dl\a.png", &no_project, &[], r"C:\Users\u\.dl"), None);
    }

    #[test]
    fn appdata_excluded() {
        assert_eq!(skip(r"C:\Users\u\AppData\Local\a.png", &no_project, &[], r"C:\Users\u"), Some(Skip::Excluded));
    }

    #[test]
    fn system_folders_excluded() {
        for d in ["Windows", "Windows.old", "Program Files", "program files (x86)", "ProgramData", "$Recycle.Bin", "System Volume Information"] {
            let p = format!(r"D:\stuff\{d}\x\a.png");
            assert_eq!(skip(&p, &no_project, &[], r"D:\stuff"), Some(Skip::Excluded), "{d}");
        }
        assert!(is_excluded_dir("WINDOWS"));
        assert!(!is_excluded_dir("Windows Stuff"));
    }

    #[test]
    fn project_dir_markers() {
        let markers = Settings::default().project_markers;
        let e = |names: &[&str]| names.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(is_project_dir(&e(&["src", ".git"]), &markers));
        assert!(is_project_dir(&e(&["App.SLN"]), &markers));
        assert!(is_project_dir(&e(&["lib.csproj", "x.cs"]), &markers));
        assert!(!is_project_dir(&e(&["photo.png", "notes.txt"]), &markers));
        assert!(!is_project_dir(&e(&["sln"]), &markers));
    }
}
