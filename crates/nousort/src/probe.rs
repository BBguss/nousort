//! One file as the rules see it. What costs another read of the file (where it
//! was downloaded from, when a photo was taken) is read once, and only when a
//! rule asks for it.

use std::cell::OnceCell;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::core::{classify, exif, source, DateTime, FileFacts, PathSpec, Probe, Source, Subject};
use crate::{fsops, localtime};

/// Reads what the rules ask for from the file at `path`.
pub struct FsProbe {
    path: PathBuf,
    source: OnceCell<Option<Source>>,
    taken: OnceCell<Option<DateTime>>,
}

impl FsProbe {
    pub fn new(path: &Path) -> FsProbe {
        FsProbe { path: path.to_path_buf(), source: OnceCell::new(), taken: OnceCell::new() }
    }
}

/// The hosts in the file's download note, if it has one. The note itself
/// (full addresses) is never logged or kept.
fn read_source(path: &Path) -> Option<Source> {
    let mut stream: OsString = fsops::verbatim(path).into_os_string();
    stream.push(":Zone.Identifier");
    let mut bytes = Vec::new();
    File::open(stream).ok()?.take(source::MAX_ZONE as u64).read_to_end(&mut bytes).ok()?;
    source::parse_zone(&bytes)
}

fn read_taken(path: &Path) -> Option<DateTime> {
    let name = path.file_name()?.to_string_lossy();
    let ext = classify::extension(&name)?;
    if !exif::EXTS.iter().any(|e| e.eq_ignore_ascii_case(ext)) {
        return None;
    }
    // Never download a cloud file only to look at its date.
    if fsops::attrs(path).ok()?.offline_placeholder {
        return None;
    }
    exif::taken(&mut BufReader::new(File::open(fsops::verbatim(path)).ok()?))
}

impl Probe for FsProbe {
    fn local(&self, unix: i64) -> DateTime {
        localtime::local(unix)
    }

    fn source(&self) -> Option<Source> {
        self.source.get_or_init(|| read_source(&self.path)).clone()
    }

    fn taken(&self) -> Option<DateTime> {
        *self.taken.get_or_init(|| read_taken(&self.path))
    }
}

/// Everything about one file that [`Subject`] borrows.
pub struct Look {
    name: String,
    size: u64,
    modified: i64,
    created: Option<i64>,
    folder: Option<PathSpec>,
    now: i64,
    probe: FsProbe,
}

impl Look {
    /// `folder`: the watched folder it belongs to, as the settings name it.
    pub fn new(path: &Path, size: u64, modified: i64, folder: Option<PathSpec>, now: i64) -> Look {
        let created = fs::metadata(fsops::verbatim(path)).and_then(|m| m.created()).ok();
        Look {
            name: path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            size,
            modified,
            created: created.and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64),
            folder,
            now,
            probe: FsProbe::new(path),
        }
    }

    pub fn facts(&self) -> FileFacts<'_> {
        FileFacts { name: &self.name, size: self.size, modified: self.modified }
    }

    pub fn subject(&self) -> Subject<'_> {
        Subject {
            file: self.facts(),
            created: self.created,
            now: self.now,
            folder: self.folder.as_ref(),
            probe: &self.probe,
        }
    }

    pub fn path(&self) -> &Path {
        &self.probe.path
    }

    /// Creation time, or the last change when Windows does not tell.
    pub fn created(&self) -> i64 {
        self.created.unwrap_or(self.modified)
    }
}
