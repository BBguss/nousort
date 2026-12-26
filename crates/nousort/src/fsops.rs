//! File operations: attributes, stability probes, conflict-safe moves, Recycle
//! Bin / permanent removal, Recycle Bin restore, project roots and file keys.
//!
//! Win32 calls get `\\?\`-prefixed wide paths ([`long`]) so paths longer than
//! 260 characters and unusual names (U+F03A from WSL, emoji, trailing dots)
//! work. Paths handed back to callers are always in plain canonical form
//! ([`canonical`]): absolute, `\`-separated, no `.`/`..`, no `\\?\` prefix.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use windows::core::{s, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_DISK_FULL, ERROR_HANDLE_DISK_FULL, FILETIME, GENERIC_READ, HANDLE, HWND, PROPERTYKEY,
    RPC_E_CHANGED_MODE, S_OK,
};
use windows::Win32::Storage::FileSystem::{
    CopyFileW, CreateFileW, GetDiskFreeSpaceExW, GetDriveTypeW, GetFileAttributesExW, GetVolumeNameForVolumeMountPointW, GetFileAttributesW, GetFileInformationByHandle, GetFileExInfoStandard, GetLongPathNameW,
    MoveFileExW, SetFileAttributesW, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN,
    FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
    FILE_ATTRIBUTE_RECALL_ON_OPEN, FILE_ATTRIBUTE_SYSTEM, FILE_FLAGS_AND_ATTRIBUTES,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_DELETE, FILE_SHARE_NONE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    INVALID_FILE_ATTRIBUTES, MOVEFILE_WRITE_THROUGH, OPEN_EXISTING,
    WIN32_FILE_ATTRIBUTE_DATA,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, IBindCtx, CLSCTX_ALL, COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows::Win32::System::Variant::{VariantClear, VariantToFileTime, VariantToStringAlloc, PSTF_UTC, VARIANT};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    FileOperation, IContextMenu, IEnumIDList, IFileOperation, IFileOperationProgressSink, IShellFolder2,
    IShellItem, ILFree, SHCreateItemFromParsingName, SHGetDesktopFolder, SHGetKnownFolderIDList, CMF_NORMAL,
    CMINVOKECOMMANDINFO, FILEOPERATION_FLAGS, FOFX_RECYCLEONDELETE, FOF_NOCONFIRMATION, FOF_NOERRORUI,
    FOF_SILENT, FOF_WANTNUKEWARNING, FOLDERID_RecycleBinFolder, KF_FLAG_DEFAULT, PSGUID_DISPLACED,
    SHCONTF_FOLDERS, SHCONTF_INCLUDEHIDDEN, SHCONTF_NONFOLDERS, SHQueryRecycleBinW, SHQUERYRBINFO,
};
use windows::Win32::System::WindowsProgramming::{DRIVE_FIXED, DRIVE_NO_ROOT_DIR};
use windows::Win32::UI::WindowsAndMessaging::{CreatePopupMenu, DestroyMenu, SW_HIDE};

use crate::core::{is_project_dir, unique_name, Conflict, EntryFacts, FileStamp, Observation};
use crate::util::{take_co_string, wide};

/// Recycle Bin item: original folder (`SCID_ORIGINAL_LOCATION`).
const SCID_ORIGINAL_LOCATION: PROPERTYKEY = PROPERTYKEY { fmtid: PSGUID_DISPLACED, pid: 2 };
/// Recycle Bin item: deletion time (`SCID_DATE_DELETED`).
const SCID_DATE_DELETED: PROPERTYKEY = PROPERTYKEY { fmtid: PSGUID_DISPLACED, pid: 3 };
/// `System.FileName`: the item's name with extension.
const PKEY_FILE_NAME: PROPERTYKEY =
    PROPERTYKEY { fmtid: windows::core::GUID::from_u128(0x41cf5ae0_f75a_4806_bd87_59c7d9248eb9), pid: 100 };
/// `System.ItemPathDisplay`.
const PKEY_ITEM_PATH_DISPLAY: PROPERTYKEY =
    PROPERTYKEY { fmtid: windows::core::GUID::from_u128(0xe3e0584c_b788_4a5a_bb20_7f5a44c9acdd), pid: 7 };
/// `CMIC_MASK_FLAG_NO_UI` (not exported by the windows crate).
const CMIC_MASK_FLAG_NO_UI: u32 = 0x0000_0400;
/// How far the Recycle Bin's deletion time may be from the journal's.
const DELETED_AT_TOLERANCE_SECS: i64 = 5;

// ---------------------------------------------------------------- paths

fn starts_with(w: &[u16], prefix: &str) -> bool {
    let p: Vec<u16> = prefix.encode_utf16().collect();
    w.len() >= p.len() && w[..p.len()] == p[..]
}

fn from_wide(w: &[u16]) -> PathBuf {
    PathBuf::from(OsString::from_wide(w))
}

/// Strip a `\\?\` / `\\?\UNC\` prefix: `\\?\C:\x` → `C:\x`, `\\?\UNC\s\x` → `\\s\x`.
fn strip_verbatim(p: &Path) -> PathBuf {
    let w: Vec<u16> = p.as_os_str().encode_wide().collect();
    if starts_with(&w, r"\\?\UNC\") {
        let mut out: Vec<u16> = r"\\".encode_utf16().collect();
        out.extend_from_slice(&w[8..]);
        from_wide(&out)
    } else if starts_with(&w, r"\\?\") && w.len() >= 6 && w[5] == u16::from(b':') {
        from_wide(&w[4..])
    } else {
        p.to_path_buf()
    }
}

