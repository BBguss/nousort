//! Tray icon and its menu, in the order of the spec's Tray board: status
//! header, Open, Review (count), Tidy up now, Scan for duplicates…, Undo last
//! session, Pause 1 hour / until resumed, Start with Windows, Quit.

use nousort_core::tr;
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSMICON};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    Open,
    Review,
    Tidy,
    Scan,
    Undo,
    /// Pause for one hour (or resume when that pause is on).
    Pause1h,
    /// Pause until resumed (or resume when that pause is on).
    PauseUntilResumed,
    ToggleAutostart,
    Quit,
}

/// What the menu shows; the menu is rebuilt only when this changes.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TrayView {
    /// Second line of the header ("Watching 2 folders · 3 moved today").
    pub status: String,
    pub review: usize,
    /// Unix seconds; `i64::MAX` = until resumed.
    pub paused_until: Option<i64>,
    pub autostart: bool,
}

/// "Review (12)" / "Review".
pub fn review_label(count: usize) -> String {
    if count == 0 {
        tr!("Review", "Tinjau")
    } else {
        tr!("Review ({count})", "Tinjau ({count})")
    }
}

fn build_menu(v: &TrayView) -> Menu {
    let menu = Menu::new();
    let until_resumed = v.paused_until == Some(i64::MAX);
    let for_a_while = v.paused_until.is_some() && !until_resumed;
    let _ = menu.append_items(&[
        &MenuItem::with_id("hdr", format!("nousort — {}", v.status), false, None),
        &PredefinedMenuItem::separator(),
        &MenuItem::with_id("open", tr!("Open nousort", "Buka nousort"), true, None),
        &MenuItem::with_id("review", review_label(v.review), true, None),
        &MenuItem::with_id("tidy", tr!("Tidy up now", "Rapikan sekarang"), true, None),
        &MenuItem::with_id("scan", tr!("Scan for duplicates…", "Pindai duplikat…"), true, None),
        &MenuItem::with_id("undo", tr!("Undo last session", "Urungkan sesi terakhir"), true, None),
        &PredefinedMenuItem::separator(),
        &CheckMenuItem::with_id("pause60", tr!("Pause for 1 hour", "Jeda 1 jam"), true, for_a_while, None),
        &CheckMenuItem::with_id("pause", tr!("Pause until resumed", "Jeda sampai dilanjutkan"), true, until_resumed, None),
        &CheckMenuItem::with_id("autostart", tr!("Start with Windows", "Mulai bersama Windows"), true, v.autostart, None),
        &PredefinedMenuItem::separator(),
        &MenuItem::with_id("quit", tr!("Quit", "Keluar"), true, None),
    ]);
    menu
}

fn tooltip(v: &TrayView) -> String {
    if v.paused_until.is_some() {
        tr!("nousort (paused)", "nousort (dijeda)")
    } else if v.review > 0 {
        tr!("nousort · {} waiting for review", "nousort · {} menunggu ditinjau", v.review)
    } else {
        "nousort".to_string()
    }
}

pub struct Tray {
    icon: TrayIcon,
    view: TrayView,
}

impl Tray {
    pub fn new(view: TrayView) -> Result<Self, String> {
        // Resource 1 is the application icon embedded by build.rs.
        let size = unsafe { GetSystemMetrics(SM_CXSMICON) }.max(16) as u32;
        let icon = Icon::from_resource(1, Some((size, size))).map_err(|e| e.to_string())?;
        let icon = TrayIconBuilder::new()
            .with_tooltip(tooltip(&view))
            .with_icon(icon)
            .with_menu(Box::new(build_menu(&view)))
            .with_menu_on_left_click(false)
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self { icon, view })
    }

    /// Rebuild the menu if anything it shows changed (or `force`, after a language switch).
    pub fn update(&mut self, view: TrayView, force: bool) {
        if !force && view == self.view {
            return;
        }
        self.icon.set_menu(Some(Box::new(build_menu(&view))));
        let _ = self.icon.set_tooltip(Some(tooltip(&view)));
        self.view = view;
    }

    /// Drain pending tray and menu events.
    pub fn poll(&self) -> Vec<TrayAction> {
        let mut out = Vec::new();
        while let Ok(ev) = TrayIconEvent::receiver().try_recv() {
            match ev {
                TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. }
                | TrayIconEvent::DoubleClick { button: MouseButton::Left, .. } => out.push(TrayAction::Open),
                _ => {}
            }
        }
        while let Ok(ev) = MenuEvent::receiver().try_recv() {
            out.push(match ev.id().0.as_str() {
                "open" => TrayAction::Open,
                "review" => TrayAction::Review,
                "tidy" => TrayAction::Tidy,
                "scan" => TrayAction::Scan,
                "undo" => TrayAction::Undo,
                "pause60" => TrayAction::Pause1h,
                "pause" => TrayAction::PauseUntilResumed,
                "autostart" => TrayAction::ToggleAutostart,
                "quit" => TrayAction::Quit,
                _ => continue,
            });
        }
        // A click opens settings once even if Up and DoubleClick both arrive.
        let mut opened = false;
        out.retain(|a| *a != TrayAction::Open || !std::mem::replace(&mut opened, true));
        out
    }
}
