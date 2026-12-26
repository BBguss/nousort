//! `http://nousort.localhost/`: the custom protocol behind the settings window.
//! `/` serves the single embedded page, `/logo.png` the app logo; nothing on
//! disk is ever served.

use std::borrow::Cow;

use wry::http::{header, Request, Response, StatusCode};

pub const SCHEME: &str = "nousort";
/// URL the settings page is loaded from (wry maps custom schemes to this on Windows).
pub const ORIGIN: &str = "http://nousort.localhost/";

pub const UI_HTML: &str = include_str!("../assets/ui/settings.html");
pub const LOGO_PNG: &[u8] = include_bytes!("../assets/icon/logo.png");

pub type Resp = Response<Cow<'static, [u8]>>;

pub fn handle(request: Request<Vec<u8>>) -> Resp {
    match request.uri().path() {
        "/" | "/index.html" => respond(StatusCode::OK, "text/html; charset=utf-8", Cow::Borrowed(UI_HTML.as_bytes())),
        "/logo.png" => respond(StatusCode::OK, "image/png", Cow::Borrowed(LOGO_PNG)),
        _ => respond(StatusCode::NOT_FOUND, "text/plain", Cow::Borrowed(b"not found")),
    }
}

fn respond(status: StatusCode, mime: &str, body: Cow<'static, [u8]>) -> Resp {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, mime)
        .header(header::CACHE_CONTROL, "no-cache")
        .body(body)
        .unwrap_or_else(|_| Response::new(Cow::Borrowed(&[][..])))
}
