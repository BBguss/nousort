//! Entry points of the two binaries.
//!
//! - `nousort [settings]`: starts the engine with its tray icon. When it is
//!   already running, the new process asks the running one to open settings
//!   (or runs the given command there) and exits. When that one is quitting,
//!   the new process takes its place.
//! - `nousort sort <paths>`: sorts files and folders once (the Explorer entry).
//! - `nousortctl <status|tidy|pause [min]|resume|scan|undo|settings|quit>`:
//!   talks to the running engine over WM_COPYDATA.
//! - `nousortctl <preview|history|stats|large|empty>`: only looks, and works
//!   without the engine (see [`crate::ctl`]).

use std::path::PathBuf;
use std::process::ExitCode;

use nousort_core::request::{self, Handed};
use nousort_core::tr;
use windows::core::HSTRING;
use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};

use crate::app::{self, App};
use crate::instance::{self, Command, Message};
use crate::{ctl, logging, paths};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Frontend {
    Gui,
    Console,
}

const USAGE: &str = "usage: nousortctl <command>

commands:
  status          print what nousort is doing
  tidy            sort everything in the watched folders now
  pause [min]     pause for <min> minutes, or until resumed
  resume          resume after a pause
  scan            scan fixed drives for duplicates (report only)
  undo [session]  undo the last session, or the one with this number
  sort <paths>    sort these files, or the files in these folders, once
  settings        open the settings window
  quit            stop nousort

only looking, also while nousort is not running (--json for programs):
  preview         what would happen to the files in the watched folders
  history [text]  what was done, newest first, with session numbers
  stats           files sorted and space freed
  large <folder>  the largest files below a folder
  empty <folder>  the empty folders below a folder";

/// The paths of `sort <paths>`, made absolute.
fn sort_paths(args: &[String]) -> Option<Vec<PathBuf>> {
    let (verb, paths) = args.split_first()?;
    (verb == "sort").then(|| paths.iter().filter_map(|p| std::path::absolute(p).ok()).collect())
}

pub fn main(frontend: Frontend) -> ExitCode {
    let args: Vec<String> = std::env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned()).collect();
    match frontend {
        Frontend::Gui => gui(&args),
        Frontend::Console => console(&args),
    }
}

fn verbose(args: &[String]) -> bool {
    args.iter().any(|a| a == "-v" || a == "--verbose")
}

fn gui(args: &[String]) -> ExitCode {
    let sort = sort_paths(args);
    let words: Vec<&str> = args.iter().map(String::as_str).filter(|a| !a.starts_with('-')).collect();
    let command = if words.is_empty() || sort.is_some() { None } else { Command::parse(&words.join(" ")) };
    let open_settings = command == Some(Command::Settings) || args.iter().any(|a| a == "--settings");

    // Already running: hand the request over (a plain second launch opens settings).
    let messages: Vec<Message> = match &sort {
        Some(paths) => request::encode(paths).into_iter().map(Message::Sort).collect(),
        None => vec![Message::Command(command.filter(|c| *c != Command::Status).unwrap_or(Command::Settings))],
    };
    if messages.is_empty() {
        return ExitCode::from(1); // no path nousort takes
    }
    let (_lock, left) = match instance::hand_over(messages) {
        Handed::Sent => return ExitCode::SUCCESS,
        Handed::Start(lock, left) => (lock, left),
        Handed::GaveUp => return no_answer(sort.is_some()),
    };
    if command == Some(Command::Quit) {
        // `nousort quit` with nothing running: nothing to stop, no GUI.
        return ExitCode::SUCCESS;
    }
    logging::init(false, verbose(args));
    log::info!("nousort {} starting (sandbox: {})", env!("CARGO_PKG_VERSION"), paths::is_sandbox());
    let app = match App::new() {
        Ok(a) => a,
        Err(e) => {
            log::error!("cannot start: {e}");
            say(tr!("nousort could not start: {e}", "nousort tidak dapat dimulai: {e}"));
            return ExitCode::from(1);
        }
    };
    for m in left {
        if let Message::Sort(bytes) = m {
            app::sort_soon(request::decode(&bytes).unwrap_or_default());
        }
    }
    let code = app.run(open_settings);
    ExitCode::from(code as u8)
}

