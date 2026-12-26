//! Looks through folders the user points at: which files are the largest, and
//! which folders hold nothing. Only reads; removing something is up to the
//! engine, after the user said so.

use std::collections::HashMap;
use std::fs;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};

use serde::Serialize;
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_SYSTEM,
};

use crate::core::biggest::{BigFile, Biggest};
use crate::core::empty::{self, EmptyFolder, Node, NodeKind, Protect, Tree};
use crate::core::{self, tr, Category, Config, KnownFolder, PathSpec, Places, Settings, WatchProblem};
use crate::{fsops, known, paths, scan};

/// The folders of Windows and the user that need care.
pub fn places() -> Places {
    let system = ["WINDIR", "ProgramFiles", "ProgramFiles(x86)", "ProgramW6432", "ProgramData"];
    Places {
        profile: known::folder(KnownFolder::Profile),
        known: KnownFolder::ALL.into_iter().filter(|k| *k != KnownFolder::Profile).map(known::folder).collect(),
        system: system.iter().filter_map(std::env::var_os).map(PathBuf::from).collect(),
    }
}

/// Why `path` must not be sorted, if it must not.
pub fn watch_problem(path: &Path, s: &Settings) -> Option<WatchProblem> {
    let is_project = |d: &Path| s.skip_projects && fsops::is_project_root(d, &s.project_markers);
    core::watch_problem(path, &places(), &is_project)
}

/// Why nousort leaves the files in `folder` alone, even when asked, if it does.
pub fn off_limits(folder: &Path, s: &Settings) -> Option<String> {
    if folder.components().any(|c| c.as_os_str().to_string_lossy().starts_with('.')) {
        return Some(tr!("In a folder whose name starts with a dot", "Di dalam folder yang namanya diawali titik"));
    }
    match watch_problem(folder, s)? {
        WatchProblem::SystemFolder => {
            Some(tr!("Belongs to Windows or to installed programs", "Milik Windows atau program yang terpasang"))
        }
        WatchProblem::Project(root) => Some(tr!("In the project folder {}", "Di dalam folder proyek {}", root.display())),
        WatchProblem::WholeDrive | WatchProblem::UserFolder => None, // only the files directly in it
    }
}

/// Why nousort never removes the file at `path`, wherever it is.
pub fn not_an_ordinary_file(path: &Path, protect: &Protect) -> Option<String> {
    let Ok(meta) = fs::symlink_metadata(fsops::verbatim(path)) else {
        return Some(tr!("File is gone", "File sudah tidak ada"));
    };
    if meta.file_type().is_symlink() {
        return Some(tr!("Links are left alone", "Tautan dibiarkan"));
    }
    if !meta.is_file() {
        return Some(tr!("Not a file", "Bukan file"));
    }
    match fsops::attrs(path) {
        Err(e) => return Some(e.to_string()),
        Ok(a) if a.hidden || a.system => return Some(tr!("A hidden or system file", "File tersembunyi atau file sistem")),
        Ok(a) if a.offline_placeholder => {
            return Some(tr!("Only in the cloud, not on this PC", "Hanya ada di cloud, belum di PC ini"));
        }
        Ok(_) => {}
    }
    protect.covers(path).then(|| tr!("Windows, a program or nousort needs it", "Dibutuhkan Windows, program, atau nousort"))
}

// ---------------------------------------------------------------- largest files

#[derive(Debug, Clone, Default)]
pub struct LargeQuery {
    /// Files to list.
    pub limit: usize,
    pub min_size: u64,
    pub category: Option<Category>,
}

