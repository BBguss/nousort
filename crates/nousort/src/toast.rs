//! Windows toast notifications (WinRT `ToastNotificationManager`) with action
//! buttons.
//!
//! An unpackaged app needs an AppUserModelID registered under
//! `HKCU\Software\Classes\AppUserModelId\nousort.app` (display name + icon) for
//! its toasts to show (`nousort.app.sandbox` in sandbox runs, removed again on
//! exit). Clicks are reported through each toast's `Activated`
//! event while the app runs: the button's `arguments` (or the toast's
//! `launch` value for a click on the body) are queued and the controller
//! window is woken with [`WM_TOAST`]; the app loop drains them with
//! [`take_activations`].

use std::path::Path;
use std::sync::Mutex;

use windows::core::{Interface, HSTRING};
use windows::Data::Xml::Dom::XmlDocument;
use windows::Foundation::TypedEventHandler;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Registry::{RegDeleteTreeW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};
use windows::UI::Notifications::{ToastActivatedEventArgs, ToastNotification, ToastNotificationManager, ToastNotifier};

use crate::util::wide;

pub const AUMID: &str = "nousort.app";
/// Used instead of [`AUMID`] when `NOUSORT_CONFIG_DIR` is set; its key is
/// removed again when the sandboxed app exits.
pub const SANDBOX_AUMID: &str = "nousort.app.sandbox";

fn aumid() -> &'static str {
    if crate::paths::is_sandbox() {
        SANDBOX_AUMID
    } else {
        AUMID
    }
}

fn aumid_key() -> String {
    format!(r"Software\Classes\AppUserModelId\{}", aumid())
}

/// Remove the sandbox AppUserModelID key (sandbox runs only; the real
/// registration stays so toasts keep working).
pub fn unregister_sandbox() {
    if !crate::paths::is_sandbox() {
        return;
    }
    let k = wide(aumid_key());
    let r = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, windows::core::PCWSTR(k.as_ptr())) };
    if let Err(e) = r.ok() {
        log::warn!("cannot remove sandbox toast registration: {e}");
    }
}
/// Posted to the controller window when a toast was clicked.
pub const WM_TOAST: u32 = WM_APP + 1;
/// Toasts kept alive (their Activated handlers die with them).
const KEEP: usize = 8;

static ACTIVATIONS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Arguments of toast clicks since the last call.
pub fn take_activations() -> Vec<String> {
    std::mem::take(&mut *ACTIVATIONS.lock().unwrap_or_else(|e| e.into_inner()))
}

/// A toast: title, one body line, a value for a click on the body and up to
/// three buttons (label, value).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Toast {
    pub title: String,
    pub body: String,
    pub launch: String,
    pub actions: Vec<(String, String)>,
}

fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if (c as u32) < 0x20 && c != '\t' => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

impl Toast {
    /// The toast XML (ToastGeneric, foreground activation).
    pub fn xml(&self) -> String {
        let mut x = format!(
            "<toast launch=\"{}\" activationType=\"foreground\"><visual><binding template=\"ToastGeneric\"><text>{}</text>",
            esc(&self.launch),
            esc(&self.title)
        );
        if !self.body.is_empty() {
            x.push_str(&format!("<text>{}</text>", esc(&self.body)));
        }
        x.push_str("</binding></visual>");
        if !self.actions.is_empty() {
            x.push_str("<actions>");
            for (label, arg) in self.actions.iter().take(3) {
                x.push_str(&format!(
                    "<action content=\"{}\" arguments=\"{}\" activationType=\"foreground\"/>",
                    esc(label),
                    esc(arg)
                ));
            }
            x.push_str("</actions>");
        }
        x.push_str("</toast>");
        x
    }
}

fn set_reg_string(key: &str, name: &str, value: &str) -> windows::core::Result<()> {
    let (k, n, v) = (wide(key), wide(name), wide(value));
    unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            windows::core::PCWSTR(k.as_ptr()),
            windows::core::PCWSTR(n.as_ptr()),
            REG_SZ.0,
            Some(v.as_ptr() as *const _),
            (v.len() * 2) as u32,
        )
        .ok()
    }
}

pub struct Toaster {
    notifier: Option<ToastNotifier>,
    live: Vec<ToastNotification>,
    wake: isize,
}

impl Toaster {
    /// Register the AppUserModelID (display name and `icon`) and get a notifier.
    /// Failures are logged; [`Toaster::show`] then does nothing.
    pub fn new(controller: HWND, icon: &Path) -> Toaster {
        let key = aumid_key();
        let name = if crate::paths::is_sandbox() { "nousort (sandbox)" } else { "nousort" };
        if let Err(e) = set_reg_string(&key, "DisplayName", name)
            .and_then(|_| set_reg_string(&key, "IconUri", &icon.to_string_lossy()))
        {
            log::warn!("toast registration failed: {e}");
        }
        let notifier = match ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(aumid())) {
            Ok(n) => Some(n),
            Err(e) => {
                log::warn!("toasts unavailable: {e}");
                None
            }
        };
        Toaster { notifier, live: Vec::new(), wake: controller.0 as isize }
    }

    pub fn show(&mut self, toast: &Toast) {
        let Some(notifier) = &self.notifier else { return };
        if let Err(e) = self.try_show(notifier.clone(), toast) {
            log::warn!("toast failed: {e}");
        }
    }

    fn try_show(&mut self, notifier: ToastNotifier, toast: &Toast) -> windows::core::Result<()> {
        let doc = XmlDocument::new()?;
        doc.LoadXml(&HSTRING::from(toast.xml()))?;
        let n = ToastNotification::CreateToastNotification(&doc)?;
        let wake = self.wake;
        n.Activated(&TypedEventHandler::new(move |_sender, args: windows::core::Ref<windows::core::IInspectable>| {
            let arg = args
                .ok()
                .ok()
                .and_then(|a| a.cast::<ToastActivatedEventArgs>().ok())
                .and_then(|a| a.Arguments().ok())
                .map(|s| s.to_string_lossy())
                .unwrap_or_default();
            ACTIVATIONS.lock().unwrap_or_else(|e| e.into_inner()).push(arg);
            unsafe {
                let _ = PostMessageW(Some(HWND(wake as *mut _)), WM_TOAST, WPARAM(0), LPARAM(0));
            }
            Ok(())
        }))?;
        notifier.Show(&n)?;
        self.live.push(n);
        if self.live.len() > KEEP {
            self.live.remove(0);
        }
        Ok(())
    }
}
