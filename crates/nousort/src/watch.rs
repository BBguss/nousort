//! Folder watchers: one thread per watched folder running overlapped
//! `ReadDirectoryChangesW` with a 64 KiB buffer.
//!
//! Every change is reported as [`WatchEvent::Changed`] with the full path of
//! the entry (added, modified, renamed to, or removed: the engine looks at the
//! path to find out what happened). When the buffer overflows, or Windows says
//! it dropped events (`ERROR_NOTIFY_ENUM_DIR`), [`WatchEvent::Overflow`] tells
//! the engine to rescan the whole folder.

use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_NOTIFY_ENUM_DIR, ERROR_OPERATION_ABORTED, HANDLE, WAIT_FAILED, WAIT_OBJECT_0,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadDirectoryChangesW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED, FILE_LIST_DIRECTORY,
    FILE_NOTIFY_CHANGE, FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE,
    FILE_NOTIFY_CHANGE_SIZE, FILE_NOTIFY_INFORMATION, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_EXISTING,
};
use windows::Win32::System::Threading::{
    CreateEventW, SetEvent, WaitForMultipleObjects, WaitForSingleObject, INFINITE,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

use crate::fsops;

/// What a watcher reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchEvent {
    /// Something happened to this entry (canonical path, no `\\?\` prefix).
    Changed(PathBuf),
    /// Events were lost for this watched folder: rescan it.
    Overflow(PathBuf),
}

/// Bytes in the change buffer (DWORD-aligned, as the API requires).
const BUFFER_BYTES: usize = 64 * 1024;

/// An owned Win32 handle that may be moved to the watcher thread.
struct Owned(HANDLE);

// SAFETY: kernel handles are process-wide; the watcher thread is the only user
// of the directory handle, and events are safe to signal from any thread.
unsafe impl Send for Owned {}
unsafe impl Sync for Owned {}

impl Drop for Owned {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

/// A running watcher; [`Watcher::stop`] (or drop) ends its thread.
pub struct Watcher {
    root: PathBuf,
    stop_event: Option<std::sync::Arc<Owned>>,
    thread: Option<JoinHandle<()>>,
    /// Why the watch could not start.
    error: Option<String>,
    /// Why the running watch ended on its own (set by the thread).
    died: Arc<Mutex<Option<String>>>,
}

impl Watcher {
    /// Watch `root` (and everything below it when `recursive`). Returns once
    /// the watch is armed, so changes made after `start` returns are seen. If
    /// the folder cannot be opened the watcher is inert and [`Watcher::error`]
    /// says why.
    pub fn start(root: PathBuf, recursive: bool, tx: Sender<WatchEvent>) -> Watcher {
        let root = fsops::canonical(&root);
        let stop = match unsafe { CreateEventW(None, true, false, PCWSTR::null()) } {
            Ok(h) => std::sync::Arc::new(Owned(h)),
            Err(e) => return Watcher::failed(root, format!("cannot create stop event: {e}")),
        };
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
        let thread_root = root.clone();
        let thread_stop = stop.clone();
        let died = Arc::new(Mutex::new(None));
        let thread_died = died.clone();
        let thread = std::thread::Builder::new().name("nousort-watch".into()).spawn(move || {
            let result = run(&thread_root, recursive, &tx, &thread_stop, ready_tx);
            if let Err(e) = result {
                if !stopping(&thread_stop) {
                    log::warn!("watch on {} ended: {e}", thread_root.display());
                    if let Ok(mut d) = thread_died.lock() {
                        *d = Some(e);
                    }
                    // Whatever happened since the last event is unknown: rescan.
                    let _ = tx.send(WatchEvent::Overflow(thread_root.clone()));
                }
            }
        });
        let thread = match thread {
            Ok(t) => t,
            Err(e) => return Watcher::failed(root, format!("cannot start watcher thread: {e}")),
        };
        let error = match ready_rx.recv() {
            Ok(Ok(())) => None,
            Ok(Err(e)) => Some(e),
            Err(_) => Some("watcher thread ended early".to_string()),
        };
        if let Some(e) = &error {
            log::warn!("cannot watch {}: {e}", root.display());
        } else {
            log::info!("watching {}{}", root.display(), if recursive { " (with subfolders)" } else { "" });
        }
        Watcher { root, stop_event: Some(stop), thread: Some(thread), error, died }
    }