/// Plain absolute form of `p`: relative paths join the current directory, `/`
/// becomes `\`, `.` and `..` are resolved textually, a `\\?\` prefix is removed.
pub fn canonical(p: &Path) -> PathBuf {
    let p = strip_verbatim(p);
    let base = if p.is_absolute() {
        p
    } else {
        std::env::current_dir().unwrap_or_default().join(p)
    };
    let mut out = PathBuf::new();
    for c in base.components() {
        match c {
            Component::Prefix(_) | Component::RootDir | Component::Normal(_) => out.push(c.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
        }
    }
    out
}

/// `\\?\`-prefixed form of `p` for APIs (and std calls) that must handle long paths.
pub fn verbatim(p: &Path) -> PathBuf {
    let w: Vec<u16> = p.as_os_str().encode_wide().collect();
    if starts_with(&w, r"\\?\") || starts_with(&w, r"\\.\") {
        return p.to_path_buf();
    }
    let plain: Vec<u16> = canonical(p).as_os_str().encode_wide().collect();
    let mut out: Vec<u16>;
    if starts_with(&plain, r"\\") {
        out = r"\\?\UNC\".encode_utf16().collect();
        out.extend_from_slice(&plain[2..]);
    } else {
        out = r"\\?\".encode_utf16().collect();
        out.extend_from_slice(&plain);
    }
    from_wide(&out)
}

/// The long form of a path that may hold 8.3 short names (`None` if nothing is
/// there or the call fails).
pub fn long_name(p: &Path) -> Option<PathBuf> {
    let src = long(p);
    let mut buf = vec![0u16; 1024];
    let mut n = unsafe { GetLongPathNameW(PCWSTR(src.as_ptr()), Some(&mut buf)) } as usize;
    if n > buf.len() {
        buf = vec![0u16; n];
        n = unsafe { GetLongPathNameW(PCWSTR(src.as_ptr()), Some(&mut buf)) } as usize;
    }
    if n == 0 || n > buf.len() {
        return None;
    }
    Some(canonical(&from_wide(&buf[..n])))
}

/// [`long_name`] of a path that need not be there any more: the folders that are
/// still there get their long names.
fn long_name_of_gone(p: &Path) -> PathBuf {
    let p = canonical(p);
    for dir in p.ancestors() {
        if let (Some(full), Ok(rest)) = (long_name(dir), p.strip_prefix(dir)) {
            return if rest.as_os_str().is_empty() { full } else { full.join(rest) };
        }
    }
    p
}

/// `\\?\`-prefixed, NUL-terminated UTF-16 path for Win32 calls.
pub fn long(p: &Path) -> Vec<u16> {
    wide(verbatim(p))
}

/// Case-insensitive name comparison key (Windows file names ignore case).
fn fold(name: &OsStr) -> String {
    name.to_string_lossy().to_lowercase()
}

fn same_path(a: &Path, b: &Path) -> bool {
    fold(a.as_os_str()) == fold(b.as_os_str())
}

// ---------------------------------------------------------------- errors / handles

fn io_err(e: windows::core::Error) -> io::Error {
    let code = e.code().0 as u32;
    if code & 0xFFFF_0000 == 0x8007_0000 {
        io::Error::from_raw_os_error((code & 0xFFFF) as i32)
    } else {
        io::Error::other(e)
    }
}

const ERROR_FILE_EXISTS: i32 = 80;
const ERROR_ALREADY_EXISTS: i32 = 183;
const ERROR_NOT_SAME_DEVICE: i32 = 17;

/// Attributes of files whose content is not on the disk (cloud placeholders,
/// offline files): reading them would download them.
pub const PLACEHOLDER_ATTRS: u32 =
    FILE_ATTRIBUTE_OFFLINE.0 | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS.0 | FILE_ATTRIBUTE_RECALL_ON_OPEN.0;

/// Suffix of the temporary copy a cross-volume move writes before giving it
/// its final name. Such files are never sorted; leftovers are reported.
pub const PARTIAL_SUFFIX: &str = ".nousort-partial";

/// Is this the name of a temporary cross-volume copy?
pub fn is_partial(name: &str) -> bool {
    name.to_lowercase().ends_with(PARTIAL_SUFFIX)
}

/// `*.nousort-partial` files directly in `dir`.
pub fn partial_leftovers(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = fs::read_dir(verbatim(dir)) else { return Vec::new() };
    rd.filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_str().is_some_and(is_partial))
        .map(|e| canonical(&dir.join(e.file_name())))
        .collect()
}

/// A cross-volume move copied the file but could not remove the original;
/// the copy was taken back, so only the original is left.
#[derive(Debug)]
struct SourceNotRemoved(String);

impl std::fmt::Display for SourceNotRemoved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SourceNotRemoved {}

/// Is `e` the "copied but could not remove the original" error of a
/// cross-volume move? Not worth quick retries: it counts as a failure.
pub fn is_source_not_removed(e: &io::Error) -> bool {
    e.get_ref().is_some_and(|inner| inner.is::<SourceNotRemoved>())
}

/// Clear the read-only attribute (so the file can be deleted).
fn clear_readonly(p: &Path) {
    let w = long(p);
    let a = unsafe { GetFileAttributesW(PCWSTR(w.as_ptr())) };
    if a != INVALID_FILE_ATTRIBUTES && a & FILE_ATTRIBUTE_READONLY.0 != 0 {
        let _ = unsafe { SetFileAttributesW(PCWSTR(w.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(a & !FILE_ATTRIBUTE_READONLY.0)) };
    }
}

/// Delete a file nousort wrote itself (read-only copies included).
fn remove_own(p: &Path) -> io::Result<()> {
    clear_readonly(p);
    fs::remove_file(verbatim(p))
}

struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn filetime_to_unix(ft: FILETIME) -> i64 {
    let ticks = (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime);
    (ticks / 10_000_000) as i64 - 11_644_473_600
}

fn now_unix() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

// ---------------------------------------------------------------- probes

/// Owned counterpart of [`EntryFacts`], plus whether the entry is a directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnedEntryFacts {
    pub path: PathBuf,
    pub hidden: bool,
    pub system: bool,
    /// Cloud placeholder (`FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS` / offline).
    pub offline_placeholder: bool,
    pub directory: bool,
}

impl OwnedEntryFacts {
    pub fn facts(&self) -> EntryFacts<'_> {
        EntryFacts {
            path: &self.path,
            hidden: self.hidden,
            system: self.system,
            offline_placeholder: self.offline_placeholder,
        }
    }
}

/// Attribute facts for the filter step. Never recalls cloud content.
pub fn attrs(p: &Path) -> io::Result<OwnedEntryFacts> {
    let a = unsafe { GetFileAttributesW(PCWSTR(long(p).as_ptr())) };
    if a == INVALID_FILE_ATTRIBUTES {
        return Err(io::Error::last_os_error());
    }
    let has = |flag: u32| a & flag != 0;
    Ok(OwnedEntryFacts {
        path: p.to_path_buf(),
        hidden: has(FILE_ATTRIBUTE_HIDDEN.0),
        system: has(FILE_ATTRIBUTE_SYSTEM.0),
        offline_placeholder: has(PLACEHOLDER_ATTRS),
        directory: has(FILE_ATTRIBUTE_DIRECTORY.0),
    })
}

/// Current size and last-write time, stamped with the time of looking.
pub fn observe(p: &Path) -> io::Result<Observation> {
    let mut data = WIN32_FILE_ATTRIBUTE_DATA::default();
    unsafe {
        GetFileAttributesExW(PCWSTR(long(p).as_ptr()), GetFileExInfoStandard, &mut data as *mut _ as *mut _)
            .map_err(io_err)?;
    }
    Ok(Observation {
        size: (u64::from(data.nFileSizeHigh) << 32) | u64::from(data.nFileSizeLow),
        modified: filetime_to_unix(data.ftLastWriteTime),
        seen_at: now_unix(),
    })
}

