//! "Sort these files": the list of paths another nousort process (Explorer
//! menu, command line, drop) hands to the running app, or keeps when that one is
//! about to quit.

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::tr;

/// Longest message and longest list accepted.
pub const MAX_BYTES: usize = 1 << 20;
pub const MAX_PATHS: usize = 2_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Request {
    sort: Vec<String>,
}

/// Split `paths` into messages within the limits. Paths that are not valid
/// Unicode or not absolute are left out.
pub fn encode(paths: &[PathBuf]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let mut part = Request { sort: Vec::new() };
    let mut bytes = 0;
    let mut flush = |part: &mut Request| {
        if !part.sort.is_empty() {
            out.extend(serde_json::to_vec(part));
            part.sort.clear();
        }
    };
    for p in paths.iter().filter_map(|p| p.to_str()).filter(|p| is_full(p)) {
        // JSON at worst writes six bytes for one.
        let cost = p.len() * 6 + 3;
        if part.sort.len() == MAX_PATHS || bytes + cost > MAX_BYTES - 64 {
            flush(&mut part);
            bytes = 0;
        }
        bytes += cost;
        part.sort.push(p.to_string());
    }
    flush(&mut part);
    out
}

/// Why `n` files and folders are too many to take at once, if they are.
pub fn too_many(n: usize) -> Option<String> {
    (n > MAX_PATHS).then(|| {
        tr!(
            "{} files are too many at once. Take up to {}, or the folder they are in.",
            "{} file terlalu banyak sekaligus. Ambil paling banyak {}, atau foldernya saja.",
            n,
            MAX_PATHS
        )
    })
}

/// The paths of a message; `None` for anything that is not one.
pub fn decode(bytes: &[u8]) -> Option<Vec<PathBuf>> {
    if bytes.len() > MAX_BYTES {
        return None;
    }
    let r: Request = serde_json::from_slice(bytes).ok()?;
    let good = !r.sort.is_empty() && r.sort.len() <= MAX_PATHS && r.sort.iter().all(|p| is_full(p));
    good.then(|| r.sort.into_iter().map(PathBuf::from).collect())
}

/// `C:\…` or `\\server\…`, without `..`. Not `\\.\…` or `\\?\…`: these are other
/// names for places that are protected under their usual one.
fn is_full(p: &str) -> bool {
    let b = p.as_bytes();
    let drive = b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/');
    let server = |s: &str| s.contains(|c| !matches!(c, '.' | '?' | ' '));
    let share = p.starts_with(r"\\") && b.len() > 4 && p[2..].split(['\\', '/']).next().is_some_and(server);
    (drive || share) && !p.contains('\0') && !p.split(['\\', '/']).any(|c| c == "..")
}

/// What became of messages for the running nousort.
#[derive(Debug, PartialEq, Eq)]
pub enum Handed<L, M> {
    Sent,
    /// No nousort runs any more: this process is the one now (`L` is its lock),
    /// with what is left to do.
    Start(L, Vec<M>),
    /// It neither took the messages nor went away.
    GaveUp,
}

/// Give `messages` to the running nousort. One that is quitting takes nothing
/// (`send` is `false`) but still holds the lock for a moment, and one that is
/// just starting holds it before it can take anything. So both are tried in
/// turn, until `wait` says that it was long enough.
pub fn hand_over<L, M>(
    mut messages: Vec<M>,
    mut send: impl FnMut(&M) -> bool,
    mut lock: impl FnMut() -> Option<L>,
    mut wait: impl FnMut() -> bool,
) -> Handed<L, M> {
    loop {
        let sent = messages.iter().take_while(|m| send(m)).count();
        messages.drain(..sent);
        if messages.is_empty() {
            return Handed::Sent;
        }
        if let Some(lock) = lock() {
            return Handed::Start(lock, messages);
        }
        if !wait() {
            return Handed::GaveUp;
        }
    }
}

/// Longest list of paths for one command line; Windows takes 32,767 characters.
const MAX_LINE: usize = 30_000;

