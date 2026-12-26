//! Single instance and messages from `nousortctl` / a second `nousort` launch
//! to the running engine (WM_COPYDATA to the hidden controller window).
//!
//! Protocol: the payload is the UTF-8 command text ([`Command::encode`]) with
//! `dwData = COPYDATA_TAG`. The engine's window procedure decodes it with
//! [`decode`] and returns `LRESULT(1)` when it accepted the command, `0`
//! otherwise.
//!
//! `status` reply: WM_COPYDATA can only return an integer, so for
//! [`Command::Status`] the engine writes its one-line state to
//! [`paths::status_file`] with [`write_status`] *before* returning 1 (the
//! message is synchronous). [`query_status`] removes any stale file, sends
//! `status`, and reads the file back. Both sides resolve the same file because
//! they share `%APPDATA%` (or the same `NOUSORT_CONFIG_DIR`).
//!
//! `sort <paths>` has a message of its own ([`SORT_TAG`]) with the paths as
//! JSON ([`crate::core::request`]).
//!
//! An engine that is quitting refuses everything but `status` and `quit`; the
//! process that asked takes its place ([`hand_over`]).

use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, LPARAM, WPARAM};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, FindWindowW, GetWindowThreadProcessId, SendMessageTimeoutW, SMTO_ABORTIFHUNG, WM_COPYDATA,
};

use crate::core::request::{self, Handed};
use crate::paths;

pub const COPYDATA_TAG: usize = 0x4E53_0001;
/// Paths to sort once.
pub const SORT_TAG: usize = 0x4E53_0002;

/// NUL-terminated UTF-16, kept for the life of the process.
fn wide_z(s: String) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Name of the controller window class: `nousort-controller`, plus
/// [`paths::instance_suffix`] in a sandbox (so `nousortctl` with the same
/// `NOUSORT_CONFIG_DIR` finds the same instance, and no other).
pub fn controller_class() -> PCWSTR {
    static NAME: OnceLock<Vec<u16>> = OnceLock::new();
    PCWSTR(NAME.get_or_init(|| wide_z(format!("nousort-controller{}", paths::instance_suffix()))).as_ptr())
}

const SEND_TIMEOUT_MS: u32 = 5000;
/// How long a nousort that is still starting, or quitting, is waited for.
const WAIT: Duration = Duration::from_secs(10);

/// A command for the running engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Settings,
    Tidy,
    /// Pause for N minutes, or until resumed.
    Pause(Option<u32>),
    Resume,
    Scan,
    /// Undo the last session, or the one given.
    Undo(Option<u64>),
    Quit,
    Status,
}

impl Command {
    /// `settings`, `tidy`, `pause`, `pause 60`, `resume`, `scan`, `undo`, `undo 1234`, `quit`,
    /// `status` (case-insensitive, surrounding blanks ignored).
    pub fn parse(text: &str) -> Option<Command> {
        let mut words = text.split_whitespace();
        let verb = words.next()?.to_ascii_lowercase();
        let arg = words.next();
        if words.next().is_some() {
            return None;
        }
        let plain = |c: Command| if arg.is_none() { Some(c) } else { None };
        match verb.as_str() {
            "settings" => plain(Command::Settings),
            "tidy" => plain(Command::Tidy),
            "pause" => match arg {
                None => Some(Command::Pause(None)),
                Some(a) => a.parse().ok().map(|m| Command::Pause(Some(m))),
            },
            "resume" => plain(Command::Resume),
            "scan" => plain(Command::Scan),
            "undo" => match arg {
                None => Some(Command::Undo(None)),
                Some(a) => a.parse().ok().map(|s| Command::Undo(Some(s))),
            },
            "quit" => plain(Command::Quit),
            "status" => plain(Command::Status),
            _ => None,
        }
    }

    pub fn encode(&self) -> String {
        match self {
            Command::Settings => "settings".into(),
            Command::Tidy => "tidy".into(),
            Command::Pause(None) => "pause".into(),
            Command::Pause(Some(m)) => format!("pause {m}"),
            Command::Resume => "resume".into(),
            Command::Scan => "scan".into(),
            Command::Undo(None) => "undo".into(),
            Command::Undo(Some(s)) => format!("undo {s}"),
            Command::Quit => "quit".into(),
            Command::Status => "status".into(),
        }
    }
}

pub struct InstanceLock(HANDLE);

