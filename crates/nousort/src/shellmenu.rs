//! "Sort with nousort" in the Explorer menu of files and folders, for this user
//! only (`HKCU\Software\Classes`), if the user wants it. Never written in the
//! sandbox (`NOUSORT_CONFIG_DIR`).

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, WIN32_ERROR};
use windows::Win32::System::Registry::{RegDeleteTreeW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ};

use crate::core::tr;
use crate::paths;
use crate::util::wide;

/// nousort's own keys; nothing outside them is ever written or removed.
const KEYS: [&str; 2] = [r"Software\Classes\*\shell\nousort.sort", r"Software\Classes\Directory\shell\nousort.sort"];

/// The values of one menu entry: key below nousort's own, value name, text.
pub type Entry = [(&'static str, PCWSTR, String); 4];

/// What the menu entry for `exe` consists of.
pub fn entry(exe: &str) -> Entry {
    [
        ("", PCWSTR::null(), tr!("Sort with nousort", "Rapikan dengan nousort")),
        ("", w!("Icon"), format!("\"{exe}\",0")),
        // Explorer hides an entry for more than 15 selected files without this.
        ("", w!("MultiSelectModel"), "Player".to_string()),
        (r"\command", PCWSTR::null(), format!("\"{exe}\" sort \"%1\"")),
    ]
}

fn stored(key: &str, name: PCWSTR) -> Option<String> {
    let key = wide(key);
    let mut buf = [0u16; 1024];
    let mut bytes = std::mem::size_of_val(&buf) as u32;
    let (out, len) = (Some(buf.as_mut_ptr().cast()), Some(&mut bytes as *mut u32));
    let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, PCWSTR(key.as_ptr()), name, RRF_RT_REG_SZ, None, out, len) };
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    r.is_ok().then(|| String::from_utf16_lossy(&buf[..len]))
}

fn ok(r: WIN32_ERROR) -> Result<(), String> {
    r.ok().map_err(|e| e.to_string())
}

fn store(key: &str, name: PCWSTR, text: &str) -> Result<(), String> {
    let (key, text) = (wide(key), wide(text));
    let data = Some(text.as_ptr().cast());
    ok(unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, PCWSTR(key.as_ptr()), name, REG_SZ.0, data, (text.len() * 2) as u32) })
}

fn remove(key: &str) -> Result<(), String> {
    let key = wide(key);
    match unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(key.as_ptr())) } {
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => Ok(()),
        r => ok(r),
    }
}

/// Is the entry there, for files or for folders?
pub fn is_present() -> bool {
    KEYS.iter().any(|k| stored(&format!(r"{k}\command"), PCWSTR::null()).is_some())
}

/// Bring the menu entry in line with the setting: written for the running exe
/// in the language of the app, or removed. A no-op in the sandbox.
pub fn sync(enabled: bool) -> Result<(), String> {
    if paths::is_sandbox() {
        return Ok(());
    }
    if !enabled {
        return KEYS.iter().try_for_each(|k| remove(k));
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let entry = entry(&exe.display().to_string());
    for key in KEYS {
        for (sub, name, text) in &entry {
            let key = format!("{key}{sub}");
            if stored(&key, *name).as_deref() != Some(text) {
                store(&key, *name, text)?;
            }
        }
    }
    Ok(())
}