/// Can the file be opened with no sharing at all? `false` while another
/// process has it open (still downloading, being edited) or if it is gone.
pub fn can_open_exclusive(p: &Path) -> bool {
    unsafe {
        CreateFileW(
            PCWSTR(long(p).as_ptr()),
            GENERIC_READ.0,
            FILE_SHARE_NONE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
        .map(Handle)
        .is_ok()
    }
}

/// `(volume serial, file index)`: equal for hard links of the same file.
pub fn file_key(p: &Path) -> Option<(u64, u64)> {
    file_stamp(p).map(|s| s.key)
}

/// Which file `p` is, with its size and exact last-write time.
pub fn file_stamp(p: &Path) -> Option<FileStamp> {
    unsafe {
        let h = CreateFileW(
            PCWSTR(long(p).as_ptr()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
        .map(Handle)
        .ok()?;
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        GetFileInformationByHandle(h.0, &mut info).ok()?;
        let long = |high: u32, low: u32| (u64::from(high) << 32) | u64::from(low);
        Some(FileStamp {
            key: (u64::from(info.dwVolumeSerialNumber), long(info.nFileIndexHigh, info.nFileIndexLow)),
            size: long(info.nFileSizeHigh, info.nFileSizeLow),
            written: long(info.ftLastWriteTime.dwHighDateTime, info.ftLastWriteTime.dwLowDateTime),
        })
    }
}

/// Does `dir` directly contain a project marker? `false` if it cannot be listed.
pub fn is_project_root(dir: &Path, markers: &[String]) -> bool {
    let Ok(rd) = fs::read_dir(verbatim(dir)) else { return false };
    let names: Vec<String> = rd.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    is_project_dir(&names, markers)
}

// ---------------------------------------------------------------- move

/// Move `src` into `dest_dir` (created if missing) keeping its name, or the
/// first free ` (n)` variant when the name is taken (compared case-insensitively).
/// Never overwrites. With [`Conflict::Skip`] a taken name gives `Ok(None)` and
/// the source stays put. Cross-volume moves copy then delete.
///
/// Returns the new path in canonical form. A source already in `dest_dir` is
/// left alone and returned as is. Errors (source gone, locked, access denied,
/// disk full) leave the source where it was.
pub fn move_unique(src: &Path, dest_dir: &Path, conflict: Conflict) -> io::Result<Option<PathBuf>> {
    let src = canonical(src);
    let name = src
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "source has no file name"))?
        .to_str()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "file name is not valid Unicode"))?
        .to_string();
    move_unique_as(&src, dest_dir, &name, conflict)
}

/// Like [`move_unique`], but the file is given `name` (or its first free
/// ` (n)` variant) in `dest_dir`. Used by undo to put a file back under its
/// original name. A source that already sits at `dest_dir\name` (ignoring
/// case) is left alone and returned as is.
pub fn move_unique_as(src: &Path, dest_dir: &Path, name: &str, conflict: Conflict) -> io::Result<Option<PathBuf>> {
    let src = canonical(src);
    let dir = canonical(dest_dir);
    fs::symlink_metadata(verbatim(&src))?;
    let src_name = src.file_name().unwrap_or_default();
    if src.parent().is_some_and(|parent| same_path(parent, &dir)) && fold(src_name) == fold(OsStr::new(name)) {
        return Ok(Some(src));
    }
    // A missing destination has no names yet; it is only created right before
    // the move, and removed again if nothing ends up in it.
    let mut taken: HashSet<String> = match fs::read_dir(verbatim(&dir)) {
        Ok(rd) => rd.filter_map(|e| e.ok()).map(|e| fold(&e.file_name())).collect(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => HashSet::new(),
        Err(e) => return Err(e),
    };
    let created = CreatedDirs::create(&dir)?;
    let result = move_into(&src, &dir, name, conflict, &mut taken, true);
    if !matches!(result, Ok(Some(_))) {
        created.undo();
    }
    result
}

/// Case-insensitive names in a folder, kept by a caller that moves many files
/// into the same folder (so each move need not list it again). A stale set is
/// safe: a name taken behind its back makes the move fail with "exists" and
/// pick again, so nothing is ever overwritten.
#[derive(Debug, Clone, Default)]
pub struct NameSet(HashSet<String>);

impl NameSet {
    /// Names currently in `dir` (empty if it does not exist).
    pub fn read(dir: &Path) -> io::Result<NameSet> {
        match fs::read_dir(verbatim(dir)) {
            Ok(rd) => Ok(NameSet(rd.filter_map(|e| e.ok()).map(|e| fold(&e.file_name())).collect())),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(NameSet::default()),
            Err(e) => Err(e),
        }
    }

    pub fn insert(&mut self, name: &OsStr) {
        self.0.insert(fold(name));
    }

    pub fn contains(&self, name: &OsStr) -> bool {
        self.0.contains(&fold(name))
    }

    /// The name a file that comes in as `name` gets, as things are.
    pub fn free(&self, name: &str) -> String {
        unique_name(&|n: &str| self.contains(OsStr::new(n)), name)
    }
}

/// [`move_unique`] into a folder whose names the caller tracks in `names`
/// (updated with the name the file got).
pub fn move_unique_into(src: &Path, dest_dir: &Path, conflict: Conflict, names: &mut NameSet) -> io::Result<Option<PathBuf>> {
    place_into(src, dest_dir, None, false, conflict, names)
}

/// [`move_unique_into`] under a new `name` (`None` = its own), or with `copy`
/// leaving the source where it is. A copy gets its final name only once it is
/// complete and on the disk, and never replaces anything either.
pub fn place_into(
    src: &Path,
    dest_dir: &Path,
    name: Option<&str>,
    copy: bool,
    conflict: Conflict,
    names: &mut NameSet,
) -> io::Result<Option<PathBuf>> {
    let src = canonical(src);
    let dir = canonical(dest_dir);
    let own = src
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "source has no file name"))?
        .to_str()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "file name is not valid Unicode"))?
        .to_string();
    fs::symlink_metadata(verbatim(&src))?;
    if src.parent().is_some_and(|parent| same_path(parent, &dir)) {
        return Ok(Some(src));
    }
    let name = name.unwrap_or(&own);
    if copy && conflict == Conflict::Skip && names.contains(OsStr::new(name)) {
        return Ok(None); // before a big file is copied for nothing
    }
    let created = CreatedDirs::create(&dir)?;
    let result = if copy {
        copy_in(&src, &dir, name, conflict, &mut names.0).map(|c| c.map(|c| c.target))
    } else {
        move_into(&src, &dir, name, conflict, &mut names.0, true)
    };
    match &result {
        Ok(Some(target)) => names.insert(target.file_name().unwrap_or_default()),
        _ => created.undo(),
    }
    result
}

