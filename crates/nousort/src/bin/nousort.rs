//! GUI entry point: runs the file organizer engine with a tray icon.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    nousort::cli::main(nousort::cli::Frontend::Gui)
}

#[cfg(not(windows))]
fn main() {
    eprintln!("nousort only runs on Windows");
    std::process::exit(1);
}