/// Split `paths` into parts that fit on a command line each.
pub fn command_lines(paths: Vec<PathBuf>) -> Vec<Vec<PathBuf>> {
    let mut out: Vec<Vec<PathBuf>> = Vec::new();
    let mut room = 0;
    for p in paths {
        let cost = p.to_string_lossy().encode_utf16().count() + 3; // quotes and a blank
        match out.last_mut().filter(|_| cost <= room) {
            Some(part) => part.push(p),
            None => {
                out.push(vec![p]);
                room = MAX_LINE;
            }
        }
        room = room.saturating_sub(cost);
    }
    out
}

/// Files and folders inside others of the list are dropped (they come with the
/// folder), and so are repeats.
pub fn outermost(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let key = |p: &PathBuf| p.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_lowercase();
    let mut keys: HashSet<String> = paths.iter().map(key).collect();
    let inside: HashSet<String> =
        keys.iter().filter(|k| k.match_indices('\\').any(|(i, _)| keys.contains(&k[..i]))).cloned().collect();
    keys.retain(|k| !inside.contains(k));
    // Taken out at the first one, so that repeats go too.
    paths.into_iter().filter(|p| keys.remove(&key(p))).collect()
}

/// Nothing for this long: the last file of a selection has arrived.
const QUIET: Duration = Duration::from_millis(400);
/// A long selection is handed on in parts, at least this often.
const PART: Duration = Duration::from_secs(1);
/// Paths that come later than this are another selection.
const APART: Duration = Duration::from_secs(3);

/// Puts a selection together again: Explorer starts one process for each
/// selected file, and each of them sends its own path.
#[derive(Debug, Default)]
pub struct Gather {
    paths: Vec<PathBuf>,
    /// When the oldest of `paths`, and the newest path of the selection, came.
    since: Option<Instant>,
    last: Option<Instant>,
    /// Paths of this selection taken so far.
    taken: usize,
    refused: bool,
    said: bool,
}

/// What to sort now, and what to tell the user about the rest.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Part {
    pub paths: Vec<PathBuf>,
    pub too_many: Option<String>,
}

impl Gather {
    pub fn add(&mut self, paths: Vec<PathBuf>, now: Instant) {
        if self.last.is_some_and(|t| now.duration_since(t) > APART) {
            (self.taken, self.refused, self.said) = (0, false, false);
        }
        self.last = Some(now);
        for p in paths {
            if self.taken == MAX_PATHS {
                self.refused = true;
                break;
            }
            self.taken += 1;
            self.since.get_or_insert(now);
            self.paths.push(p);
        }
    }

    /// What was not taken yet: there is no time to wait for more.
    pub fn rest(&mut self) -> Vec<PathBuf> {
        self.since = None;
        std::mem::take(&mut self.paths)
    }