/// Most picks before giving up (the folder keeps changing under us).
const MAX_MOVE_ATTEMPTS: usize = 100;

/// Move `src` into `dir` under `name` or a free variant, never replacing.
/// Same volume: a plain rename. Another volume (with `cross_volume`): see
/// [`copy_across`].
fn move_into(
    src: &Path,
    dir: &Path,
    name: &str,
    conflict: Conflict,
    taken: &mut HashSet<String>,
    cross_volume: bool,
) -> io::Result<Option<PathBuf>> {
    for _ in 0..MAX_MOVE_ATTEMPTS {
        let pick = unique_name(&|n: &str| taken.contains(&fold(OsStr::new(n))), name);
        if pick != name && conflict == Conflict::Skip {
            return Ok(None);
        }
        let target = dir.join(&pick);
        let r = unsafe { MoveFileExW(PCWSTR(long(src).as_ptr()), PCWSTR(long(&target).as_ptr()), MOVEFILE_WRITE_THROUGH) };
        match r.map_err(io_err) {
            Ok(()) => return Ok(Some(target)),
            // The name was taken between listing and moving: pick again.
            Err(e) if matches!(e.raw_os_error(), Some(ERROR_FILE_EXISTS | ERROR_ALREADY_EXISTS)) => {
                if conflict == Conflict::Skip {
                    return Ok(None);
                }
                taken.insert(fold(OsStr::new(&pick)));
            }
            Err(e) if cross_volume && e.raw_os_error() == Some(ERROR_NOT_SAME_DEVICE) => {
                return copy_across(src, dir, name, conflict, taken);
            }
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::other(format!("no free name for {name} in {} after {MAX_MOVE_ATTEMPTS} attempts", dir.display())))
}

/// Size and exact write time, to notice a file that changes while it is copied.
fn stamp(p: &Path) -> io::Result<(u64, u64)> {
    use std::os::windows::fs::MetadataExt;
    let m = fs::symlink_metadata(verbatim(p))?;
    Ok((m.file_size(), m.last_write_time()))
}

/// The source of a copy still has the `before` stamp; an error (of the "busy"
/// kind: try again later) if it changed.
fn unchanged(src: &Path, before: (u64, u64)) -> io::Result<()> {
    if stamp(src)? == before {
        return Ok(());
    }
    Err(io::Error::new(io::ErrorKind::ResourceBusy, format!("{} changed while it was copied", src.display())))
}

/// Push a file nousort just wrote out of the write cache onto the disk (a
/// stick pulled right after the original is deleted must hold the copy).
fn flush_to_disk(p: &Path) -> io::Result<()> {
    const ERROR_INVALID_FUNCTION: i32 = 1;
    const ERROR_NOT_SUPPORTED: i32 = 50;
    let w = long(p);
    let a = unsafe { GetFileAttributesW(PCWSTR(w.as_ptr())) };
    clear_readonly(p); // a read-only file cannot be opened for flushing
    let mut result = Ok(());
    for attempt in 0..5u64 {
        result = fs::OpenOptions::new().write(true).open(verbatim(p)).and_then(|f| f.sync_all());
        match &result {
            // A scanner may hold the new file for a moment.
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied || e.raw_os_error() == Some(32) => {
                std::thread::sleep(Duration::from_millis(50 * (attempt + 1)));
            }
            _ => break,
        }
    }
    if a != INVALID_FILE_ATTRIBUTES && a & FILE_ATTRIBUTE_READONLY.0 != 0 {
        let _ = unsafe { SetFileAttributesW(PCWSTR(w.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(a)) };
    }
    match result {
        // File systems that know no flush (some network drives).
        Err(e) if matches!(e.raw_os_error(), Some(ERROR_INVALID_FUNCTION | ERROR_NOT_SUPPORTED)) => Ok(()),
        other => other,
    }
}

/// Is `copy` on the disk and complete, and `src` still what was copied?
#[doc(hidden)]
pub fn confirm_copy(src: &Path, before: (u64, u64), copy: &Path) -> io::Result<()> {
    flush_to_disk(copy)?;
    unchanged(src, before)?;
    let copied = stamp(copy)?.0;
    if copied != before.0 {
        return Err(io::Error::other(format!("the copy of {} is incomplete ({copied} of {} bytes)", src.display(), before.0)));
    }
    Ok(())
}

/// [`move_unique`] the way it works between two drives, whatever the drives
/// are (tests).
#[doc(hidden)]
pub fn move_by_copy(src: &Path, dest_dir: &Path, conflict: Conflict) -> io::Result<Option<PathBuf>> {
    let (src, dir) = (canonical(src), canonical(dest_dir));
    let name = src.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let mut taken = NameSet::read(&dir)?.0;
    copy_across(&src, &dir, &name, conflict, &mut taken)
}

/// [`place_into`] for a single file: the names in `dest_dir` are read first.
pub fn place(src: &Path, dest_dir: &Path, name: Option<&str>, copy: bool, conflict: Conflict) -> io::Result<Option<PathBuf>> {
    place_into(src, dest_dir, name, copy, conflict, &mut NameSet::read(&canonical(dest_dir))?)
}

/// A finished copy under its final name.
struct Copied {
    target: PathBuf,
    /// The source's [`stamp`] when it was copied.
    before: (u64, u64),
    key: Option<(u64, u64)>,
    size: Option<u64>,
}

/// Copy to `<name>.nousort-partial` in `dir`, make sure the copy is whole, on
/// the disk, and of a file that did not change meanwhile, then rename it to
/// the final name (never replacing). A crash leaves at most a partial copy,
/// never a half-written file under the real name.
fn copy_in(src: &Path, dir: &Path, name: &str, conflict: Conflict, taken: &mut HashSet<String>) -> io::Result<Option<Copied>> {
    // 1. Copy under a temporary name nobody else uses.
    let before = stamp(src)?;
    let mut partial = None;
    for n in 0..MAX_MOVE_ATTEMPTS {
        let p = if n == 0 { dir.join(format!("{name}{PARTIAL_SUFFIX}")) } else { dir.join(format!("{name}.{n}{PARTIAL_SUFFIX}")) };
        match unsafe { CopyFileW(PCWSTR(long(src).as_ptr()), PCWSTR(long(&p).as_ptr()), true) }.map_err(io_err) {
            Ok(()) => {
                partial = Some(p);
                break;
            }
            Err(e) if matches!(e.raw_os_error(), Some(ERROR_FILE_EXISTS | ERROR_ALREADY_EXISTS)) => continue,
            Err(e) => {
                // CopyFileW may leave a partial file of its own behind.
                if fs::symlink_metadata(verbatim(&p)).is_ok() {
                    let _ = remove_own(&p);
                }
                return Err(e);
            }
        }
    }
    let Some(partial) = partial else {
        return Err(io::Error::other(format!("no free temporary name for {name} in {}", dir.display())));
    };
    if let Err(e) = confirm_copy(src, before, &partial) {
        let _ = remove_own(&partial);
        return Err(e);
    }
    let key = file_key(&partial);
    let size = fs::symlink_metadata(verbatim(&partial)).map(|m| m.len()).ok();

    // 2. Give it its final name, never replacing.
    let mut target = None;
    for _ in 0..MAX_MOVE_ATTEMPTS {
        let pick = unique_name(&|n: &str| taken.contains(&fold(OsStr::new(n))), name);
        if pick != name && conflict == Conflict::Skip {
            break;
        }
        let t = dir.join(&pick);
        match unsafe { MoveFileExW(PCWSTR(long(&partial).as_ptr()), PCWSTR(long(&t).as_ptr()), MOVEFILE_WRITE_THROUGH) }
            .map_err(io_err)
        {
            Ok(()) => {
                target = Some(t);
                break;
            }
            Err(e) if matches!(e.raw_os_error(), Some(ERROR_FILE_EXISTS | ERROR_ALREADY_EXISTS)) => {
                taken.insert(fold(OsStr::new(&pick)));
                if conflict == Conflict::Skip {
                    break;
                }
            }
            Err(e) => {
                let _ = remove_own(&partial);
                return Err(e);
            }
        }
    }
    let Some(target) = target else {
        let _ = remove_own(&partial);
        return Ok(None);
    };
    Ok(Some(Copied { target, before, key, size }))
}

/// Cross-volume move: [`copy_in`], then delete the source. If that is not
/// possible, the copy is removed again (only if it is still ours) and
/// [`is_source_not_removed`] is returned.
fn copy_across(
    src: &Path,
    dir: &Path,
    name: &str,
    conflict: Conflict,
    taken: &mut HashSet<String>,
) -> io::Result<Option<PathBuf>> {
    let Some(Copied { target, before, key: ours, size }) = copy_in(src, dir, name, conflict, taken)? else { return Ok(None) };
    // Remove the original, if it is still the file that was copied.
    match unchanged(src, before).and_then(|()| remove_source(src)) {
        Ok(()) => {
            log::debug!("moved across volumes {} -> {}", src.display(), target.display());
            Ok(Some(target))
        }
        Err(e) => {
            // Keep exactly one copy, the original, and only ever delete the
            // final-name file if it is still the one we wrote.
            let now_key = file_key(&target);
            let still_ours = match (ours, now_key) {
                (Some(a), Some(b)) => a == b,
                _ => size.is_some() && fs::symlink_metadata(verbatim(&target)).map(|m| m.len()).ok() == size,
            };
            if still_ours {
                if let Err(r) = remove_own(&target) {
                    log::warn!("could not take back the copy {}: {r}", target.display());
                }
            } else {
                log::warn!("{} changed since it was copied; left in place", target.display());
            }
            Err(io::Error::new(
                e.kind(),
                SourceNotRemoved(format!("{} was copied but could not be removed ({e}); copy taken back", src.display())),
            ))
        }
    }
}

/// Delete the source of a cross-volume move; a read-only source is deleted
/// too (as a move would), its attribute put back if the delete fails.
fn remove_source(src: &Path) -> io::Result<()> {
    match fs::remove_file(verbatim(src)) {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            let w = long(src);
            let a = unsafe { GetFileAttributesW(PCWSTR(w.as_ptr())) };
            if a == INVALID_FILE_ATTRIBUTES || a & FILE_ATTRIBUTE_READONLY.0 == 0 {
                return Err(e);
            }
            clear_readonly(src);
            fs::remove_file(verbatim(src)).inspect_err(|_| {
                let _ = unsafe { SetFileAttributesW(PCWSTR(w.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(a)) };
            })
        }
        other => other,
    }
}

/// Folders `create` made (deepest first), so a move that does not happen
/// leaves no empty destination behind.
struct CreatedDirs(Vec<PathBuf>);

impl CreatedDirs {
    fn create(dir: &Path) -> io::Result<CreatedDirs> {
        let mut missing = Vec::new();
        let mut cur = Some(dir);
        while let Some(d) = cur {
            if verbatim(d).exists() {
                break;
            }
            missing.push(d.to_path_buf());
            cur = d.parent();
        }
        fs::create_dir_all(verbatim(dir))?;
        Ok(CreatedDirs(missing))
    }

    /// Remove the folders again; `remove_dir` only succeeds while they are empty.
    fn undo(&self) {
        for d in &self.0 {
            if fs::remove_dir(verbatim(d)).is_err() {
                break;
            }
        }
    }
}

// ---------------------------------------------------------------- COM / shell

/// Per-call COM initialisation (STA), balanced on drop when it succeeded.
pub(crate) struct Com(bool);

impl Com {
    pub(crate) fn init() -> Com {
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        // RPC_E_CHANGED_MODE: the thread already uses MTA; the shell still works.
        Com(hr.is_ok() && hr != RPC_E_CHANGED_MODE)
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

struct Pidl(*mut ITEMIDLIST);

impl Drop for Pidl {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { ILFree(Some(self.0 as *const _)) };
        }
    }
}

fn file_operation(paths: &[PathBuf], flags: FILEOPERATION_FLAGS) -> io::Result<()> {
    if paths.is_empty() {
        return Ok(());
    }
    let _com = Com::init();
    unsafe {
        let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL).map_err(io_err)?;
        op.SetOperationFlags(flags).map_err(io_err)?;
        for p in paths {
            // The shell namespace does not take `\\?\` paths.
            let w = wide(canonical(p));
            let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(w.as_ptr()), None::<&IBindCtx>).map_err(io_err)?;
            op.DeleteItem(&item, None::<&IFileOperationProgressSink>).map_err(io_err)?;
        }
        op.PerformOperations().map_err(io_err)?;
        if op.GetAnyOperationsAborted().map_err(io_err)?.as_bool() {
            return Err(io::Error::other("file operation was aborted"));
        }
    }
    Ok(())
}