fn say(text: String) {
    unsafe {
        MessageBoxW(None, &HSTRING::from(text), &HSTRING::from("nousort"), MB_OK | MB_ICONERROR);
    }
}

/// Messages follow the user's language setting when a config exists.
fn use_language() {
    if let Ok((c, _)) = nousort_core::Config::load_checked(&paths::config_file()) {
        app::apply_language(&c);
    }
}

/// There is a nousort, but it takes nothing and does not go away either.
fn no_answer(sort: bool) -> ExitCode {
    if let Some(_only) = instance::acquire_message() {
        use_language();
        say(if sort {
            tr!(
                "nousort does not answer, so the files have not been sorted so far. Try again in a moment.",
                "nousort tidak menjawab, jadi file belum dirapikan. Coba lagi sebentar lagi."
            )
        } else {
            tr!("nousort does not answer. Try again in a moment.", "nousort tidak menjawab. Coba lagi sebentar lagi.")
        });
    }
    ExitCode::from(1)
}

fn console(args: &[String]) -> ExitCode {
    use_language();
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    if args.iter().any(|a| a == "-V" || a == "--version") {
        println!("nousortctl {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    if let Some(paths) = sort_paths(args) {
        return sort(&paths);
    }
    let words: Vec<&str> = args.iter().map(String::as_str).filter(|a| !a.starts_with('-')).collect();
    if let Some(code) = ctl::run(&words, args.iter().any(|a| a == "--json")) {
        return code;
    }
    if words.is_empty() {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    }
    let Some(cmd) = Command::parse(&words.join(" ")) else {
        eprintln!("{}", tr!("unknown command: {}", "perintah tidak dikenal: {}", words.join(" ")));
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    if !instance::is_running() {
        if cmd == Command::Settings {
            return launch_gui(&["settings"]);
        }
        eprintln!("{}", tr!("nousort is not running", "nousort tidak berjalan"));
        return ExitCode::from(1);
    }
    if cmd == Command::Status {
        return match instance::query_status() {
            Some(line) => {
                println!("{}", line.trim_end());
                ExitCode::SUCCESS
            }
            None => {
                eprintln!("{}", tr!("nousort did not answer", "nousort tidak menjawab"));
                ExitCode::from(1)
            }
        };
    }
    if instance::send(cmd) {
        ExitCode::SUCCESS
    } else {
        eprintln!("{}", tr!("nousort did not accept the command", "nousort tidak menerima perintah"));
        ExitCode::from(1)
    }
}

fn sort(paths: &[PathBuf]) -> ExitCode {
    let missing = paths.iter().find(|p| !p.exists());
    if let Some(p) = missing {
        eprintln!("{}", tr!("not found: {}", "tidak ditemukan: {}", p.display()));
        return ExitCode::from(1);
    }
    if paths.is_empty() {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    }
    if request::encode(paths).is_empty() {
        eprintln!("{}", tr!("nousort takes ordinary paths only", "nousort hanya menerima path biasa"));
        return ExitCode::from(1);
    }
    if instance::send_paths(paths) {
        return ExitCode::SUCCESS;
    }
    // Not running, or quitting: the new one waits for it.
    let paths: Vec<_> = paths.iter().map(|p| p.to_string_lossy()).collect();
    launch_gui(&std::iter::once("sort").chain(paths.iter().map(|p| p.as_ref())).collect::<Vec<_>>())
}

/// Start `nousort.exe` (next to this executable) with `args`.
fn launch_gui(args: &[&str]) -> ExitCode {
    let exe = paths::exe_dir().map(|d| d.join("nousort.exe")).filter(|p| p.exists());
    let Some(exe) = exe else {
        eprintln!("{}", tr!("nousort.exe not found next to nousortctl", "nousort.exe tidak ditemukan di samping nousortctl"));
        return ExitCode::from(1);
    };
    match std::process::Command::new(exe).args(args).spawn() {
        Ok(_) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::from(1)
        }
    }
}
