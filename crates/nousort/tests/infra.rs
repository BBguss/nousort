//! Windows infrastructure tests: sandbox paths, logging, autostart guard, instance.
#![cfg(windows)]

use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use nousort::core::request::Handed;
use nousort::instance::{self, Command, Message};
use nousort::{autostart, logging, paths, shellmenu};

#[test]
fn autostart_entry_follows_a_moved_exe() {
    let own = r#""D:\Apps\nousort\nousort.exe""#;
    let stale = |enabled, stored: Option<&str>| autostart::is_out_of_date(enabled, stored.is_some(), stored, own);
    assert!(stale(true, None));
    assert!(stale(true, Some(r#""C:\Old\nousort.exe""#)), "moved: starts the old place");
    assert!(stale(true, Some(r"D:\Apps\nousort\nousort.exe")), "not quoted");
    assert!(!stale(true, Some(own)));
    assert!(!stale(true, Some(r#""d:\apps\NOUSORT\nousort.exe""#)));
    assert!(stale(false, Some(own)));
    assert!(!stale(false, None));
}

/// Everything that reads `NOUSORT_CONFIG_DIR` lives in one test: the
/// environment is process-wide and tests run on parallel threads.
#[test]
fn sandbox_paths_logging_and_autostart() {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("nousort-test-infra-{}-{nanos}", std::process::id()));
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            std::env::remove_var("NOUSORT_CONFIG_DIR");
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(dir.clone());

    std::env::remove_var("NOUSORT_CONFIG_DIR");
    assert!(!paths::is_sandbox());
    assert!(paths::config_dir().ends_with("nousort"));
    assert_eq!(paths::config_file().file_name().unwrap(), "config.toml");
    assert!(paths::log_file().ends_with(r"nousort\nousort.log"));

    // An empty value does not count as a sandbox.
    std::env::set_var("NOUSORT_CONFIG_DIR", "");
    assert!(!paths::is_sandbox());

    std::env::set_var("NOUSORT_CONFIG_DIR", &dir);
    assert!(paths::is_sandbox());
    assert_eq!(paths::config_dir(), dir);
    assert_eq!(paths::config_file(), dir.join("config.toml"));
    assert_eq!(paths::review_file(), dir.join("review.json"));
    assert_eq!(paths::journal_file(), dir.join("journal.jsonl"));
    assert_eq!(paths::scan_file(), dir.join("scan.json"));
    assert_eq!(paths::status_file(), dir.join("status.txt"));
    assert_eq!(paths::log_file(), dir.join("log").join("nousort.log"));

    // The Run key is never written in the sandbox.
    let before = autostart::is_enabled();
    autostart::set(!before).unwrap();
    assert_eq!(autostart::is_enabled(), before);
    autostart::sync(!before).unwrap();
    assert_eq!(autostart::is_enabled(), before);
    // The same for the Explorer menu.
    let before = shellmenu::is_present();
    shellmenu::sync(!before).unwrap();
    assert_eq!(shellmenu::is_present(), before);

    // The log goes to the sandbox.
    logging::init(false, false);
    log::info!(target: "nousort::test", "sandbox log line {nanos}");
    log::logger().flush();
    let text = fs::read_to_string(paths::log_file()).unwrap();
    assert!(text.contains(&format!("sandbox log line {nanos}")), "{text}");

    // The status reply file round-trips.
    instance::write_status("running, 3 moved today").unwrap();
    assert_eq!(fs::read_to_string(paths::status_file()).unwrap(), "running, 3 moved today");
}

#[test]
fn commands_round_trip() {
    let all = [
        Command::Settings,
        Command::Tidy,
        Command::Pause(None),
        Command::Pause(Some(60)),
        Command::Resume,
        Command::Scan,
        Command::Undo(None),
        Command::Undo(Some(1234)),
        Command::Quit,
        Command::Status,
    ];
    for c in all {
        assert_eq!(Command::parse(&c.encode()), Some(c), "{}", c.encode());
    }
    assert_eq!(Command::parse("pause 15"), Some(Command::Pause(Some(15))));
    assert_eq!(Command::parse("  TIDY "), Some(Command::Tidy));
    assert_eq!(Command::parse("pause soon"), None);
    assert_eq!(Command::parse("tidy now"), None);
    assert_eq!(Command::parse("reload"), None);
    assert_eq!(Command::parse(""), None);
}

#[test]
fn explorer_menu_starts_nousort_with_the_file_quoted() {
    let [name, icon, _, command] = shellmenu::entry(r"D:\My Apps\nousort.exe");
    assert!(!name.2.is_empty());
    assert_eq!(icon.2, r#""D:\My Apps\nousort.exe",0"#);
    assert_eq!((command.0, command.2.as_str()), (r"\command", r#""D:\My Apps\nousort.exe" sort "%1""#));
}

#[test]
fn copydata_decodes() {
    use windows::Win32::Foundation::LPARAM;
    use windows::Win32::System::DataExchange::COPYDATASTRUCT;
    let text = "pause 30";
    let cds = COPYDATASTRUCT { dwData: instance::COPYDATA_TAG, cbData: text.len() as u32, lpData: text.as_ptr() as *mut _ };
    let got = unsafe { instance::decode(LPARAM(&cds as *const _ as isize)) };
    assert_eq!(got, Some(Command::Pause(Some(30))));
    let wrong = COPYDATASTRUCT { dwData: 0x1234, ..cds };
    assert_eq!(unsafe { instance::decode(LPARAM(&wrong as *const _ as isize)) }, None);
}

#[test]
fn paths_to_sort_travel_in_their_own_message() {
    use windows::Win32::Foundation::LPARAM;
    use windows::Win32::System::DataExchange::COPYDATASTRUCT;
    let paths = vec![PathBuf::from("C:\\Users\\me\\b\u{e9} (1).pdf"), PathBuf::from(r"\\server\share\dir")];
    let bytes = nousort::core::request::encode(&paths).remove(0);
    let message = |tag| COPYDATASTRUCT { dwData: tag, cbData: bytes.len() as u32, lpData: bytes.as_ptr() as *mut _ };
    let (sort, command) = (message(instance::SORT_TAG), message(instance::COPYDATA_TAG));
    let at = |m: &COPYDATASTRUCT| LPARAM(m as *const _ as isize);
    assert_eq!(unsafe { instance::decode_paths(at(&sort)) }, Some(paths));
    assert_eq!(unsafe { instance::decode_paths(at(&command)) }, None);
    assert_eq!(unsafe { instance::decode(at(&sort)) }, None);
}

#[test]
fn instance_lock_is_exclusive() {
    let first = instance::acquire().expect("no other nousort engine may be running during tests");
    assert!(instance::acquire().is_none());
    drop(first);
    assert!(instance::acquire().is_some());

    // One that is quitting holds the lock for a moment and takes nothing.
    let (tx, rx) = std::sync::mpsc::channel();
    let old = std::thread::spawn(move || {
        let _lock = instance::acquire().unwrap();
        tx.send(()).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(500));
    });
    rx.recv().unwrap();
    let sort = Message::Sort(nousort::core::request::encode(&[r"C:\dl\a.pdf".into()]).remove(0));
    let Handed::Start(_lock, left) = instance::hand_over(vec![sort.clone()]) else { panic!("it did not take over") };
    assert_eq!(left, [sort]);
    old.join().unwrap();
}
