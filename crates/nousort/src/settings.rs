//! Settings window: a top-level Win32 window hosting the embedded page in
//! WebView2. Messages from the page are queued and handled by the app loop
//! (see [`crate::app`]); the backend answers with `window.nousort.*` calls.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::OnceLock;

use nousort_core::request;
use serde::Serialize;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
use windows::Win32::Graphics::Gdi::{
    CreateSolidBrush, DeleteObject, GetMonitorInfoW, MonitorFromWindow, HGDIOBJ, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Ole::OleInitialize;
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::*;
use wry::dpi::{PhysicalPosition, PhysicalSize};
use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Controller4;
use windows::core::Interface;
use wry::{DragDropEvent, NewWindowResponse, Rect, WebContext, WebView, WebViewBuilder, WebViewExtWindows};

use crate::ui_server;
use crate::util::Hwnd;

const CLASS: PCWSTR = w!("nousort-settings");
/// Default client size at 96 DPI (the size of the approved layout boards).
const WIDTH: u32 = 1280;
const HEIGHT: u32 = 820;
/// Smallest window size at 96 DPI.
const MIN_WIDTH: u32 = 720;
const MIN_HEIGHT: u32 = 520;

/// A size given at 96 DPI in pixels at `dpi`, but never larger than most of
/// the monitor's work area.
pub fn scaled(width: u32, height: u32, dpi: u32, area: &RECT) -> (i32, i32) {
    let px = |v: u32| (v * dpi.max(96) / 96) as i32;
    (px(width).min((area.right - area.left) * 95 / 100), px(height).min((area.bottom - area.top) * 95 / 100))
}

/// DPI and work area (without the taskbar) of the monitor `hwnd` is on.
fn monitor(hwnd: HWND) -> (u32, RECT) {
    let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe {
        let _ = GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut info);
        let mut area = info.rcWork;
        if area.right <= area.left || area.bottom <= area.top {
            area = RECT { left: 0, top: 0, right: 1024, bottom: 768 };
        }
        (GetDpiForWindow(hwnd).max(96), area)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowEvent {
    Resized,
    /// A Windows setting changed, perhaps light or dark apps.
    SettingsChanged,
    Closed,
}

/// Files dragged from Explorer onto the window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FileDrag {
    Over,
    Drop { paths: Vec<PathBuf> },
    /// More files than the app takes at once.
    Refused { why: String },
    Leave,
}

thread_local! {
    static EVENTS: RefCell<Vec<WindowEvent>> = const { RefCell::new(Vec::new()) };
    static DRAGS: RefCell<Vec<FileDrag>> = const { RefCell::new(Vec::new()) };
}

fn on_drag(ev: DragDropEvent) -> bool {
    let drag = match ev {
        DragDropEvent::Enter { .. } => FileDrag::Over,
        DragDropEvent::Drop { paths, .. } => match request::too_many(paths.len()) {
            Some(why) => FileDrag::Refused { why },
            None => FileDrag::Drop { paths },
        },
        DragDropEvent::Leave => FileDrag::Leave,
        _ => return true,
    };
    DRAGS.with(|d| d.borrow_mut().push(drag));
    true
}

pub fn take_drags() -> Vec<FileDrag> {
    DRAGS.with(|d| std::mem::take(&mut *d.borrow_mut()))
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_SIZE => {
            EVENTS.with(|e| e.borrow_mut().push(WindowEvent::Resized));
            LRESULT(0)
        }
        WM_GETMINMAXINFO => {
            let info = &mut *(l.0 as *mut MINMAXINFO);
            let (dpi, area) = monitor(hwnd);
            let (w, h) = scaled(MIN_WIDTH, MIN_HEIGHT, dpi, &area);
            info.ptMinTrackSize.x = w;
            info.ptMinTrackSize.y = h;
            LRESULT(0)
        }
        // Moved to a monitor with another scaling (or the scaling changed):
        // take the place and size Windows suggests. WebView2 scales the page.
        WM_DPICHANGED => {
            let r = &*(l.0 as *const RECT);
            let _ = SetWindowPos(
                hwnd,
                None,
                r.left,
                r.top,
                r.right - r.left,
                r.bottom - r.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            EVENTS.with(|e| e.borrow_mut().push(WindowEvent::SettingsChanged));
            DefWindowProcW(hwnd, msg, w, l)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            EVENTS.with(|e| e.borrow_mut().push(WindowEvent::Closed));
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, w, l),
    }
}

fn register_class() -> HINSTANCE {
    static ONCE: OnceLock<isize> = OnceLock::new();
    let h = *ONCE.get_or_init(|| unsafe {
        let hinstance: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(proc),
            hInstance: hinstance,
            lpszClassName: CLASS,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hIcon: app_icon(GetSystemMetrics(SM_CXICON)),
            hIconSm: app_icon(GetSystemMetrics(SM_CXSMICON)),
            ..Default::default()
        };
        RegisterClassExW(&wc);
        hinstance.0 as isize
    });
    HINSTANCE(h as *mut _)
}

/// Does Windows use light colours for apps?
pub fn windows_light() -> bool {
    let mut value = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut u32 as *mut _),
            Some(&mut size),
        )
    };
    r.is_ok() && value != 0
}

/// `--bg` of the page, so resizing and opening never flash another colour.
fn background(light: bool) -> (u8, u8, u8) {
    if light {
        (247, 248, 251)
    } else {
        (13, 15, 19)
    }
}