/// Send files to the Recycle Bin, silently. If a file cannot be recycled
/// (e.g. a drive without a Recycle Bin) the shell asks before destroying it
/// (`FOF_WANTNUKEWARNING`), so nothing is permanently deleted unasked.
pub fn recycle(paths: &[PathBuf]) -> io::Result<()> {
    file_operation(
        paths,
        FOFX_RECYCLEONDELETE | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI | FOF_WANTNUKEWARNING,
    )
}

/// Delete files permanently. The caller must have confirmed with the user.
pub fn delete_permanent(paths: &[PathBuf]) -> io::Result<()> {
    file_operation(paths, FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI)
}

unsafe fn detail(folder: &IShellFolder2, child: *const ITEMIDLIST, key: &PROPERTYKEY) -> Option<VARIANT> {
    folder.GetDetailsEx(child, key).ok()
}

unsafe fn detail_string(folder: &IShellFolder2, child: *const ITEMIDLIST, key: &PROPERTYKEY) -> Option<String> {
    let mut v = detail(folder, child, key)?;
    let s = VariantToStringAlloc(&v).ok().map(|p| take_co_string(p).to_string_lossy().into_owned());
    let _ = VariantClear(&mut v);
    s.filter(|s| !s.is_empty())
}

unsafe fn detail_time(folder: &IShellFolder2, child: *const ITEMIDLIST, key: &PROPERTYKEY) -> Option<i64> {
    let mut v = detail(folder, child, key)?;
    let t = VariantToFileTime(&v, PSTF_UTC).ok().map(filetime_to_unix);
    let _ = VariantClear(&mut v);
    t
}