    fn failed(root: PathBuf, error: String) -> Watcher {
        log::warn!("cannot watch {}: {error}", root.display());
        Watcher { root, stop_event: None, thread: None, error: Some(error), died: Arc::default() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Why the folder is not being watched, if it is not: the watch could
    /// not start, or it ended on its own (folder deleted, drive gone, wait
    /// failed).
    pub fn error(&self) -> Option<String> {
        if let Some(e) = &self.error {
            return Some(e.clone());
        }
        if let Some(e) = self.died.lock().ok().and_then(|d| d.clone()) {
            return Some(e);
        }
        if self.stop_event.is_some() && self.thread.as_ref().is_some_and(|t| t.is_finished()) {
            return Some("the watch ended".to_string());
        }
        None
    }

    /// Stop watching and wait for the thread to end.
    pub fn stop(&mut self) {
        if let Some(stop) = self.stop_event.take() {
            unsafe {
                let _ = SetEvent(stop.0);
            }
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Has [`Watcher::stop`] been called?
fn stopping(stop: &Owned) -> bool {
    (unsafe { WaitForSingleObject(stop.0, 0) }) == WAIT_OBJECT_0
}

/// The watch loop. `Ok` when told to stop or nobody listens any more; `Err`
/// with the reason when the watch ended by itself.
fn run(
    root: &Path,
    recursive: bool,
    tx: &Sender<WatchEvent>,
    stop: &Owned,
    ready: Sender<Result<(), String>>,
) -> Result<(), String> {
    let dir = unsafe {
        CreateFileW(
            PCWSTR(fsops::long(root).as_ptr()),
            FILE_LIST_DIRECTORY.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
            None,
        )
    };
    let dir = match dir {
        Ok(h) => Owned(h),
        Err(e) => {
            let _ = ready.send(Err(e.message()));
            return Ok(());
        }
    };
    let io_event = match unsafe { CreateEventW(None, true, false, PCWSTR::null()) } {
        Ok(h) => Owned(h),
        Err(e) => {
            let _ = ready.send(Err(e.message()));
            return Ok(());
        }
    };
    let filter: FILE_NOTIFY_CHANGE = FILE_NOTIFY_CHANGE_FILE_NAME
        | FILE_NOTIFY_CHANGE_DIR_NAME
        | FILE_NOTIFY_CHANGE_SIZE
        | FILE_NOTIFY_CHANGE_LAST_WRITE;
    let mut buf = vec![0u32; BUFFER_BYTES / 4];
    let mut ready = Some(ready);

    loop {
        let mut ov = OVERLAPPED { hEvent: io_event.0, ..Default::default() };
        let armed = unsafe {
            ReadDirectoryChangesW(
                dir.0,
                buf.as_mut_ptr().cast(),
                BUFFER_BYTES as u32,
                recursive,
                filter,
                None,
                Some(&mut ov),
                None,
            )
        };
        if let Err(e) = armed {
            return match ready.take() {
                Some(r) => {
                    let _ = r.send(Err(e.message()));
                    Ok(())
                }
                // The folder went away (deleted, drive removed).
                None => Err(e.message()),
            };
        }
        if let Some(r) = ready.take() {
            let _ = r.send(Ok(()));
        }

        let handles = [io_event.0, stop.0];
        let woke = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
        if woke != WAIT_OBJECT_0 {
            // Stop requested (or the wait failed): cancel the read and wait for it
            // to finish so the kernel no longer writes into `buf`.
            let failed = (woke == WAIT_FAILED).then(windows::core::Error::from_thread);
            unsafe {
                let _ = CancelIoEx(dir.0, Some(&ov));
                let mut n = 0u32;
                let _ = GetOverlappedResult(dir.0, &ov, &mut n, true);
            }
            return match failed {
                Some(e) => Err(format!("waiting for changes failed: {}", e.message())),
                None if woke.0 == WAIT_OBJECT_0.0 + 1 => Ok(()),
                None => Err(format!("unexpected wait result {}", woke.0)),
            };
        }
        let mut bytes = 0u32;
        let done = unsafe { GetOverlappedResult(dir.0, &ov, &mut bytes, false) };
        if let Err(e) = done {
            let code = e.code();
            if code == ERROR_OPERATION_ABORTED.to_hresult() {
                return Err("the watch was cancelled".to_string());
            }
            if code == ERROR_NOTIFY_ENUM_DIR.to_hresult() {
                if tx.send(WatchEvent::Overflow(root.to_path_buf())).is_err() {
                    return Ok(());
                }
                continue;
            }
            return Err(e.message());
        }
        if bytes == 0 {
            // The buffer was too small for everything that happened.
            log::debug!("watch buffer overflow on {}", root.display());
            if tx.send(WatchEvent::Overflow(root.to_path_buf())).is_err() {
                return Ok(());
            }
            continue;
        }
        if !deliver(root, &buf, bytes as usize, tx) {
            return Ok(());
        }
    }
}

/// Walk the `FILE_NOTIFY_INFORMATION` records; `false` once the receiver is gone.
fn deliver(root: &Path, buf: &[u32], len: usize, tx: &Sender<WatchEvent>) -> bool {
    let base = buf.as_ptr().cast::<u8>();
    let mut offset = 0usize;
    loop {
        if offset + std::mem::size_of::<FILE_NOTIFY_INFORMATION>() > len {
            return true;
        }
        // SAFETY: the kernel wrote `len` bytes of DWORD-aligned records into `buf`.
        let info = unsafe { &*(base.add(offset) as *const FILE_NOTIFY_INFORMATION) };
        let name_at = offset + std::mem::offset_of!(FILE_NOTIFY_INFORMATION, FileName);
        let name_len = info.FileNameLength as usize / 2;
        if name_at + name_len * 2 > len {
            return true;
        }
        // The name runs past the declared one-element array: derive the
        // pointer from the buffer, not from the field.
        let name = unsafe { std::slice::from_raw_parts(base.add(name_at).cast::<u16>(), name_len) };
        // Raw UTF-16 (names may hold unpaired surrogates), not a lossy String.
        let rel = std::ffi::OsString::from_wide(name);
        let mut path = root.join(&rel);
        // Short (8.3) names such as `REPORT~1.PDF` are expanded to the real name.
        if name.contains(&u16::from(b'~')) {
            if let Some(full) = fsops::long_name(&path) {
                // Only below the root: the engine knows that one as it was given
                // to it, and it can have short names of its own.
                let below = full.components().count().saturating_sub(Path::new(&rel).components().count());
                path = root.join(full.components().skip(below).collect::<PathBuf>());
            }
        }
        let partial = path.file_name().and_then(|n| n.to_str()).is_some_and(fsops::is_partial);
        if !partial && tx.send(WatchEvent::Changed(path)).is_err() {
            return false;
        }
        if info.NextEntryOffset == 0 {
            return true;
        }
        offset += info.NextEntryOffset as usize;
    }
}