    /// The next part, when it is time for it.
    pub fn take(&mut self, now: Instant) -> Option<Part> {
        let past = |t: Option<Instant>, d: Duration| t.is_some_and(|t| now.duration_since(t) >= d);
        let say = self.refused && !self.said;
        if (self.paths.is_empty() && !say) || !(past(self.last, QUIET) || past(self.since, PART)) {
            return None;
        }
        self.said |= say;
        self.since = None;
        let too_many = say.then(|| {
            tr!(
                "Only the first {} files were taken. Choose fewer at once, or the folder they are in.",
                "Hanya {} file pertama yang diambil. Pilih lebih sedikit sekaligus, atau foldernya saja.",
                MAX_PATHS
            )
        });
        Some(Part { paths: std::mem::take(&mut self.paths), too_many })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(i: usize) -> Vec<PathBuf> {
        vec![PathBuf::from(format!(r"C:\dl\{i}"))]
    }

    #[test]
    fn the_files_of_a_selection_go_together() {
        let (mut g, t) = (Gather::default(), Instant::now());
        let at = |ms: u64| t + Duration::from_millis(ms);
        assert_eq!(g.take(at(0)), None);
        for i in 0..5 {
            g.add(one(i), at(i as u64 * 100));
            assert_eq!(g.take(at(i as u64 * 100)), None, "more may follow");
        }
        assert_eq!(g.take(at(700)), None);
        let part = g.take(at(800)).unwrap();
        assert_eq!((part.paths.len(), part.too_many), (5, None));
        assert_eq!(g.take(at(5_000)), None, "nothing is sent twice");
    }

    #[test]
    fn a_long_selection_does_not_wait_for_its_end() {
        let (mut g, t) = (Gather::default(), Instant::now());
        let mut parts = Vec::new();
        for i in 0..100 {
            let now = t + Duration::from_millis(i as u64 * 50);
            g.add(one(i), now);
            parts.extend(g.take(now).map(|p| p.paths.len()));
        }
        parts.extend(g.take(t + Duration::from_secs(10)).map(|p| p.paths.len()));
        assert_eq!(parts, [21, 21, 21, 21, 16]);
    }

    #[test]
    fn a_selection_has_the_same_limit_and_says_so_once() {
        let (mut g, t) = (Gather::default(), Instant::now());
        let (mut taken, mut said) = (0, 0);
        for i in 0..MAX_PATHS + 50 {
            let now = t + Duration::from_millis(i as u64 * 20);
            g.add(one(i), now);
            if let Some(p) = g.take(now) {
                taken += p.paths.len();
                said += usize::from(p.too_many.is_some());
            }
        }
        let end = t + Duration::from_millis((MAX_PATHS as u64 + 50) * 20);
        if let Some(p) = g.take(end + QUIET) {
            taken += p.paths.len();
            said += usize::from(p.too_many.is_some());
        }
        assert_eq!((taken, said), (MAX_PATHS, 1));
        // The next selection starts from zero.
        g.add(one(1), end + Duration::from_secs(10));
        let next = g.take(end + Duration::from_secs(11)).unwrap();
        assert_eq!((next.paths.len(), next.too_many), (1, None));
    }

    #[test]
    fn round_trip() {
        let paths: Vec<PathBuf> = [r#"C:\dl\a "b".pdf"#, r"\\nas\share\x", "D:/é/ß.txt"].iter().map(PathBuf::from).collect();
        let m = encode(&paths);
        assert_eq!(m.len(), 1);
        assert_eq!(decode(&m[0]), Some(paths));
        assert!(encode(&[]).is_empty());
    }

    #[test]
    fn long_lists_are_split() {
        let many: Vec<PathBuf> = (0..MAX_PATHS + 5).map(|i| PathBuf::from(format!(r"C:\dl\{i}"))).collect();
        let m = encode(&many);
        assert_eq!(m.len(), 2);
        assert_eq!(m.iter().filter_map(|m| decode(m)).flatten().collect::<Vec<_>>(), many);
        let long: Vec<PathBuf> = (0..40).map(|i| PathBuf::from(format!(r"C:\{i}{}", "\u{1}".repeat(30_000)))).collect();
        assert!(encode(&long).iter().all(|m| m.len() <= MAX_BYTES && decode(m).is_some()));
    }

    #[test]
    fn a_list_has_a_limit() {
        assert_eq!(too_many(MAX_PATHS), None);
        let why = too_many(MAX_PATHS + 1).unwrap();
        assert!(why.contains("2001") && why.contains("2000"), "{why}");
    }

    #[test]
    fn only_full_paths() {
        let devices = [r"\\.\D:\a.pdf", r"\\?\D:\a.pdf", r"\\?/D:\a.pdf", r"\\?\UNC\server\share\a", r"\\\server\share", r"\\./D:/a"];
        assert!(!encode(&[r"\\server\share\a.pdf".into()]).is_empty());
        for bad in ["a.pdf", r"C:a.pdf", r"\a", r"C:\x\..\y", "", "C:\\a\0b", r"\\"].into_iter().chain(devices) {
            assert!(encode(&[bad.into()]).is_empty(), "{bad}");
            let m = serde_json::to_vec(&Request { sort: vec![r"C:\ok".into(), bad.into()] }).unwrap();
            assert_eq!(decode(&m), None, "{bad}");
        }
        for bad in [&b"tidy"[..], b"{}", b"[]", b"{\"sort\":[]}", b"\xFF"] {
            assert_eq!(decode(bad), None);
        }
    }

    /// `send` and `lock` of a nousort that is asked again and again: what it
    /// says each time, the last answer for good.
    fn hand(messages: &[u8], send: &[bool], lock: &[bool]) -> (Handed<(), u8>, Vec<u8>) {
        let next = |all: &[bool], n: &mut usize| {
            *n += 1;
            all[(*n - 1).min(all.len() - 1)]
        };
        let (mut asked, mut tried, mut waited, mut got) = (0, 0, 0, Vec::new());
        let end = hand_over(
            messages.to_vec(),
            |m| {
                let yes = next(send, &mut asked);
                got.extend(yes.then_some(*m));
                yes
            },
            || next(lock, &mut tried).then_some(()),
            || {
                waited += 1;
                waited < 10
            },
        );
        (end, got)
    }

    #[test]
    fn a_request_is_never_dropped_silently() {
        assert_eq!(hand(&[1, 2], &[true], &[false]), (Handed::Sent, vec![1, 2]));
        // It is still starting.
        assert_eq!(hand(&[1, 2], &[false, false, true], &[false]), (Handed::Sent, vec![1, 2]));
        // It is quitting: this process takes over, with all or what is left.
        assert_eq!(hand(&[1, 2], &[false], &[false, false, true]), (Handed::Start((), vec![1, 2]), vec![]));
        assert_eq!(hand(&[1, 2], &[true, false], &[false, true]), (Handed::Start((), vec![2]), vec![1]));
        // Another process was faster and is the one now.
        assert_eq!(hand(&[1, 2], &[true, false, false, true], &[false]), (Handed::Sent, vec![1, 2]));
        // It hangs.
        assert_eq!(hand(&[1, 2], &[false], &[false]), (Handed::GaveUp, vec![]));
    }

    #[test]
    fn a_long_list_takes_several_command_lines() {
        let many: Vec<PathBuf> = (0..MAX_PATHS).map(|i| PathBuf::from(format!(r"C:\Users\me\Downloads\{i}.pdf"))).collect();
        let parts = command_lines(many.clone());
        let long = |p: &Vec<PathBuf>| p.iter().map(|p| p.as_os_str().len() + 3).sum::<usize>();
        assert!(parts.len() > 1 && parts.iter().all(|p| !p.is_empty() && long(p) <= MAX_LINE));
        assert_eq!(parts.concat(), many);
        assert!(command_lines(Vec::new()).is_empty());
    }

    #[test]
    fn what_was_not_taken_yet_can_be_passed_on() {
        let (mut g, t) = (Gather::default(), Instant::now());
        g.add(one(1), t);
        assert_eq!((g.take(t), g.rest(), g.rest()), (None, one(1), vec![]));
        assert_eq!(g.take(t + APART), None);
    }

    #[test]
    fn folders_cover_what_is_in_them() {
        let p = |v: &[&str]| v.iter().map(PathBuf::from).collect::<Vec<_>>();
        assert_eq!(outermost(p(&[r"C:\a\x.txt", r"C:\A\", r"C:\ab", r"c:\a", r"C:\b\y"])), p(&[r"C:\A\", r"C:\ab", r"C:\b\y"]));
        // A long list takes no longer than it must.
        let many: Vec<PathBuf> = (0..40_000).map(|i| PathBuf::from(format!(r"C:\dl\{}\{i}", i % 100))).collect();
        let started = std::time::Instant::now();
        assert_eq!(outermost(many.clone()), many);
        assert!(started.elapsed().as_secs() < 5, "{:?}", started.elapsed());
    }
}
