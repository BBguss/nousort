//! "Start with Windows" through `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`
//! value `nousort`. Never written in the sandbox (`NOUSORT_CONFIG_DIR`).

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows::Win32::System::Registry::{
    RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ,
};

use crate::paths;
use crate::util::wide;

const RUN_KEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const VALUE: PCWSTR = w!("nousort");

pub fn is_enabled() -> bool {
    unsafe { RegGetValueW(HKEY_CURRENT_USER, RUN_KEY, VALUE, RRF_RT_REG_SZ, None, None, None).is_ok() }
}

/// The command Windows runs at sign-in, if the value is there and readable.
fn stored_command() -> Option<String> {
    let mut buf = [0u16; 1024];
    let mut bytes = std::mem::size_of_val(&buf) as u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            RUN_KEY,
            VALUE,
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
    };
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    r.is_ok().then(|| String::from_utf16_lossy(&buf[..len]))
}

/// The command for the running exe, quoted (its path may hold spaces).
fn own_command() -> Result<String, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    Ok(format!("\"{}\"", exe.display()))
}

/// Does the Run value have to be written (or removed) for the setting to be
/// true? Also when it starts another file, such as the place nousort was in
/// before it was moved.
pub fn is_out_of_date(enabled: bool, present: bool, stored: Option<&str>, own: &str) -> bool {
    if enabled {
        !stored.is_some_and(|s| s.to_lowercase() == own.to_lowercase())
    } else {
        present
    }
}

/// Bring the Run value in line with the setting at startup. A no-op in the sandbox.
pub fn sync(enabled: bool) -> Result<(), String> {
    if paths::is_sandbox() || !is_out_of_date(enabled, is_enabled(), stored_command().as_deref(), &own_command()?) {
        return Ok(());
    }
    log::info!("autostart entry brought up to date (enabled: {enabled})");
    set(enabled)
}

/// Add or remove the Run value pointing at the running exe. A no-op in the sandbox.
pub fn set(enabled: bool) -> Result<(), String> {
    if paths::is_sandbox() {
        log::info!("sandbox: not changing autostart (requested {enabled})");
        return Ok(());
    }
    unsafe {
        if enabled {
            let cmd = wide(own_command()?);
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                RUN_KEY,
                VALUE,
                REG_SZ.0,
                Some(cmd.as_ptr() as *const _),
                (cmd.len() * 2) as u32,
            )
            .ok()
            .map_err(|e| e.to_string())
        } else {
            let r = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, VALUE);
            if r.is_ok() || r == ERROR_FILE_NOT_FOUND {
                Ok(())
            } else {
                Err(format!("registry error {}", r.0))
            }
        }
    }
}