#[derive(Debug, Clone, Serialize)]
pub struct LargeFile {
    #[serde(flatten)]
    pub file: BigFile,
    pub category: Option<Category>,
    /// Why nousort would not remove it, if it would not.
    pub stays: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct LargeFiles {
    /// Largest first.
    pub files: Vec<LargeFile>,
    /// All files at or over the smallest size, listed or not, and their bytes.
    pub count: usize,
    pub bytes: u64,
    /// Stopped before every folder was looked at.
    pub partial: bool,
}

/// The largest files below `root`. Leaves out what the duplicate scan leaves
/// out: hidden and system folders, links, files that are only in the cloud,
/// and project folders if the settings say so.
pub fn largest(root: &Path, q: &LargeQuery, config: &Config, stop: &dyn Fn() -> bool) -> LargeFiles {
    let s = &config.settings;
    let mut top = Biggest::new(q.limit, q.min_size, q.category);
    let mut stack = vec![fsops::canonical(root)];
    let mut partial = false;
    while let Some(dir) = stack.pop() {
        if stop() {
            partial = true;
            break;
        }
        let found = scan::list(&dir, &s.scan_exclusions);
        if s.skip_projects && core::is_project_dir(&found.names, &s.project_markers) {
            continue;
        }
        for f in found.files {
            top.push(BigFile { size: f.size, path: f.path, modified: f.modified });
        }
        stack.extend(found.dirs);
    }
    let (count, bytes) = (top.count, top.bytes);
    let protect = protection(config, &known::folder);
    let mut places: HashMap<PathBuf, Option<String>> = HashMap::new();
    let row = |file: BigFile| {
        let dir = file.path.parent().unwrap_or(&file.path).to_path_buf();
        let place = places.entry(dir).or_insert_with_key(|d| off_limits(d, s));
        let stays = not_an_ordinary_file(&file.path, &protect).or_else(|| place.clone());
        LargeFile { category: file.category(), stays, file }
    };
    let files = top.into_files().into_iter().map(row).collect();
    LargeFiles { files, count, bytes, partial }
}

// ---------------------------------------------------------------- empty folders

/// The folders on the disk.
pub struct Disk;

impl Tree for Disk {
    fn list(&self, dir: &Path) -> Option<Vec<Node>> {
        let mut out = Vec::new();
        for e in fs::read_dir(fsops::verbatim(dir)).ok()? {
            let e = e.ok()?;
            let a = e.metadata().ok()?.file_attributes();
            let has = |flag: u32| a & flag != 0;
            let kind = if !has(FILE_ATTRIBUTE_DIRECTORY.0) || has(FILE_ATTRIBUTE_REPARSE_POINT.0) {
                NodeKind::Other
            } else if has(FILE_ATTRIBUTE_HIDDEN.0 | FILE_ATTRIBUTE_SYSTEM.0) {
                NodeKind::SpecialDir
            } else {
                NodeKind::Dir
            };
            out.push(Node { name: e.file_name().to_string_lossy().into_owned(), kind });
        }
        Some(out)
    }
}

/// What is never offered as an empty folder: the folders of Windows and of the
/// user's profile, the watched folders and the destinations of the rules.
pub fn protection(config: &Config, known: &dyn Fn(KnownFolder) -> PathBuf) -> Protect {
    let mut out = Protect::new(&config.settings.project_markers);
    let places = places();
    for p in &places.system {
        out.tree(p);
    }
    out.tree(&places.profile.join("AppData"));
    out.tree(&paths::config_dir());
    out.tree(&paths::local_dir());
    for p in places.known.iter().chain([&places.profile]).chain(&known::special()) {
        out.folder(&fsops::canonical(p));
    }
    let specs = config.folders.iter().map(|f| &f.path).chain(config.rules.iter().filter_map(|r| r.dest.as_ref()));
    for p in specs.map(|s| before_tokens(s, known)) {
        out.folder(&p);
    }
    out
}

/// The folder of `spec`, up to its first token.
fn before_tokens(spec: &PathSpec, known: &dyn Fn(KnownFolder) -> PathBuf) -> PathBuf {
    let full = spec.resolve(known);
    fsops::canonical(&full.components().take_while(|c| !c.as_os_str().to_string_lossy().contains('{')).collect::<PathBuf>())
}

#[derive(Debug, Clone, Serialize)]
pub struct EmptyFolders {
    pub folders: Vec<EmptyFolder>,
    /// Stopped before every folder was looked at.
    pub partial: bool,
}

/// The empty folders below `root` that may be removed.
pub fn empty(root: &Path, config: &Config, stop: &dyn Fn() -> bool) -> EmptyFolders {
    let protect = protection(config, &known::folder);
    let folders = empty::find(&Disk, &fsops::canonical(root), &protect, stop);
    EmptyFolders { folders, partial: stop() }
}