/// Title bar and empty window area in the colours of the page.
fn paint_window(hwnd: HWND, light: bool) {
    let dark = i32::from(!light);
    let (r, g, b) = background(light);
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const _ as *const _,
            std::mem::size_of::<i32>() as u32,
        );
        let brush = CreateSolidBrush(COLORREF(u32::from_le_bytes([r, g, b, 0])));
        let old = SetClassLongPtrW(hwnd, GCLP_HBRBACKGROUND, brush.0 as isize);
        if old != 0 {
            let _ = DeleteObject(HGDIOBJ(old as *mut _));
        }
    }
}

/// The embedded application icon (resource 1, see build.rs) at `size` pixels.
pub fn app_icon(size: i32) -> HICON {
    unsafe {
        let hinstance: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        LoadImageW(Some(hinstance), PCWSTR(1 as _), IMAGE_ICON, size, size, LR_DEFAULTCOLOR)
            .map(|h| HICON(h.0))
            .unwrap_or_default()
    }
}

fn bounds(width: u32, height: u32) -> Rect {
    Rect { position: PhysicalPosition::new(0, 0).into(), size: PhysicalSize::new(width, height).into() }
}

pub struct SettingsWindow {
    pub hwnd: HWND,
    pub webview: WebView,
}

impl SettingsWindow {
    pub fn open(ctx: &Rc<RefCell<WebContext>>, queue: Rc<RefCell<Vec<String>>>, light: bool) -> Result<Self, String> {
        let hinstance = register_class();
        // Windows hands dropped files only to threads that asked for OLE.
        static OLE: OnceLock<()> = OnceLock::new();
        OLE.get_or_init(|| {
            if let Err(e) = unsafe { OleInitialize(None) } {
                log::warn!("settings window: no file drops: {e}");
            }
        });
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                CLASS,
                w!("nousort"),
                WS_OVERLAPPEDWINDOW,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                WIDTH as i32,
                HEIGHT as i32,
                None,
                None,
                Some(hinstance),
                None,
            )
            .map_err(|e| e.to_string())?
        };
        paint_window(hwnd, light);
        unsafe {
            // Scale the default size to the monitor DPI, keep it on screen, centre it.
            let (dpi, area) = monitor(hwnd);
            let (w, h) = scaled(WIDTH, HEIGHT, dpi, &area);
            let left = area.left + (area.right - area.left - w) / 2;
            let top = area.top + (area.bottom - area.top - h) / 2;
            let _ = SetWindowPos(hwnd, None, left, top, w, h, SWP_NOZORDER);
        }
        let (cw, ch) = client_size(hwnd);
        let (r, g, b) = background(light);
        let webview = {
            let mut ctx = ctx.borrow_mut();
            WebViewBuilder::new_with_web_context(&mut ctx)
                .with_devtools(cfg!(debug_assertions))
                .with_background_color((r, g, b, 255))
                .with_custom_protocol(ui_server::SCHEME.into(), |_id, req| ui_server::handle(req))
                .with_url(ui_server::ORIGIN)
                .with_bounds(bounds(cw, ch))
                // Only the embedded page may load in this window, and only it may talk to the app.
                .with_navigation_handler(|uri| {
                    let ok = uri.starts_with(ui_server::ORIGIN);
                    if !ok {
                        log::warn!("settings window: blocked navigation to {uri}");
                    }
                    ok
                })
                .with_new_window_req_handler(|uri, _| {
                    log::warn!("settings window: blocked new window for {uri}");
                    NewWindowResponse::Deny
                })
                .with_ipc_handler(move |req| {
                    if req.uri().to_string().starts_with(ui_server::ORIGIN) {
                        queue.borrow_mut().push(req.body().clone());
                    } else {
                        log::warn!("settings window: ignored message from {}", req.uri());
                    }
                })
                .with_drag_drop_handler(on_drag)
                .build_as_child(&Hwnd(hwnd))
                .map_err(|e| e.to_string())?
        };
        // The page itself never gets files dragged in from Explorer (WebView2
        // would navigate to them): the app takes their paths, see `on_drag`.
        if let Err(e) = webview.controller().cast::<ICoreWebView2Controller4>().and_then(|c| unsafe { c.SetAllowExternalDrop(false) }) {
            log::warn!("settings window: cannot turn off file drops: {e}");
        }
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
            let _ = SetForegroundWindow(hwnd);
        }
        Ok(Self { hwnd, webview })
    }

    pub fn focus(&self) {
        unsafe {
            if IsIconic(self.hwnd).as_bool() {
                let _ = ShowWindow(self.hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(self.hwnd);
        }
    }

    pub fn set_light(&self, light: bool) {
        paint_window(self.hwnd, light);
        let (r, g, b) = background(light);
        if let Err(e) = self.webview.set_background_color((r, g, b, 255)) {
            log::warn!("settings window: {e}");
        }
    }

    pub fn fit(&self) {
        let (w, h) = client_size(self.hwnd);
        let _ = self.webview.set_bounds(bounds(w, h));
    }

    pub fn send(&self, script: &str) {
        if let Err(e) = self.webview.evaluate_script(script) {
            log::warn!("settings script: {e}");
        }
    }

    pub fn close(&self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

fn client_size(hwnd: HWND) -> (u32, u32) {
    let mut r = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut r);
    }
    ((r.right - r.left).max(1) as u32, (r.bottom - r.top).max(1) as u32)
}

pub fn take_events() -> Vec<WindowEvent> {
    EVENTS.with(|e| std::mem::take(&mut *e.borrow_mut()))
}
