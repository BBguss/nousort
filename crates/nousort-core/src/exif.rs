//! When a photo was taken. Reads only the few bytes that hold the date, from
//! JPEG, TIFF (and the raw formats built on it), PNG, WebP and HEIC/AVIF.
//! Files come from anywhere, so every offset and count is checked and bounded.

use std::io::{self, Read, Seek, SeekFrom};

use crate::calendar::DateTime;

/// Extensions worth opening for a date (lowercase, no dot).
pub const EXTS: &[&str] =
    &["jpg", "jpeg", "tif", "tiff", "png", "webp", "heic", "heif", "avif", "dng", "cr2", "nef", "arw"];

/// Most entries looked at in one list, whatever the file claims.
const MAX_ENTRIES: u64 = 1_024;
/// Largest HEIC/AVIF index read into memory.
const MAX_META: u64 = 1 << 20;

/// The date in the file's EXIF data: taken, else digitised, else written by
/// the camera or scanner. Camera clocks have no time zone, so this is the date
/// as the camera showed it. `None` without a (sensible) date.
pub fn taken<R: Read + Seek>(r: &mut R) -> Option<DateTime> {
    let len = r.seek(SeekFrom::End(0)).ok()?;
    let mut f = File { r, len };
    let head: [u8; 12] = f.at(0).ok()?;
    let block = if head.starts_with(&[0xFF, 0xD8]) {
        jpeg(&mut f)?
    } else if head.starts_with(b"II*\0") || head.starts_with(b"MM\0*") {
        (0, len)
    } else if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        png(&mut f)?
    } else if head.starts_with(b"RIFF") && &head[8..] == b"WEBP" {
        webp(&mut f)?
    } else if &head[4..8] == b"ftyp" {
        heif(&mut f)?
    } else {
        return None;
    };
    tiff_date(&mut f, block)
}

/// A date written in a file name: `2026-11-15`, `20261115_093112`,
/// `IMG-20261115-WA0001`. Only whole numbers count, never part of a longer one.
pub fn date_in_name(name: &str) -> Option<DateTime> {
    let b = name.as_bytes();
    let num = |from: usize, n: usize| -> Option<u32> {
        let d = b.get(from..from + n)?;
        d.iter().try_fold(0, |v, c| c.is_ascii_digit().then(|| v * 10 + u32::from(c - b'0')))
    };
    let is_digit = |i: usize| b.get(i).is_some_and(u8::is_ascii_digit);
    for i in 0..b.len() {
        if !is_digit(i) || (i > 0 && is_digit(i - 1)) {
            continue;
        }
        let Some(year) = num(i, 4).filter(|y| (1990..=2100).contains(y)) else { continue };
        let split = b.get(i + 4).copied().filter(|c| matches!(c, b'-' | b'_' | b'.'));
        let (month, day, end) = match split {
            Some(c) if b.get(i + 7) == Some(&c) => (num(i + 5, 2), num(i + 8, 2), i + 10),
            Some(_) => continue,
            None => (num(i + 4, 2), num(i + 6, 2), i + 8),
        };
        if is_digit(end) {
            continue;
        }
        let (Some(month), Some(day)) = (month, day) else { continue };
        if let Some(d) = DateTime::new(i64::from(year), month, day, 0, 0, 0) {
            return Some(d);
        }
    }
    None
}

struct File<'a, R> {
    r: &'a mut R,
    len: u64,
}

impl<R: Read + Seek> File<'_, R> {
    fn at<const N: usize>(&mut self, pos: u64) -> io::Result<[u8; N]> {
        let mut buf = [0; N];
        self.r.seek(SeekFrom::Start(pos))?;
        self.r.read_exact(&mut buf)?;
        Ok(buf)
    }

    fn be32(&mut self, pos: u64) -> Option<u64> {
        self.at(pos).ok().map(|b| u64::from(u32::from_be_bytes(b)))
    }
}

/// Start and end of the TIFF data inside a file.
type Block = (u64, u64);