impl Drop for InstanceLock {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// `Some(lock)` when this is the only engine instance for the user session.
pub fn acquire() -> Option<InstanceLock> {
    claim("nousort-engine")
}

/// `Some(lock)` when no other process shows a message now: Explorer starts one
/// for each selected file, and the user wants to be told once.
pub fn acquire_message() -> Option<InstanceLock> {
    claim("nousort-message")
}

/// `Local\<name>`, plus [`paths::instance_suffix`] in a sandbox.
fn claim(name: &str) -> Option<InstanceLock> {
    let name = wide_z(format!("Local\\{name}{}", paths::instance_suffix()));
    unsafe {
        let h = CreateMutexW(None, true, PCWSTR(name.as_ptr())).ok()?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = CloseHandle(h);
            None
        } else {
            Some(InstanceLock(h))
        }
    }
}

pub fn is_running() -> bool {
    unsafe { FindWindowW(controller_class(), None).is_ok() }
}

/// Send a command; `true` when the engine received and accepted it.
pub fn send(command: Command) -> bool {
    send_bytes(COPYDATA_TAG, command.encode().as_bytes())
}

/// Have the engine sort `paths` once; `true` when it accepted them all.
pub fn send_paths(paths: &[PathBuf]) -> bool {
    let messages = request::encode(paths);
    !messages.is_empty() && messages.iter().all(|m| send_bytes(SORT_TAG, m))
}

/// A request for the engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    Command(Command),
    /// Paths to sort once ([`request::encode`]).
    Sort(Vec<u8>),
}

/// Give `messages` to the running engine, or become the engine if there is none
/// (any more).
pub fn hand_over(messages: Vec<Message>) -> Handed<InstanceLock, Message> {
    let started = Instant::now();
    let mut undo_sent = false;
    let send = |m: &Message| match m {
        // One that did not answer in time may still do it: never twice.
        Message::Command(Command::Undo(_)) if undo_sent => false,
        Message::Command(c) => {
            undo_sent = is_running();
            send(*c)
        }
        Message::Sort(bytes) => send_bytes(SORT_TAG, bytes),
    };
    request::hand_over(messages, send, acquire, || {
        std::thread::sleep(Duration::from_millis(100));
        started.elapsed() < WAIT
    })
}

fn send_bytes(tag: usize, bytes: &[u8]) -> bool {
    unsafe {
        let Ok(hwnd) = FindWindowW(controller_class(), None) else { return false };
        // Let the running instance bring its settings window to the front
        // (Windows only allows that when the foreground process hands it over).
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid != 0 {
            let _ = AllowSetForegroundWindow(pid);
        }
        let data = COPYDATASTRUCT { dwData: tag, cbData: bytes.len() as u32, lpData: bytes.as_ptr() as *mut _ };
        let mut result = 0usize;
        let delivered = SendMessageTimeoutW(
            hwnd,
            WM_COPYDATA,
            WPARAM(0),
            LPARAM(&data as *const _ as isize),
            SMTO_ABORTIFHUNG,
            SEND_TIMEOUT_MS,
            Some(&mut result),
        )
        .0 != 0;
        delivered && result == 1
    }
}

/// Ask the engine for its state line; `None` if it is not running or did not answer.
pub fn query_status() -> Option<String> {
    let file = paths::status_file();
    let _ = fs::remove_file(&file);
    if !send(Command::Status) {
        return None;
    }
    fs::read_to_string(&file).ok()
}

/// Engine side of `status`: write the reply before returning from WM_COPYDATA.
pub fn write_status(line: &str) -> io::Result<()> {
    let file = paths::status_file();
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir)?;
    }
    let tmp = file.with_extension("txt.tmp");
    fs::write(&tmp, line)?;
    fs::rename(&tmp, &file)
}

/// Decode a WM_COPYDATA `lParam` into a command (`None` for foreign or bad data).
///
/// # Safety
/// `lparam` must be the `lParam` of a WM_COPYDATA message being handled, i.e.
/// null or a pointer to a valid `COPYDATASTRUCT`.
pub unsafe fn decode(lparam: LPARAM) -> Option<Command> {
    Command::parse(std::str::from_utf8(payload(lparam, COPYDATA_TAG, 256)?).ok()?)
}

/// The same for the paths of a [`SORT_TAG`] message.
///
/// # Safety
/// As for [`decode`].
pub unsafe fn decode_paths(lparam: LPARAM) -> Option<Vec<PathBuf>> {
    request::decode(payload(lparam, SORT_TAG, request::MAX_BYTES)?)
}

unsafe fn payload<'a>(lparam: LPARAM, tag: usize, max: usize) -> Option<&'a [u8]> {
    let data = (lparam.0 as *const COPYDATASTRUCT).as_ref()?;
    if data.dwData != tag || data.lpData.is_null() || data.cbData as usize > max {
        return None;
    }
    Some(std::slice::from_raw_parts(data.lpData as *const u8, data.cbData as usize))
}
