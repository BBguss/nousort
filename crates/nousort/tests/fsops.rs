//! Windows file-operation tests against real temp folders (`%TEMP%\nousort-test-*`).
#![cfg(windows)]

use std::fs;
use std::io::Write;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use nousort::core::{Conflict, KnownFolder, Settings};
use nousort::{fsops, known};
use windows::core::PCWSTR;
use windows::Win32::Storage::FileSystem::GetShortPathNameW;

/// A temp folder removed on drop (also when the test panics).
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> TempDir {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let p = std::env::temp_dir().join(format!("nousort-test-{tag}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&p).unwrap();
        TempDir(p)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(fsops::verbatim(&self.0));
    }
}

fn write(p: &Path, text: &str) {
    fs::create_dir_all(fsops::verbatim(p.parent().unwrap())).unwrap();
    fs::write(fsops::verbatim(p), text).unwrap();
}

fn read(p: &Path) -> String {
    fs::read_to_string(fsops::verbatim(p)).unwrap()
}

fn exists(p: &Path) -> bool {
    fsops::verbatim(p).exists()
}

fn no_prefix(p: &Path) {
    let s = p.to_string_lossy();
    assert!(!s.starts_with(r"\\?\"), "returned path keeps the verbatim prefix: {s}");
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64
}

#[test]
fn long_adds_verbatim_prefix() {
    let text = |w: Vec<u16>| {
        assert_eq!(w.last(), Some(&0));
        String::from_utf16(&w[..w.len() - 1]).unwrap()
    };
    assert_eq!(text(fsops::long(Path::new(r"C:\a\.\b\..\c.txt"))), r"\\?\C:\a\c.txt");
    assert_eq!(text(fsops::long(Path::new("C:/a/b.txt"))), r"\\?\C:\a\b.txt");
    assert_eq!(text(fsops::long(Path::new(r"\\server\share\x"))), r"\\?\UNC\server\share\x");
    assert_eq!(text(fsops::long(Path::new(r"\\?\C:\already"))), r"\\?\C:\already");
    assert_eq!(fsops::canonical(Path::new(r"\\?\C:\x\y")), PathBuf::from(r"C:\x\y"));
    assert_eq!(fsops::canonical(Path::new(r"\\?\UNC\srv\sh\y")), PathBuf::from(r"\\srv\sh\y"));
    assert_eq!(fsops::canonical(Path::new(r"C:\x\..\y\.\z")), PathBuf::from(r"C:\y\z"));
}

#[test]
fn move_same_volume() {
    let t = TempDir::new("move");
    let src = t.path().join("in").join("a.txt");
    write(&src, "hello");
    let dest_dir = t.path().join("out").join("deeper");
    let got = fsops::move_unique(&src, &dest_dir, Conflict::Number).unwrap().unwrap();
    no_prefix(&got);
    assert_eq!(got, fsops::canonical(&dest_dir).join("a.txt"));
    assert!(!exists(&src));
    assert_eq!(read(&got), "hello");
}

#[test]
fn move_missing_source_is_error() {
    let t = TempDir::new("missing");
    let err = fsops::move_unique(&t.path().join("nope.txt"), &t.path().join("out"), Conflict::Number).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
}

#[test]
fn move_conflict_numbers() {
    let t = TempDir::new("conflict");
    let dest = t.path().join("dest");
    let x = t.path().join("x").join("a.txt");
    let y = t.path().join("y").join("a.txt");
    let z = t.path().join("z").join("A.TXT");
    write(&x, "from x");
    write(&y, "from y");
    write(&z, "from z");
    let gx = fsops::move_unique(&x, &dest, Conflict::Number).unwrap().unwrap();
    let gy = fsops::move_unique(&y, &dest, Conflict::Number).unwrap().unwrap();
    let gz = fsops::move_unique(&z, &dest, Conflict::Number).unwrap().unwrap();
    assert_eq!(gx.file_name().unwrap(), "a.txt");
    assert_eq!(gy.file_name().unwrap(), "a (2).txt");
    // case-insensitive like Windows: A.TXT collides with a.txt and a (2).txt
    assert_eq!(gz.file_name().unwrap(), "A (3).TXT");
    assert_eq!(read(&gx), "from x");
    assert_eq!(read(&gy), "from y");
    assert_eq!(read(&gz), "from z");

    // Skip leaves the source where it is and never overwrites.
    let w = t.path().join("w").join("a.txt");
    write(&w, "from w");
    assert_eq!(fsops::move_unique(&w, &dest, Conflict::Skip).unwrap(), None);
    assert_eq!(read(&w), "from w");
    assert_eq!(read(&gx), "from x");
}

#[test]
fn move_between_drives_keeps_exactly_one_copy() {
    let t = TempDir::new("copymove");
    let dest = t.path().join("dest");
    fs::create_dir_all(&dest).unwrap();
    let files = |d: &Path| {
        let mut v: Vec<String> =
            fs::read_dir(d).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    };
    let src = t.path().join("in").join("a.txt");
    let stamp = |p: &Path| {
        use std::os::windows::fs::MetadataExt;
        let m = fs::metadata(p).unwrap();
        (m.file_size(), m.last_write_time())
    };

    write(&src, "one");
    let got = fsops::move_by_copy(&src, &dest, Conflict::Number).unwrap().unwrap();
    assert_eq!((read(&got).as_str(), exists(&src)), ("one", false));

    // A read-only file moves too and stays read-only; a taken name is kept.
    write(&src, "two");
    let mut ro = fs::metadata(&src).unwrap().permissions();
    ro.set_readonly(true);
    fs::set_permissions(&src, ro.clone()).unwrap();
    let got = fsops::move_by_copy(&src, &dest, Conflict::Number).unwrap().unwrap();
    assert_eq!((read(&got).as_str(), exists(&src)), ("two", false));
    let mut p = fs::metadata(&got).unwrap().permissions();
    assert!(p.readonly());
    #[allow(clippy::permissions_set_readonly_false)]
    p.set_readonly(false);
    fs::set_permissions(&got, p).unwrap();
    assert_eq!(files(&dest), ["a (2).txt", "a.txt"]);

    // The original cannot be deleted (open without delete sharing): the copy is taken back.
    write(&src, "three");
    {
        let _held = fs::OpenOptions::new().read(true).share_mode(0x1).open(&src).unwrap();
        let err = fsops::move_by_copy(&src, &dest, Conflict::Number).unwrap_err();
        assert!(fsops::is_source_not_removed(&err), "{err}");
    }
    assert_eq!(read(&src), "three");
    assert_eq!(files(&dest), ["a (2).txt", "a.txt"]);

    // The checks between the copy and the delete.
    let before = stamp(&src);
    let copy = t.path().join("copy.txt");
    write(&copy, "three");
    fsops::confirm_copy(&src, before, &copy).unwrap();
    write(&copy, "thr"); // cut short
    assert!(fsops::confirm_copy(&src, before, &copy).is_err());
    write(&copy, "three");
    write(&src, "three and more"); // changed meanwhile
    let err = fsops::confirm_copy(&src, before, &copy).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::ResourceBusy, "tried again later: {err}");
    assert_eq!(read(&src), "three and more");
}

#[test]
fn failed_move_leaves_no_new_dest_folder() {
    let t = TempDir::new("nodest");
    let src = t.path().join("in").join("held.txt");
    write(&src, "held");
    let dest = t.path().join("new").join("nested");
    {
        // Open without delete sharing: the move fails with a sharing violation.
        let _held = fs::OpenOptions::new().read(true).share_mode(0x1).open(&src).unwrap();
        assert!(fsops::move_unique(&src, &dest, Conflict::Number).is_err());
    }
    assert!(!exists(&t.path().join("new")), "empty destination folders were left behind");
    assert_eq!(read(&src), "held");

    // Skip into an existing folder with the name taken creates nothing new either.
    let existing = t.path().join("existing");
    write(&existing.join("held.txt"), "other");
    assert_eq!(fsops::move_unique(&src, &existing, Conflict::Skip).unwrap(), None);
    assert_eq!(read(&src), "held");
    assert_eq!(read(&existing.join("held.txt")), "other");
}

#[test]
fn long_path_and_unicode_move() {
    let t = TempDir::new("long");
    let seg = "segment-of-forty-characters-long-xxxxxxx";
    let mut src_dir = t.path().join("src");
    let mut dest_dir = t.path().join("dst");
    for _ in 0..7 {
        src_dir.push(seg);
        dest_dir.push(seg);
    }
    let name = "weird\u{F03A}name \u{1F389} caf\u{e9}.txt";
    let src = src_dir.join(name);
    assert!(src.as_os_str().len() > 300, "{}", src.display());
    write(&src, "long and unicode");
    let got = fsops::move_unique(&src, &dest_dir, Conflict::Number).unwrap().unwrap();
    no_prefix(&got);
    assert!(got.as_os_str().len() > 300);
    assert_eq!(got.file_name().unwrap().to_str().unwrap(), name);
    assert!(!exists(&src));
    assert_eq!(read(&got), "long and unicode");

    // attributes, observation and keys work on the long path too
    let a = fsops::attrs(&got).unwrap();
    assert!(!a.hidden && !a.system && !a.offline_placeholder && !a.directory);
    let o = fsops::observe(&got).unwrap();
    assert_eq!(o.size, "long and unicode".len() as u64);
    assert!(fsops::can_open_exclusive(&got));
    assert!(fsops::file_key(&got).is_some());
}

#[test]
fn locked_file_not_exclusive() {
    let t = TempDir::new("locked");
    let p = t.path().join("busy.bin");
    write(&p, "data");
    assert!(fsops::can_open_exclusive(&p));
    {
        let mut f = fs::OpenOptions::new().append(true).open(&p).unwrap();
        f.write_all(b"more").unwrap();
        assert!(!fsops::can_open_exclusive(&p));
    }
    assert!(fsops::can_open_exclusive(&p));
    assert!(!fsops::can_open_exclusive(&t.path().join("missing.bin")));
}

#[test]
fn attrs_observe_and_file_key() {
    let t = TempDir::new("attrs");
    let hidden = t.path().join("h.txt");
    fs::OpenOptions::new().write(true).create_new(true).attributes(0x2).open(&hidden).unwrap();
    let a = fsops::attrs(&hidden).unwrap();
    assert!(a.hidden && !a.system);
    assert_eq!(a.facts().path, hidden.as_path());
    assert!(fsops::attrs(t.path()).unwrap().directory);
    assert_eq!(fsops::attrs(&t.path().join("none")).unwrap_err().kind(), std::io::ErrorKind::NotFound);

    let p = t.path().join("o.txt");
    write(&p, "12345");
    let before = now();
    let o = fsops::observe(&p).unwrap();
    assert_eq!(o.size, 5);
    assert!((o.modified - before).abs() <= 5, "modified {} vs now {}", o.modified, before);
    assert!((o.seen_at - before).abs() <= 5);

    let link = t.path().join("link.txt");
    fs::hard_link(&p, &link).unwrap();
    let other = t.path().join("other.txt");
    write(&other, "12345");
    let k = fsops::file_key(&p).unwrap();
    assert_eq!(fsops::file_key(&link), Some(k));
    assert_ne!(fsops::file_key(&other), Some(k));
    assert_eq!(fsops::file_key(&t.path().join("none")), None);
}

#[test]
fn recycle_then_restore() {
    let t = TempDir::new("recycle");
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let p = t.path().join(format!("recycle-me-{nanos}.txt"));
    write(&p, "bring me back");
    let deleted_at = now();
    fsops::recycle(std::slice::from_ref(&p)).unwrap();
    assert!(!exists(&p));
    let restored = fsops::restore_from_recycle(&p, deleted_at).unwrap();
    if !restored {
        for line in fsops::recycle_bin_debug(30) {
            eprintln!("bin: {line}");
        }
    }
    assert!(restored, "item not found in the Recycle Bin");
    assert!(exists(&p));
    assert_eq!(read(&p), "bring me back");

    // A path that was never recycled is reported as not found.
    assert!(!fsops::restore_from_recycle(&t.path().join("never-there.txt"), deleted_at).unwrap());
}

/// Windows still knows folders by an 8.3 name as well, and %TEMP% can be one. The
/// Recycle Bin goes by the long one.
#[test]
fn a_file_recycled_by_its_short_path_comes_back() {
    let t = TempDir::new("short");
    let dir = t.path().join("a folder with a long name");
    write(&dir.join("back.txt"), "bring me back");
    let Some(short) = short_name(&dir) else {
        eprintln!("skipped: no short names on this drive");
        return;
    };
    assert_eq!(fsops::long_name(&short), fsops::long_name(&dir));
    let p = short.join("back.txt");
    let deleted_at = now();
    fsops::recycle(std::slice::from_ref(&p)).unwrap();
    assert!(!exists(&dir.join("back.txt")));
    assert!(fsops::restore_from_recycle(&p, deleted_at).unwrap(), "found in the Recycle Bin");
    assert_eq!(read(&dir.join("back.txt")), "bring me back");
}

/// `p` with the 8.3 name of its last folder, if the drive has such names.
fn short_name(p: &Path) -> Option<PathBuf> {
    let mut buf = [0u16; 1024];
    let src = fsops::long(p);
    let n = unsafe { GetShortPathNameW(PCWSTR(src.as_ptr()), Some(&mut buf)) } as usize;
    let short = fsops::canonical(Path::new(&String::from_utf16_lossy(&buf[..n])));
    (n > 0 && short.file_name() != p.file_name()).then_some(short)
}

#[test]
fn restore_refuses_occupied_original() {
    let t = TempDir::new("occupied");
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let p = t.path().join(format!("occupied-{nanos}.txt"));
    write(&p, "old");
    let deleted_at = now();
    fsops::recycle(std::slice::from_ref(&p)).unwrap();
    write(&p, "new");
    let err = fsops::restore_from_recycle(&p, deleted_at).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(read(&p), "new");
    // Free the spot and restore, so the test leaves nothing in the Recycle Bin.
    fs::remove_file(&p).unwrap();
    assert!(fsops::restore_from_recycle(&p, deleted_at).unwrap());
    assert_eq!(read(&p), "old");
}

#[test]
fn delete_permanent_removes() {
    let t = TempDir::new("delete");
    let p = t.path().join("gone.txt");
    write(&p, "x");
    fsops::delete_permanent(std::slice::from_ref(&p)).unwrap();
    assert!(!exists(&p));
    assert!(!fsops::restore_from_recycle(&p, now()).unwrap());
}

#[test]
fn project_root_detected() {
    let t = TempDir::new("project");
    let markers = Settings::default().project_markers;
    let cargo = t.path().join("rusty");
    write(&cargo.join("Cargo.toml"), "[package]");
    let sln = t.path().join("dotnet");
    write(&sln.join("App.SLN"), "");
    let git = t.path().join("repo");
    fs::create_dir_all(git.join(".git")).unwrap();
    let plain = t.path().join("plain");
    write(&plain.join("notes.txt"), "");
    assert!(fsops::is_project_root(&cargo, &markers));
    assert!(fsops::is_project_root(&sln, &markers));
    assert!(fsops::is_project_root(&git, &markers));
    assert!(!fsops::is_project_root(&plain, &markers));
    assert!(!fsops::is_project_root(&t.path().join("missing"), &markers));
}

#[test]
fn known_folders_resolve() {
    for k in KnownFolder::ALL {
        let p = known::folder(k);
        assert!(p.is_absolute(), "{k:?} -> {}", p.display());
        assert!(p.is_dir(), "{k:?} -> {} is not a folder", p.display());
    }
}