fn jpeg<R: Read + Seek>(f: &mut File<R>) -> Option<Block> {
    let mut pos = 2;
    for _ in 0..MAX_ENTRIES {
        let [mark, kind, a, b]: [u8; 4] = f.at(pos).ok()?;
        if mark != 0xFF {
            return None;
        }
        if kind == 0xFF {
            pos += 1; // fill byte
            continue;
        }
        if kind == 0xDA || kind == 0xD9 {
            return None; // picture data: no EXIF before it
        }
        let len = u64::from(u16::from_be_bytes([a, b]));
        if len < 2 {
            return None;
        }
        if kind == 0xE1 && len >= 8 && &f.at::<6>(pos + 4).ok()? == b"Exif\0\0" {
            return Some((pos + 10, pos + 2 + len));
        }
        pos += 2 + len;
    }
    None
}

fn png<R: Read + Seek>(f: &mut File<R>) -> Option<Block> {
    let mut pos = 8;
    for _ in 0..MAX_ENTRIES * 64 {
        let len = f.be32(pos)?;
        let kind: [u8; 4] = f.at(pos + 4).ok()?;
        match &kind {
            b"eXIf" => return Some((pos + 8, pos + 8 + len)),
            b"IEND" => return None,
            _ => pos += 12 + len,
        }
    }
    None
}

fn webp<R: Read + Seek>(f: &mut File<R>) -> Option<Block> {
    let mut pos = 12;
    for _ in 0..MAX_ENTRIES {
        let kind: [u8; 4] = f.at(pos).ok()?;
        let len = u64::from(u32::from_le_bytes(f.at(pos + 4).ok()?));
        if &kind == b"EXIF" {
            let start = pos + 8;
            let skip = if len >= 6 && &f.at::<6>(start).ok()? == b"Exif\0\0" { 6 } else { 0 };
            return Some((start + skip, start + len));
        }
        pos += 8 + len + (len & 1);
    }
    None
}

/// HEIC / AVIF: the `meta` box lists the items and where their data is.
fn heif<R: Read + Seek>(f: &mut File<R>) -> Option<Block> {
    let mut pos = 0;
    for _ in 0..MAX_ENTRIES {
        let mut len = f.be32(pos)?;
        let kind: [u8; 4] = f.at(pos + 4).ok()?;
        let mut head = 8;
        if len == 1 {
            len = u64::from_be_bytes(f.at(pos + 8).ok()?);
            head = 16;
        } else if len == 0 {
            len = f.len.checked_sub(pos)?;
        }
        if len < head {
            return None;
        }
        if &kind == b"meta" {
            let size = (len - head).min(f.len.checked_sub(pos + head)?);
            if size > MAX_META {
                return None;
            }
            let mut meta = vec![0; size as usize];
            f.r.seek(SeekFrom::Start(pos + head)).ok()?;
            f.r.read_exact(&mut meta).ok()?;
            let (at, size) = exif_item(meta.get(4..)?)?;
            let skip = f.be32(at)?;
            return Some((at.checked_add(4 + skip)?, at.checked_add(size)?));
        }
        pos = pos.checked_add(len)?;
    }
    None
}

/// A reader over bytes in memory; every read is checked.
struct Bytes<'a>(&'a [u8]);

impl<'a> Bytes<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (a, b) = self.0.split_at_checked(n)?;
        self.0 = b;
        Some(a)
    }

    /// Big-endian number of `n` bytes (0 to 8).
    fn num(&mut self, n: usize) -> Option<u64> {
        (n <= 8).then_some(())?;
        Some(self.take(n)?.iter().fold(0, |v, b| (v << 8) | u64::from(*b)))
    }

    /// The next box: its type and contents.
    fn boxed(&mut self) -> Option<(&'a [u8], Bytes<'a>)> {
        let len = self.num(4)? as usize;
        let kind = self.take(4)?;
        let body = if len == 0 { self.0.len() } else { len.checked_sub(8)? };
        Some((kind, Bytes(self.take(body)?)))
    }
}

