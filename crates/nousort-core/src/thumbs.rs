//! Thumbnails for Review: a small cache with a limit on number and bytes, and
//! the picture format the page gets them in.

use std::collections::HashMap;
use std::path::PathBuf;

/// Largest side of a thumbnail, in pixels.
pub const MAX_SIDE: u32 = 256;

/// One picture of one version of a file.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Key {
    pub path: PathBuf,
    pub size: u64,
    pub modified: i64,
    /// Requested side in pixels.
    pub side: u32,
}

/// Keeps the pictures used last. `None` as a value remembers that a file has
/// no thumbnail.
#[derive(Debug)]
pub struct Cache {
    max_items: usize,
    max_bytes: usize,
    bytes: usize,
    clock: u64,
    items: HashMap<Key, (u64, Option<String>)>,
}

fn cost(v: &Option<String>) -> usize {
    v.as_ref().map_or(0, String::len)
}

impl Cache {
    pub fn new(max_items: usize, max_bytes: usize) -> Cache {
        Cache { max_items, max_bytes, bytes: 0, clock: 0, items: HashMap::new() }
    }

    pub fn get(&mut self, key: &Key) -> Option<Option<String>> {
        self.clock += 1;
        let (used, v) = self.items.get_mut(key)?;
        *used = self.clock;
        Some(v.clone())
    }

    /// Remember a picture; one that alone is over the limit is not kept.
    pub fn put(&mut self, key: Key, value: Option<String>) {
        self.take(&key);
        if cost(&value) > self.max_bytes || self.max_items == 0 {
            return;
        }
        while self.items.len() >= self.max_items || self.bytes + cost(&value) > self.max_bytes {
            let Some(oldest) = self.items.iter().min_by_key(|(_, (used, _))| *used).map(|(k, _)| k.clone()) else { break };
            self.take(&oldest);
        }
        self.clock += 1;
        self.bytes += cost(&value);
        self.items.insert(key, (self.clock, value));
    }

    fn take(&mut self, key: &Key) {
        if let Some((_, v)) = self.items.remove(key) {
            self.bytes -= cost(&v);
        }
    }

    pub fn clear(&mut self) {
        self.items.clear();
        self.bytes = 0;
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }
}

/// A BMP file from top-down 32-bit BGRA pixels. With `alpha` the pixels carry
/// transparency (premultiplied, as Windows hands them out). `None` when the
/// sizes do not fit together.
pub fn bmp(width: u32, height: u32, bgra: &[u8], alpha: bool) -> Option<Vec<u8>> {
    const HEAD: u32 = 14 + 124;
    if width == 0 || height == 0 || width > MAX_SIDE * 4 || height > MAX_SIDE * 4 {
        return None;
    }
    if bgra.len() != width as usize * height as usize * 4 {
        return None;
    }
    let mut out = Vec::with_capacity(HEAD as usize + bgra.len());
    let u32s = |out: &mut Vec<u8>, v: &[u32]| v.iter().for_each(|x| out.extend_from_slice(&x.to_le_bytes()));
    out.extend_from_slice(b"BM");
    u32s(&mut out, &[HEAD + bgra.len() as u32, 0, HEAD]);
    // BITMAPV5HEADER; a negative height = top row first.
    u32s(&mut out, &[124, width, (height as i32).wrapping_neg() as u32]);
    out.extend_from_slice(&[1, 0, 32, 0]);
    let alpha_mask = if alpha { 0xFF00_0000 } else { 0 };
    // BI_BITFIELDS, image size, resolution, no palette, then the masks.
    u32s(&mut out, &[3, bgra.len() as u32, 0, 0, 0, 0, 0x00FF_0000, 0x0000_FF00, 0x0000_00FF, alpha_mask]);
    u32s(&mut out, &[u32::from_be_bytes(*b"sRGB")]);
    out.resize(HEAD as usize, 0);
    if alpha {
        for &[b, g, r, a] in bgra.as_chunks::<4>().0 {
            let straight = |c: u8| (u32::from(c) * 255).checked_div(u32::from(a)).unwrap_or(0).min(255) as u8;
            out.extend_from_slice(&[straight(b), straight(g), straight(r), a]);
        }
    } else {
        out.extend_from_slice(bgra);
    }
    Some(out)
}

/// `bytes` as an address the page can show directly.
pub fn data_url(mime: &str, bytes: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = format!("data:{mime};base64,");
    out.reserve(bytes.len().div_ceil(3) * 4);
    for c in bytes.chunks(3) {
        let n = (u32::from(c[0]) << 16) | (u32::from(*c.get(1).unwrap_or(&0)) << 8) | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..4 {
            out.push(if i <= c.len() { char::from(ABC[(n >> (18 - 6 * i)) as usize & 63]) } else { '=' });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(n: u32) -> Key {
        Key { path: format!("{n}.jpg").into(), size: 1, modified: 1, side: 96 }
    }

    #[test]
    fn drops_what_was_not_used_for_longest() {
        let mut c = Cache::new(2, 1000);
        c.put(key(1), Some("one".into()));
        c.put(key(2), None);
        assert_eq!(c.get(&key(1)), Some(Some("one".into())));
        c.put(key(3), Some("three".into()));
        assert_eq!((c.get(&key(2)), c.len(), c.bytes()), (None, 2, 8));
        assert!(c.get(&key(1)).is_some());
        let newer = Key { modified: 2, ..key(1) };
        assert_eq!(c.get(&newer), None, "a changed file gets a new picture");
    }

    #[test]
    fn never_over_its_bytes() {
        let mut c = Cache::new(100, 10);
        for n in 0..50 {
            c.put(key(n), Some("1234".into()));
            assert!(c.bytes() <= 10);
        }
        assert_eq!(c.len(), 2);
        c.put(key(49), Some("12".into()));
        assert_eq!((c.len(), c.bytes()), (2, 6), "replaced, not counted twice");
        c.put(key(99), Some("12345678901".into()));
        assert_eq!(c.get(&key(99)), None, "too large to keep");
        c.clear();
        assert!(c.is_empty() && c.bytes() == 0);
    }

    #[test]
    fn bitmaps() {
        let b = bmp(2, 1, &[10, 20, 30, 128, 1, 2, 3, 0], true).unwrap();
        assert_eq!((&b[..2], b.len()), (&b"BM"[..], 138 + 8));
        assert_eq!(u32::from_le_bytes(b[2..6].try_into().unwrap()), 146);
        assert_eq!(u32::from_le_bytes(b[10..14].try_into().unwrap()), 138);
        assert_eq!(i32::from_le_bytes(b[22..26].try_into().unwrap()), -1);
        assert_eq!(b[138..], [19, 39, 59, 128, 0, 0, 0, 0]);
        assert_eq!(bmp(2, 1, &[0; 8], false).unwrap()[138 - 124 + 52..][..4], [0; 4], "no alpha mask");
        assert_eq!(bmp(2, 2, &[0; 8], true), None);
        assert_eq!(bmp(0, 1, &[], true), None);
        assert_eq!(bmp(100_000, 100_000, &[], true), None);
    }

    #[test]
    fn data_urls() {
        for (bytes, want) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foobar", "Zm9vYmFy")] {
            assert_eq!(data_url("image/bmp", bytes.as_bytes()), format!("data:image/bmp;base64,{want}"));
        }
    }
}
