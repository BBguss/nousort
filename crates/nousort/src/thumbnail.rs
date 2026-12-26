//! The picture Windows has of a file, for the Review list. Only real thumbnails
//! (pictures, videos, documents), never the icon of the file type.

use std::path::Path;

use windows::core::HSTRING;
use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{
    DeleteObject, GetDC, GetDIBits, GetObjectW, ReleaseDC, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, HBITMAP,
};
use windows::Win32::UI::Shell::{IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_THUMBNAILONLY};

use crate::core::thumbs::{self, Cache, Key};
use crate::fsops;

/// What the app keeps: enough for a few screens of Review.
pub fn cache() -> Cache {
    Cache::new(400, 24 << 20)
}

/// What names the picture of `path` as it is now; nothing for files that are
/// gone or only in the cloud (looking at those would download them).
pub fn key(path: &Path, side: u32) -> Option<Key> {
    if fsops::attrs(path).ok().is_none_or(|a| a.directory || a.offline_placeholder) {
        return None;
    }
    let seen = fsops::observe(path).ok()?;
    let side = side.clamp(16, thumbs::MAX_SIDE);
    Some(Key { path: path.to_path_buf(), size: seen.size, modified: seen.modified, side })
}

struct Bitmap(HBITMAP);

impl Drop for Bitmap {
    fn drop(&mut self) {
        let _ = unsafe { DeleteObject(self.0.into()) };
    }
}

/// The thumbnail as an address the page can show. Slow: not for the window's
/// own thread.
pub fn load(key: &Key) -> Option<String> {
    let _com = fsops::Com::init();
    let side = key.side as i32;
    let bitmap = unsafe {
        let item: IShellItemImageFactory = SHCreateItemFromParsingName(&HSTRING::from(key.path.as_path()), None).ok()?;
        Bitmap(item.GetImage(SIZE { cx: side, cy: side }, SIIGBF_THUMBNAILONLY).ok()?)
    };
    let (width, height, pixels) = pixels(&bitmap)?;
    let alpha = pixels.iter().skip(3).step_by(4).any(|&a| a != 0);
    Some(thumbs::data_url("image/bmp", &thumbs::bmp(width, height, &pixels, alpha)?))
}

/// The bitmap as 32-bit BGRA, top row first.
fn pixels(bitmap: &Bitmap) -> Option<(u32, u32, Vec<u8>)> {
    let mut b = BITMAP::default();
    let size = std::mem::size_of::<BITMAP>() as i32;
    if unsafe { GetObjectW(bitmap.0.into(), size, Some((&mut b as *mut BITMAP).cast())) } == 0 {
        return None;
    }
    let max = thumbs::MAX_SIDE as i32 * 4;
    if !(1..=max).contains(&b.bmWidth) || !(1..=max).contains(&b.bmHeight) {
        return None;
    }
    let mut out = vec![0u8; b.bmWidth as usize * b.bmHeight as usize * 4];
    let mut info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: b.bmWidth,
            biHeight: -b.bmHeight,
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        },
        ..Default::default()
    };
    // SAFETY: `out` holds bmHeight rows of bmWidth 32-bit pixels, as `info` asks for.
    let rows = unsafe {
        let dc = GetDC(None);
        let to = Some(out.as_mut_ptr().cast());
        let rows = GetDIBits(dc, bitmap.0, 0, b.bmHeight as u32, to, &mut info, DIB_RGB_COLORS);
        ReleaseDC(None, dc);
        rows
    };
    (rows == b.bmHeight).then_some((b.bmWidth as u32, b.bmHeight as u32, out))
}