/// Position and size of the EXIF item in the file.
fn exif_item(children: &[u8]) -> Option<(u64, u64)> {
    let (mut infos, mut places) = (None, None);
    let mut rest = Bytes(children);
    while let Some((kind, body)) = rest.boxed() {
        match kind {
            b"iinf" => infos = Some(body),
            b"iloc" => places = Some(body),
            _ => {}
        }
    }
    let mut infos = infos?;
    let version = infos.num(4)? >> 24;
    infos.num(if version == 0 { 2 } else { 4 })?;
    let mut wanted = None;
    while let Some((kind, mut b)) = infos.boxed() {
        let version = b.num(4)? >> 24;
        if kind != b"infe" || version < 2 {
            continue;
        }
        let id = b.num(if version == 2 { 2 } else { 4 })?;
        b.num(2)?;
        if b.take(4)? == b"Exif" {
            wanted = Some(id);
            break;
        }
    }
    let wanted = wanted?;
    let mut p = places?;
    let version = p.num(4)? >> 24;
    let sizes = p.num(2)?;
    let (offset, length, base) = ((sizes >> 12) as usize, (sizes >> 8 & 15) as usize, (sizes >> 4 & 15) as usize);
    let index = if version > 0 { (sizes & 15) as usize } else { 0 };
    let wide = if version < 2 { 2 } else { 4 };
    for _ in 0..p.num(wide)? {
        let id = p.num(wide)?;
        let method = if version > 0 { p.num(2)? & 15 } else { 0 };
        p.num(2)?;
        let start = p.num(base)?;
        for part in 0..p.num(2)? {
            p.num(index)?;
            let (at, len) = (p.num(offset)?, p.num(length)?);
            if id == wanted && part == 0 {
                return if method == 0 { Some((start.checked_add(at)?, len)) } else { None };
            }
        }
    }
    None
}

fn tiff_date<R: Read + Seek>(f: &mut File<R>, (start, end): Block) -> Option<DateTime> {
    let end = end.min(f.len);
    let order: [u8; 4] = f.at(start).ok()?;
    let little = match &order {
        b"II*\0" => true,
        b"MM\0*" => false,
        _ => return None,
    };
    let n32 = |b: [u8; 4]| u64::from(if little { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) });
    let n16 = |b: [u8; 2]| u64::from(if little { u16::from_le_bytes(b) } else { u16::from_be_bytes(b) });
    // One list of tags: the values (or offsets) of the wanted ones.
    let list = |f: &mut File<R>, at: u64, want: [u16; 2]| -> Option<[Option<u64>; 2]> {
        let at = start.checked_add(at).filter(|p| *p < end)?;
        let count = n16(f.at(at).ok()?).min(MAX_ENTRIES);
        let mut found = [None; 2];
        for i in 0..count {
            let pos = at + 2 + i * 12;
            if pos + 12 > end {
                break;
            }
            let tag = n16(f.at(pos).ok()?) as u16;
            if let Some(slot) = want.iter().position(|w| *w == tag) {
                found[slot] = Some(n32(f.at(pos + 8).ok()?));
            }
        }
        Some(found)
    };
    let date = |f: &mut File<R>, at: Option<u64>| -> Option<DateTime> {
        let pos = start.checked_add(at?).filter(|p| p + 19 <= end)?;
        parse_date(&f.at::<19>(pos).ok()?)
    };
    let first = n32(f.at(start + 4).ok()?);
    let [written, details] = list(f, first, [0x0132, 0x8769])?;
    let [original, digitised] = details.and_then(|at| list(f, at, [0x9003, 0x9004])).unwrap_or_default();
    date(f, original).or_else(|| date(f, digitised)).or_else(|| date(f, written))
}

