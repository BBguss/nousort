//! Reading and writing the app's own small files (settings, Review list, undo
//! journal, …) so that a crash, a full disk or a damaged file never costs more
//! than the last change, and a file that cannot be used is kept, not deleted.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde::de::DeserializeOwned;

/// `config.toml` → `config.toml<suffix>`.
pub fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().map(|n| n.to_os_string()).unwrap_or_default();
    name.push(suffix);
    path.with_file_name(name)
}

/// `config.toml` → `config.toml.<pid>-<n>.<kind>`: never shared between two saves.
pub fn unique_sibling(path: &Path, kind: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    sibling(path, &format!(".{}-{n}.{kind}", std::process::id()))
}

/// Rename `from` over `to` (replacing it). Another program looking at the file
/// at that moment can make Windows refuse briefly: retry a few times.
pub fn replace(from: &Path, to: &Path) -> io::Result<()> {
    let mut last = None;
    for attempt in 0..20 {
        match fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last = Some(e);
                std::thread::sleep(Duration::from_millis(5 + attempt * 5));
            }
        }
    }
    Err(last.expect("at least one attempt"))
}

/// Write `bytes` to a new file next to `path` and flush it to the disk.
/// Returns its name, for [`replace`].
pub fn write_temp(path: &Path, bytes: &[u8]) -> io::Result<PathBuf> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        fs::create_dir_all(dir)?;
    }
    let tmp = unique_sibling(path, "tmp");
    let written = (|| {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()
    })();
    if let Err(e) = written {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(tmp)
}

/// Replace `path` with `bytes` in one step (its folder is created if needed).
/// The old content stays until the new one is safely on the disk.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = write_temp(path, bytes)?;
    replace(&tmp, path).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

/// Add `bytes` to the end of `path` (created if needed, with its folder).
/// `sync`: not only handed to the system, but written out to the disk.
pub fn append(path: &Path, bytes: &[u8], sync: bool) -> io::Result<()> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        fs::create_dir_all(dir)?;
    }
    let mut f = fs::OpenOptions::new().create(true).append(true).open(path)?;
    f.write_all(bytes)?;
    if sync {
        f.sync_data()?;
    }
    Ok(())
}

/// The content of `path`; `None` if there is no such file. A read that fails
/// (a scanner holds the file, say) is tried a few times.
pub fn read(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let mut last = None;
    for attempt in 0..4u64 {
        match fs::read(path) {
            Ok(bytes) => return Ok(Some(bytes)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => last = Some(e),
        }
        std::thread::sleep(Duration::from_millis(20 * (attempt + 1)));
    }
    Err(last.expect("at least one attempt"))
}

/// Rename a file that cannot be used to `<path>.bad` (or `.bad2`, `.bad3`, …),
/// so its data survives. Returns the new path.
pub fn set_aside(path: &Path) -> io::Result<PathBuf> {
    let bad = (1u32..)
        .map(|n| if n == 1 { sibling(path, ".bad") } else { sibling(path, &format!(".bad{n}")) })
        .find(|p| fs::symlink_metadata(p).is_err())
        .expect("a free name exists");
    fs::rename(path, &bad)?;
    Ok(bad)
}

/// Read a JSON state file another part of nousort owns, only to look at it: a
/// missing or damaged file is `None` and stays as it is.
pub fn peek_json<T: DeserializeOwned>(path: &Path) -> Option<T> {
    serde_json::from_slice(&read(path).ok()??).ok()
}

/// Read a JSON state file. `None` when it is missing or cannot be used; in the
/// second case it was set aside and its new path is returned to warn about.
pub fn load_json<T: DeserializeOwned>(path: &Path) -> io::Result<(Option<T>, Option<PathBuf>)> {
    let failed = match read(path) {
        Ok(None) => return Ok((None, None)),
        Ok(Some(bytes)) => match serde_json::from_slice(&bytes) {
            Ok(v) => return Ok((Some(v), None)),
            Err(e) => e.into(),
        },
        Err(e) => e,
    };
    match set_aside(path) {
        Ok(bad) => Ok((None, Some(bad))),
        Err(_) => Err(failed),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_whole_files_and_leaves_no_temp() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("a.json");
        assert_eq!(read(&path).unwrap(), None);
        write_atomic(&path, b"[1]").unwrap();
        write_atomic(&path, b"[1,2]").unwrap();
        assert_eq!(read(&path).unwrap().unwrap(), b"[1,2]");
        assert_eq!(load_json::<Vec<u8>>(&path).unwrap(), (Some(vec![1, 2]), None));
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
    }

    #[test]
    fn adds_to_the_end() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("a.jsonl");
        append(&path, b"1\n", true).unwrap();
        append(&path, b"2\n", false).unwrap();
        assert_eq!(read(&path).unwrap().unwrap(), b"1\n2\n");
    }

    #[test]
    fn failed_write_keeps_the_old_file() {
        let dir = tempfile::tempdir().unwrap();
        // The target is a folder: the rename cannot replace it.
        let path = dir.path().join("a.json");
        fs::create_dir_all(path.join("x")).unwrap();
        assert!(write_atomic(&path, b"[]").is_err());
        assert!(path.join("x").exists());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1, "no temp file left");
    }

    #[test]
    fn a_look_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.json");
        assert_eq!(peek_json::<Vec<u8>>(&path), None);
        fs::write(&path, "{ nope").unwrap();
        assert_eq!(peek_json::<Vec<u8>>(&path), None);
        assert_eq!(fs::read(&path).unwrap(), b"{ nope", "a damaged file stays for its owner");
        fs::write(&path, "[1]").unwrap();
        assert_eq!(peek_json::<Vec<u8>>(&path), Some(vec![1]));
    }

    #[test]
    fn unusable_file_is_set_aside_every_time() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.json");
        for (n, text) in [("a.json.bad", "{ nope"), ("a.json.bad2", "\0\0\0"), ("a.json.bad3", "[\"x\"]")] {
            fs::write(&path, text).unwrap();
            let bad = dir.path().join(n);
            assert_eq!(load_json::<Vec<u8>>(&path).unwrap(), (None, Some(bad.clone())));
            assert_eq!(fs::read_to_string(bad).unwrap(), text);
            assert!(!path.exists());
        }
        assert_eq!(load_json::<Vec<u8>>(&path).unwrap(), (None, None));
    }
}
