//! Everything a rule may look at in one file. Name, size and times are always
//! at hand; what costs another read of the file (download source, date taken)
//! is asked for only when a rule needs it.

use crate::calendar::DateTime;
use crate::paths::PathSpec;
use crate::rules::FileFacts;
use crate::source::Source;

/// What the platform side finds out on request.
pub trait Probe {
    /// The local calendar date and time of a unix timestamp.
    fn local(&self, unix: i64) -> DateTime {
        DateTime::utc(unix)
    }

    /// Where the file was downloaded from, if Windows noted it.
    fn source(&self) -> Option<Source> {
        None
    }

    /// When a photo was taken, from the file itself ([`crate::exif::taken`]).
    fn taken(&self) -> Option<DateTime> {
        None
    }
}

/// Knows nothing beyond the file's name, size and times (dates in UTC).
#[derive(Debug, Clone, Copy, Default)]
pub struct NoProbe;

impl Probe for NoProbe {}

/// One file as the rules see it.
#[derive(Clone, Copy)]
pub struct Subject<'a> {
    pub file: FileFacts<'a>,
    /// Creation time, unix seconds, when known.
    pub created: Option<i64>,
    pub now: i64,
    /// The watched folder the file belongs to, as the settings name it.
    pub folder: Option<&'a PathSpec>,
    pub probe: &'a dyn Probe,
}

impl<'a> Subject<'a> {
    /// The date behind `{taken:…}`: from the photo itself, else a date in the
    /// file name (messengers strip the photo data), else the last change.
    pub fn taken(&self) -> DateTime {
        self.probe
            .taken()
            .or_else(|| crate::exif::date_in_name(self.file.name))
            .unwrap_or_else(|| self.probe.local(self.file.modified))
    }

    /// A file known by name, size and write time only.
    pub fn plain(file: FileFacts<'a>, probe: &'a dyn Probe) -> Subject<'a> {
        Subject { file, created: None, now: file.modified, folder: None, probe }
    }
}