/// `2026:11:15 09:31:12`; an unset clock (`0000:00:00`, spaces) is no date.
fn parse_date(b: &[u8; 19]) -> Option<DateTime> {
    let text = std::str::from_utf8(b).ok()?;
    let mut n = text.split([':', ' ', '-']).map(|p| p.parse::<u32>().ok());
    let mut next = || n.next().flatten();
    let (year, month, day) = (next()?, next()?, next()?);
    DateTime::new(i64::from(year), month, day, next()?, next()?, next()?).filter(|d| d.year >= 1900)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Cursor;

    /// TIFF data with the given (tag, date) pairs; 0x0132 goes in the first
    /// list, the others in the details list.
    pub(crate) fn tiff(big: bool, dates: &[(u16, &str)]) -> Vec<u8> {
        let n16 = |v: u16| if big { v.to_be_bytes() } else { v.to_le_bytes() };
        let n32 = |v: u32| if big { v.to_be_bytes() } else { v.to_le_bytes() };
        let (main, details): (Vec<_>, Vec<_>) = dates.iter().partition(|(t, _)| *t == 0x0132);
        let main_len = 2 + 12 * (main.len() + 1) + 4;
        let details_at = 8 + main_len;
        let mut text_at = details_at + 2 + 12 * details.len() + 4;
        let mut out = if big { b"MM\0*".to_vec() } else { b"II*\0".to_vec() };
        out.extend(n32(8));
        let mut texts = Vec::new();
        let mut entry = |out: &mut Vec<u8>, tag: u16, text: &str| {
            out.extend(n16(tag));
            out.extend(n16(2));
            out.extend(n32(20));
            out.extend(n32(text_at as u32));
            text_at += 20;
            texts.extend(text.as_bytes());
            texts.push(0);
        };
        out.extend(n16(main.len() as u16 + 1));
        for (tag, text) in &main {
            entry(&mut out, *tag, text);
        }
        out.extend(n16(0x8769));
        out.extend(n16(4));
        out.extend(n32(1));
        out.extend(n32(details_at as u32));
        out.extend(n32(0));
        out.extend(n16(details.len() as u16));
        for (tag, text) in &details {
            entry(&mut out, *tag, text);
        }
        out.extend(n32(0));
        out.extend(texts);
        out
    }

    pub(crate) fn jpeg_with(tiff: &[u8]) -> Vec<u8> {
        let mut out = vec![0xFF, 0xD8, 0xFF, 0xE0, 0, 4, 1, 2, 0xFF, 0xE1];
        out.extend(((tiff.len() + 8) as u16).to_be_bytes());
        out.extend(b"Exif\0\0");
        out.extend(tiff);
        out.extend([0xFF, 0xDA, 0, 2, 9, 9, 9, 9, 9, 9, 9, 9]);
        out
    }

    fn png_with(tiff: &[u8]) -> Vec<u8> {
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        for (kind, data) in [(b"IHDR", &[0u8; 13][..]), (b"IDAT", &[1, 2, 3]), (b"eXIf", tiff), (b"IEND", &[])] {
            out.extend((data.len() as u32).to_be_bytes());
            out.extend(kind);
            out.extend(data);
            out.extend([0; 4]);
        }
        out
    }

    fn webp_with(tiff: &[u8]) -> Vec<u8> {
        let mut out = b"RIFF\0\0\0\0WEBPVP8 \x03\0\0\0abc\0EXIF".to_vec();
        out.extend((tiff.len() as u32 + 6).to_le_bytes());
        out.extend(b"Exif\0\0");
        out.extend(tiff);
        out
    }

    fn boxed(kind: &[u8], body: &[u8]) -> Vec<u8> {
        let mut out = (body.len() as u32 + 8).to_be_bytes().to_vec();
        out.extend(kind);
        out.extend(body);
        out
    }

    fn heic_with(tiff: &[u8]) -> Vec<u8> {
        let ftyp = boxed(b"ftyp", b"heic\0\0\0\0mif1heic");
        let build = |at: u32| {
            let picture = boxed(b"infe", b"\x02\0\0\0\0\x01\0\0hvc1\0");
            let exif = boxed(b"infe", b"\x02\0\0\0\0\x07\0\0Exif\0");
            let iinf = boxed(b"iinf", &[&[0, 0, 0, 0, 0, 2][..], &picture, &exif].concat());
            let mut iloc = vec![1, 0, 0, 0, 0x44, 0x00, 0, 2];
            iloc.extend([0, 1, 0, 0, 0, 0, 0, 1, 0, 0, 0, 9, 0, 0, 0, 9]);
            iloc.extend([0, 7, 0, 0, 0, 0, 0, 1]);
            iloc.extend(at.to_be_bytes());
            iloc.extend((tiff.len() as u32 + 10).to_be_bytes());
            let mut meta = vec![0; 4];
            meta.extend(boxed(b"hdlr", &[0; 24]));
            meta.extend(iinf);
            meta.extend(boxed(b"iloc", &iloc));
            boxed(b"meta", &meta)
        };
        let at = ftyp.len() + build(0).len() + 8;
        let mut data = 6u32.to_be_bytes().to_vec();
        data.extend(b"Exif\0\0");
        data.extend(tiff);
        [ftyp, build(at as u32), boxed(b"mdat", &data)].concat()
    }

    fn date(bytes: &[u8]) -> Option<DateTime> {
        taken(&mut Cursor::new(bytes))
    }

    const TAKEN: &str = "2025:07:04 18:20:05";

    #[test]
    fn date_taken_in_every_format() {
        let want = DateTime::new(2025, 7, 4, 18, 20, 5);
        for big in [false, true] {
            let t = tiff(big, &[(0x0132, "2026:01:01 00:00:00"), (0x9004, "2025:12:01 00:00:00"), (0x9003, TAKEN)]);
            assert_eq!(date(&t), want, "tiff");
            assert_eq!(date(&jpeg_with(&t)), want, "jpeg");
            assert_eq!(date(&png_with(&t)), want, "png");
            assert_eq!(date(&webp_with(&t)), want, "webp");
            assert_eq!(date(&heic_with(&t)), want, "heic");
        }
    }

    #[test]
    fn falls_back_inside_the_exif_data() {
        let t = tiff(false, &[(0x0132, "2026:01:01 00:00:00"), (0x9004, TAKEN), (0x9003, "0000:00:00 00:00:00")]);
        assert_eq!(date(&jpeg_with(&t)), DateTime::new(2025, 7, 4, 18, 20, 5));
        let t = tiff(false, &[(0x0132, TAKEN), (0x9003, "    :  :     :  :  ")]);
        assert_eq!(date(&t), DateTime::new(2025, 7, 4, 18, 20, 5));
        assert_eq!(date(&tiff(true, &[(0x9003, "2025:13:04 18:20:05")])), None);
        assert_eq!(date(&tiff(true, &[])), None);
    }

    #[test]
    fn files_without_a_date() {
        assert_eq!(date(b""), None);
        assert_eq!(date(b"plain text, long enough to look at"), None);
        assert_eq!(date(&[0xFF, 0xD8, 0xFF, 0xDA, 0, 2, 0, 0, 0, 0, 0, 0]), None);
        assert_eq!(date(&png_with(b"garbage in the chunk")), None);
    }

    #[test]
    fn damaged_files_never_panic_or_hang() {
        let t = tiff(false, &[(0x0132, "2026:01:01 00:00:00"), (0x9003, TAKEN)]);
        let started = std::time::Instant::now();
        for whole in [t.clone(), jpeg_with(&t), png_with(&t), webp_with(&t), heic_with(&t)] {
            for cut in 0..whole.len() {
                let _ = date(&whole[..cut]);
            }
            for i in 0..whole.len() {
                for v in [0x00, 0x01, 0x7F, 0x80, 0xFF] {
                    let mut bad = whole.clone();
                    bad[i] = v;
                    let _ = date(&bad);
                }
            }
        }
        assert!(started.elapsed().as_secs() < 20, "{:?}", started.elapsed());
    }

    #[test]
    fn dates_in_names() {
        let day = |y, m, d| DateTime::new(y, m, d, 0, 0, 0);
        assert_eq!(date_in_name("IMG_20261115_093112.jpg"), day(2026, 11, 15));
        assert_eq!(date_in_name("IMG-20261115-WA0001.jpg"), day(2026, 11, 15));
        assert_eq!(date_in_name("Screenshot 2026-11-15 093112.png"), day(2026, 11, 15));
        assert_eq!(date_in_name("2024_02_29.png"), day(2024, 2, 29));
        assert_eq!(date_in_name("PXL_20231231_235959123.jpg"), day(2023, 12, 31));
        for none in ["a.jpg", "20261399.jpg", "2026-1-5.jpg", "120261115.jpg", "202611150.jpg", "2026-11_15.jpg", "1234567890123.jpg", "2026"] {
            assert_eq!(date_in_name(none), None, "{none}");
        }
    }
}
