//! Console entry point for scripting: `nousortctl status | pause | resume | ...`.

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    nousort::cli::main(nousort::cli::Frontend::Console)
}

#[cfg(not(windows))]
fn main() {
    eprintln!("nousortctl only runs on Windows");
    std::process::exit(1);
}