/// What the Recycle Bin says about one of its items.
struct BinItem {
    /// Original full path, as far as it can be reconstructed.
    paths: Vec<String>,
    deleted_at: Option<i64>,
}

unsafe fn bin_item(folder: &IShellFolder2, child: *const ITEMIDLIST) -> BinItem {
    let mut paths = Vec::new();
    let location = detail_string(folder, child, &SCID_ORIGINAL_LOCATION);
    if let (Some(loc), Some(name)) = (&location, detail_string(folder, child, &PKEY_FILE_NAME)) {
        paths.push(format!("{}\\{name}", loc.trim_end_matches('\\')));
    }
    if let Some(p) = detail_string(folder, child, &PKEY_ITEM_PATH_DISPLAY) {
        paths.push(p);
    }
    BinItem { paths, deleted_at: detail_time(folder, child, &SCID_DATE_DELETED) }
}

/// Enumerate the Recycle Bin, calling `f` per item until it returns `true`.
/// Returns whether `f` stopped the walk.
unsafe fn walk_bin(f: &mut dyn FnMut(&IShellFolder2, *mut ITEMIDLIST) -> io::Result<bool>) -> io::Result<bool> {
    let desktop = SHGetDesktopFolder().map_err(io_err)?;
    let pidl = Pidl(SHGetKnownFolderIDList(&FOLDERID_RecycleBinFolder, KF_FLAG_DEFAULT.0 as u32, None).map_err(io_err)?);
    let bin: IShellFolder2 = desktop.BindToObject(pidl.0, None::<&IBindCtx>).map_err(io_err)?;
    let mut items: Option<IEnumIDList> = None;
    let flags = (SHCONTF_FOLDERS.0 | SHCONTF_NONFOLDERS.0 | SHCONTF_INCLUDEHIDDEN.0) as u32;
    bin.EnumObjects(HWND::default(), flags, &mut items).ok().map_err(io_err)?;
    let Some(items) = items else { return Ok(false) };
    loop {
        let mut one = [std::ptr::null_mut(); 1];
        let mut fetched = 0u32;
        if items.Next(&mut one, Some(&mut fetched)) != S_OK || fetched == 0 {
            return Ok(false);
        }
        let child = Pidl(one[0]);
        if f(&bin, child.0)? {
            return Ok(true);
        }
    }
}

unsafe fn undelete(bin: &IShellFolder2, child: *const ITEMIDLIST) -> io::Result<()> {
    let menu: IContextMenu = bin.GetUIObjectOf(HWND::default(), &[child], None).map_err(io_err)?;
    let popup = CreatePopupMenu().map_err(io_err)?;
    let result = (|| {
        menu.QueryContextMenu(popup, 0, 1, 0x7FFF, CMF_NORMAL).ok().map_err(io_err)?;
        let info = CMINVOKECOMMANDINFO {
            cbSize: std::mem::size_of::<CMINVOKECOMMANDINFO>() as u32,
            fMask: CMIC_MASK_FLAG_NO_UI,
            lpVerb: s!("undelete"),
            nShow: SW_HIDE.0,
            ..Default::default()
        };
        menu.InvokeCommand(&info).map_err(io_err)
    })();
    let _ = DestroyMenu(popup);
    result
}

/// Put a recycled file back where it came from. Matches the Recycle Bin item
/// by original path (case-insensitive) and a deletion time within ±5 s of
/// `deleted_at` (unix seconds); the newest such item wins if several match.
/// `Ok(false)` when no such item is in the Recycle Bin any more; an
/// `AlreadyExists` error when something occupies `original` (nothing is restored).
pub fn restore_from_recycle(original: &Path, deleted_at: i64) -> io::Result<bool> {
    if verbatim(original).exists() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} exists; not restoring over it", original.display()),
        ));
    }
    if !start_restore(original, deleted_at)? {
        return Ok(false);
    }
    // The verb can return before the file is back; wait for it.
    if wait_for(original, RESTORE_WAIT) {
        return Ok(true);
    }
    Err(io::Error::other(format!("restore of {} did not complete", original.display())))
}

/// How long a plain restore waits for the file to show up.
const RESTORE_WAIT: Duration = Duration::from_secs(10);
/// How long a restore that displaced an occupant waits before putting the
/// occupant back (a restore landing after that would meet a name conflict).
const RESTORE_WAIT_LONG: Duration = Duration::from_secs(30);

