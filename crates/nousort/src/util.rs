//! Small Win32 string helpers shared across modules.

use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};

use windows::core::PWSTR;
use windows::Win32::System::Com::CoTaskMemFree;

/// NUL-terminated UTF-16 for Win32 calls.
pub fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain(std::iter::once(0)).collect()
}

/// Take ownership of a `CoTaskMemAlloc`ed string, freeing it.
///
/// # Safety
/// `p` must be null or a valid NUL-terminated string allocated with `CoTaskMemAlloc`.
pub unsafe fn take_co_string(p: PWSTR) -> OsString {
    if p.is_null() {
        return OsString::new();
    }
    let s = OsString::from_wide(p.as_wide());
    CoTaskMemFree(Some(p.0 as *const _));
    s
}

/// 16 bytes from the system's cryptographic random generator, or `None`
/// if it fails (callers then refuse whatever needed them).
pub fn random16() -> Option<[u8; 16]> {
    use windows::Win32::Security::Cryptography::{BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG};
    let mut b = [0u8; 16];
    // SAFETY: the buffer is valid for its whole length.
    let status = unsafe { BCryptGenRandom(None, &mut b, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
    status.is_ok().then_some(b)
}

/// HWND wrapper so wry and rfd can target our own Win32 windows.
#[derive(Clone, Copy, Debug)]
pub struct Hwnd(pub windows::Win32::Foundation::HWND);

// SAFETY: an HWND is a plain handle value; every use stays on the UI thread.
unsafe impl Send for Hwnd {}
unsafe impl Sync for Hwnd {}

impl raw_window_handle::HasWindowHandle for Hwnd {
    fn window_handle(&self) -> Result<raw_window_handle::WindowHandle<'_>, raw_window_handle::HandleError> {
        use raw_window_handle::{HandleError, RawWindowHandle, Win32WindowHandle, WindowHandle};
        let raw = std::num::NonZeroIsize::new(self.0 .0 as isize).ok_or(HandleError::Unavailable)?;
        // SAFETY: the window outlives every webview or dialog that borrows it.
        Ok(unsafe { WindowHandle::borrow_raw(RawWindowHandle::Win32(Win32WindowHandle::new(raw))) })
    }
}

impl raw_window_handle::HasDisplayHandle for Hwnd {
    fn display_handle(&self) -> Result<raw_window_handle::DisplayHandle<'_>, raw_window_handle::HandleError> {
        Ok(raw_window_handle::DisplayHandle::windows())
    }
}