fn wait_for(p: &Path, limit: Duration) -> bool {
    let target = verbatim(p);
    let start = Instant::now();
    loop {
        if target.exists() {
            return true;
        }
        if start.elapsed() >= limit {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Find the Recycle Bin item for `original` deleted around `deleted_at` and
/// invoke its "restore" verb. `Ok(false)` when there is no such item. The
/// restore itself may complete asynchronously.
fn start_restore(original: &Path, deleted_at: i64) -> io::Result<bool> {
    // The bin has the long names, however the file was called when it went there.
    let want = fold(long_name_of_gone(original).as_os_str());
    let _com = Com::init();
    unsafe {
        // Pass 1: find the best match (the bin can hold several copies of a path).
        let mut best: Option<i64> = None;
        walk_bin(&mut |bin, child| {
            let item = bin_item(bin, child);
            if let Some(t) = item.deleted_at {
                if (t - deleted_at).abs() <= DELETED_AT_TOLERANCE_SECS
                    && item.paths.iter().any(|p| fold(OsStr::new(p)) == want)
                    && best.is_none_or(|b| t > b)
                {
                    best = Some(t);
                }
            }
            Ok(false)
        })?;
        let Some(when) = best else { return Ok(false) };
        // Pass 2: restore that item.
        walk_bin(&mut |bin, child| {
            let item = bin_item(bin, child);
            if item.deleted_at == Some(when) && item.paths.iter().any(|p| fold(OsStr::new(p)) == want) {
                undelete(bin, child)?;
                return Ok(true);
            }
            Ok(false)
        })
    }
}

/// Diagnostics: what the Recycle Bin reports for up to `limit` items.
#[doc(hidden)]
pub fn recycle_bin_debug(limit: usize) -> Vec<String> {
    let _com = Com::init();
    let mut out = Vec::new();
    let r = unsafe {
        walk_bin(&mut |bin, child| {
            let item = bin_item(bin, child);
            let raw_time = detail(bin, child, &SCID_DATE_DELETED).map(|mut v| {
                let utc = VariantToFileTime(&v, PSTF_UTC).ok().map(filetime_to_unix);
                let _ = VariantClear(&mut v);
                utc
            });
            out.push(format!(
                "paths={:?} location={:?} name={:?} deleted_at={:?} raw={raw_time:?} now={}",
                item.paths,
                detail_string(bin, child, &SCID_ORIGINAL_LOCATION),
                detail_string(bin, child, &PKEY_FILE_NAME),
                item.deleted_at,
                now_unix(),
            ));
            Ok(out.len() >= limit)
        })
    };
    if let Err(e) = r {
        out.push(format!("error: {e}"));
    }
    out
}


// ---------------------------------------------------------------- volumes

/// Root of the volume holding `p`: `C:\` or `\server\share\`.
pub fn volume_root(p: &Path) -> Option<PathBuf> {
    let p = canonical(p);
    let mut root = PathBuf::new();
    for c in p.components() {
        match c {
            Component::Prefix(_) => root.push(c.as_os_str()),
            Component::RootDir => {
                root.push(c.as_os_str());
                return Some(root);
            }
            _ => break,
        }
    }
    None
}

fn drive_type(root: &Path) -> u32 {
    let w = wide(root);
    unsafe { GetDriveTypeW(PCWSTR(w.as_ptr())) }
}

/// The volume `p` would live on does not exist (drive letter not mounted,
/// removable drive unplugged): `GetDriveTypeW == DRIVE_NO_ROOT_DIR`.
pub fn drive_missing(p: &Path) -> bool {
    match volume_root(p) {
        Some(root) => drive_type(&root) == DRIVE_NO_ROOT_DIR,
        None => true,
    }
}

/// Is `err` a "disk full" failure (`ERROR_DISK_FULL` / `ERROR_HANDLE_DISK_FULL`)?
pub fn is_disk_full(err: &io::Error) -> bool {
    matches!(err.raw_os_error(), Some(c) if c == ERROR_DISK_FULL.0 as i32 || c == ERROR_HANDLE_DISK_FULL.0 as i32)
}

const MIB: u64 = 1024 * 1024;

/// Room left on a full drive before a rule that waits for it goes on, on top
/// of the file that did not fit.
const FREE_RESERVE: u64 = MIB;

/// Can the volume of `p` take `size` more bytes (for this user, quota included)?
pub fn has_room(p: &Path, size: u64) -> bool {
    let Some(root) = volume_root(p) else { return false };
    let w = wide(&root);
    let mut free = 0u64;
    unsafe { GetDiskFreeSpaceExW(PCWSTR(w.as_ptr()), Some(&mut free), None, None) }.is_ok()
        && free >= size.saturating_add(FREE_RESERVE)
}

/// Paths this long (UTF-16 units, without the `\\?\` prefix) are never recycled.
pub const MAX_RECYCLE_PATH: usize = 260;

/// Per-volume Recycle Bin settings from the registry: `(nuke_on_delete, max_capacity_bytes)`.
fn bin_settings(root: &Path) -> Option<(bool, Option<u64>)> {
    let mut name = [0u16; 64];
    let w = wide(root);
    unsafe { GetVolumeNameForVolumeMountPointW(PCWSTR(w.as_ptr()), &mut name).ok()? };
    let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
    let vol = String::from_utf16_lossy(&name[..len]);
    // `\?\Volume{guid}\` → `{guid}`
    let guid = &vol[vol.find('{')?..=vol.rfind('}')?];
    let key = wide(format!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\{guid}"));
    let dword = |value: &str| -> Option<u32> {
        let v = wide(value);
        let mut data = 0u32;
        let mut size = std::mem::size_of::<u32>() as u32;
        let r = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                PCWSTR(key.as_ptr()),
                PCWSTR(v.as_ptr()),
                RRF_RT_REG_DWORD,
                None,
                Some(&mut data as *mut u32 as *mut _),
                Some(&mut size),
            )
        };
        (r.is_ok()).then_some(data)
    };
    Some((dword("NukeOnDelete").unwrap_or(0) != 0, dword("MaxCapacity").map(|mb| u64::from(mb) * MIB)))
}

/// Can `p` (of `size` bytes) go to the Recycle Bin without the shell asking
/// anything? Only fixed drives with a working Recycle Bin qualify; the
/// per-volume "don't move files to the Recycle Bin" switch and maximum size
/// are honoured (an unknown maximum is taken as 5 % of the volume, below the
/// Windows default). Removable, network and unknown drives return `false`,
/// as do paths of [`MAX_RECYCLE_PATH`] units or more and anything that
/// cannot be checked: callers then send the file to
/// Review instead of risking `FOF_WANTNUKEWARNING`'s prompt.
pub fn can_recycle(p: &Path, size: u64) -> bool {
    bin_space(p).is_some_and(|(max, _)| size <= max)
}

/// Like [`can_recycle`], and nothing that is in the Recycle Bin now has to go
/// for it: Windows drops the oldest files when the bin is full.
pub fn fits_in_bin(p: &Path, size: u64) -> bool {
    bin_space(p).is_some_and(|(max, used)| size <= max.saturating_sub(used))
}

/// `(maximum, used)` bytes of the Recycle Bin `p` would go to, if it can.
fn bin_space(p: &Path) -> Option<(u64, u64)> {
    // The shell cannot recycle paths of MAX_PATH or more; it would delete
    // them permanently (after asking).
    if canonical(p).as_os_str().encode_wide().count() >= MAX_RECYCLE_PATH {
        return None;
    }
    let root = volume_root(p)?;
    if drive_type(&root) != DRIVE_FIXED {
        return None;
    }
    let w = wide(&root);
    let mut info = SHQUERYRBINFO { cbSize: std::mem::size_of::<SHQUERYRBINFO>() as u32, ..Default::default() };
    if unsafe { SHQueryRecycleBinW(PCWSTR(w.as_ptr()), &mut info) }.is_err() {
        return None;
    }
    let (nuke, max) = bin_settings(&root).unwrap_or((false, None));
    if nuke {
        return None;
    }
    let max = max.unwrap_or_else(|| {
        let mut total = 0u64;
        match unsafe { GetDiskFreeSpaceExW(PCWSTR(w.as_ptr()), None, Some(&mut total), None) } {
            Ok(()) => total / 20,
            Err(_) => 0,
        }
    });
    Some((max, info.i64Size.max(0) as u64))
}

/// Suffix of the temporary name an occupant gets while a recycled file is
/// restored over its spot (see [`restore_from_recycle_unique`]).
pub const UNDO_ASIDE_SUFFIX: &str = ".nousort-undo";

/// Rename `src` to `dir\name`, or its first free ` (n)` variant (never
/// replacing anything; `extra` names count as taken too). Same volume only.
fn rename_free(src: &Path, dir: &Path, name: &str, extra: &[&str]) -> io::Result<PathBuf> {
    let mut taken = NameSet::read(dir)?.0;
    taken.extend(extra.iter().map(|n| fold(OsStr::new(n))));
    move_into(src, dir, name, Conflict::Number, &mut taken, false)?
        .ok_or_else(|| io::Error::other(format!("no free name for {name} in {}", dir.display())))
}

/// Rename `src` to exactly `target` without replacing anything.
fn rename_exact(src: &Path, target: &Path) -> io::Result<()> {
    unsafe { MoveFileExW(PCWSTR(long(src).as_ptr()), PCWSTR(long(target).as_ptr()), MOVEFILE_WRITE_THROUGH) }
        .map_err(io_err)
}

/// Put the occupant at `aside` back at `original`. Should a (late) restore
/// have put a file at `original` meanwhile, that file is first renamed to a
/// free ` (n)` name, which is returned. Nothing is ever overwritten; if the
/// spot keeps getting taken the occupant ends up under a ` (n)` name instead.
fn put_back(aside: &Path, original: &Path, dir: &Path, name: &str) -> io::Result<Option<PathBuf>> {
    let lost = |e: io::Error| {
        io::Error::new(e.kind(), format!("could not put {} back ({e}); it is at {}", original.display(), aside.display()))
    };
    let mut late = None;
    for _ in 0..3 {
        if late.is_none() && verbatim(original).exists() {
            late = Some(rename_free(original, dir, name, &[name]).map_err(|e| {
                io::Error::new(
                    e.kind(),
                    format!(
                        "could not move the restored {} aside ({e}); the file it displaced is at {}",
                        original.display(),
                        aside.display()
                    ),
                )
            })?);
        }
        match rename_exact(aside, original) {
            Ok(()) => return Ok(late),
            Err(e) if matches!(e.raw_os_error(), Some(ERROR_FILE_EXISTS | ERROR_ALREADY_EXISTS)) => continue,
            Err(e) => return Err(lost(e)),
        }
    }
    // Something keeps taking the name: keep the occupant under a free variant.
    rename_free(aside, dir, name, &[name]).map_err(lost)?;
    Ok(late)
}

/// Undo of a recycled file whose original spot is taken: restore it under the
/// first free ` (n)` name next to the original. The occupant is renamed aside
/// (to `<name>.nousort-undo`) for the moment of the restore (the shell can only
/// restore to the original path) and put back right after. Returns the
/// restored file's path, `Ok(None)` if the item is no longer in the Recycle
/// Bin. No rename ever replaces a file. On error the occupant is back at its
/// place when possible; otherwise the error says where it is.
pub fn restore_from_recycle_unique(original: &Path, deleted_at: i64) -> io::Result<Option<PathBuf>> {
    let original = canonical(original);
    if !verbatim(&original).exists() {
        return Ok(restore_from_recycle(&original, deleted_at)?.then_some(original));
    }
    let dir = original.parent().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no parent folder"))?;
    let name = original.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let aside = rename_free(&original, dir, &format!("{name}{UNDO_ASIDE_SUFFIX}"), &[])?;
    let started = match start_restore(&original, deleted_at) {
        Ok(started) => started,
        Err(e) => {
            put_back(&aside, &original, dir, &name)?;
            return Err(e);
        }
    };
    if !started {
        put_back(&aside, &original, dir, &name)?;
        return Ok(None);
    }
    if !wait_for(&original, RESTORE_WAIT_LONG) {
        // Gave up waiting. A restore that lands now is moved to a free name
        // by `put_back` before the occupant returns.
        return match put_back(&aside, &original, dir, &name)? {
            Some(late) => Ok(Some(late)),
            None => Err(io::Error::other(format!("restore of {} did not complete", original.display()))),
        };
    }
    // The restored file is at `original`; give it a free name, then put the
    // occupant back.
    let target = rename_free(&original, dir, &name, &[&name]).map_err(|e| {
        io::Error::new(
            e.kind(),
            format!(
                "restored {} but could not rename it ({e}); the file it displaced is at {}",
                original.display(),
                aside.display()
            ),
        )
    })?;
    put_back(&aside, &original, dir, &name)?;
    Ok(Some(target))
}

/// Is `name` an undo aside name (`x.nousort-undo` or a ` (n)` variant of it)?
pub fn is_undo_leftover(name: &OsStr) -> bool {
    let n = fold(name);
    let base = match n.strip_suffix(')').and_then(|r| r.rsplit_once(" (")) {
        Some((base, digits)) if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) => base,
        _ => n.as_str(),
    };
    base.ends_with(UNDO_ASIDE_SUFFIX) && base.len() > UNDO_ASIDE_SUFFIX.len()
}

/// Leftover undo aside files directly in `dir` (an undo that could not put
/// a displaced file back).
pub fn undo_leftovers(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = fs::read_dir(verbatim(dir)) else { return Vec::new() };
    let dir = canonical(dir);
    rd.filter_map(|e| e.ok()).filter(|e| is_undo_leftover(&e.file_name())).map(|e| dir.join(e.file_name())).collect()
}
