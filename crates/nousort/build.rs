//! Embed the icon (`assets/icon/nousort.ico`, icon group 1), the application
//! manifest (`assets/nousort.manifest`: sharp windows on every monitor) and
//! the version details Explorer shows in the Windows binaries.
//!
//! The `.res` file is written directly (no rc.exe / llvm-rc needed), so the
//! same build works with MSVC link.exe and with lld-link under cargo-xwin.

use std::env;
use std::fs;
use std::path::PathBuf;

const ICON: &str = "assets/icon/nousort.ico";
const MANIFEST: &str = "assets/nousort.manifest";
/// Each binary with the name Task Manager and the Startup apps list show.
const BINS: [(&str, &str); 2] = [("nousort", "nousort"), ("nousortctl", "nousort command line")];
const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;
const RT_VERSION: u16 = 16;
const RT_MANIFEST: u16 = 24;
const LANG_EN_US: u16 = 0x0409;

fn main() {
    println!("cargo:rerun-if-changed={ICON}");
    println!("cargo:rerun-if-changed={MANIFEST}");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let ico = fs::read(ICON).expect("read icon");
    let manifest = fs::read(MANIFEST).expect("read manifest");
    let version = env::var("CARGO_PKG_VERSION").unwrap();
    let dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    for (bin, description) in BINS {
        let mut res = icon_res(&ico);
        entry(&mut res, RT_VERSION, 1, 0x0030, &version_info(bin, description, &version));
        entry(&mut res, RT_MANIFEST, 1, 0x0030, &manifest);
        let out = dir.join(format!("{bin}.res"));
        fs::write(&out, res).expect("write .res");
        println!("cargo:rustc-link-arg-bin={bin}={}", out.display());
    }
}

/// One block of a version resource: header, UTF-16 key, value, children.
/// `value_len` counts bytes, or UTF-16 units for text.
fn block(key: &str, value_len: usize, text: bool, value: &[u8], children: &[Vec<u8>]) -> Vec<u8> {
    let mut b = Vec::new();
    b.extend([0, 0]); // length, set at the end
    b.extend((value_len as u16).to_le_bytes());
    b.extend(u16::from(text).to_le_bytes());
    b.extend(utf16(key));
    for part in std::iter::once(value).chain(children.iter().map(Vec::as_slice)).filter(|p| !p.is_empty()) {
        while !b.len().is_multiple_of(4) {
            b.push(0);
        }
        b.extend(part);
    }
    let len = b.len() as u16;
    b[..2].copy_from_slice(&len.to_le_bytes());
    b
}

/// UTF-16LE with a closing zero.
fn utf16(s: &str) -> Vec<u8> {
    s.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect()
}

/// `VS_VERSIONINFO` (US English, Unicode).
fn version_info(bin: &str, description: &str, version: &str) -> Vec<u8> {
    let core = version.split(['-', '+']).next().unwrap_or_default();
    let mut n = core.split('.').map(|p| p.parse::<u32>().expect("numeric version"));
    let mut next = || n.next().unwrap_or(0);
    let (major, minor, patch) = (next(), next(), next());
    let (high, low) = ((major << 16) | minor, patch << 16);
    let prerelease = u32::from(version.contains('-')) * 0x2; // VS_FF_PRERELEASE
    let fixed: Vec<u8> = [
        0xFEEF_04BD, // signature
        0x0001_0000, // structure version
        high,        // file version
        low,
        high, // product version
        low,
        0x3F, // valid flags
        prerelease,
        0x0004_0004, // VOS_NT_WINDOWS32
        1,           // VFT_APP
        0,
        0,
        0,
    ]
    .into_iter()
    .flat_map(u32::to_le_bytes)
    .collect();
    let exe = format!("{bin}.exe");
    let strings: Vec<Vec<u8>> = [
        ("CompanyName", "nousort contributors"),
        ("FileDescription", description),
        ("FileVersion", version),
        ("InternalName", bin),
        ("LegalCopyright", "MIT or Apache-2.0 license"),
        ("OriginalFilename", exe.as_str()),
        ("ProductName", "nousort"),
        ("ProductVersion", version),
    ]
    .into_iter()
    .map(|(k, v)| block(k, v.encode_utf16().count() + 1, true, &utf16(v), &[]))
    .collect();
    let table = block("040904B0", 0, true, &[], &strings);
    let translation: Vec<u8> = [LANG_EN_US, 0x04B0].into_iter().flat_map(u16::to_le_bytes).collect();
    let var = block("Translation", 4, false, &translation, &[]);
    let children = [block("StringFileInfo", 0, true, &[], &[table]), block("VarFileInfo", 0, true, &[], &[var])];
    block("VS_VERSION_INFO", fixed.len(), false, &fixed, &children)
}

fn u16_at(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([b[i], b[i + 1]])
}

fn u32_at(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}

/// One resource entry with ordinal type and name.
fn entry(out: &mut Vec<u8>, kind: u16, name: u16, flags: u16, data: &[u8]) {
    out.extend((data.len() as u32).to_le_bytes());
    out.extend(32u32.to_le_bytes()); // header size
    out.extend([0xFF, 0xFF]);
    out.extend(kind.to_le_bytes());
    out.extend([0xFF, 0xFF]);
    out.extend(name.to_le_bytes());
    out.extend(0u32.to_le_bytes()); // data version
    out.extend(flags.to_le_bytes());
    out.extend(LANG_EN_US.to_le_bytes());
    out.extend(0u32.to_le_bytes()); // version
    out.extend(0u32.to_le_bytes()); // characteristics
    out.extend(data);
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
}

/// Convert an `.ico` file into RT_ICON entries plus one RT_GROUP_ICON.
fn icon_res(ico: &[u8]) -> Vec<u8> {
    assert!(ico.len() >= 6 && u16_at(ico, 2) == 1, "not an .ico file");
    let count = u16_at(ico, 4) as usize;
    let mut res = Vec::new();
    // A .res file starts with an empty 32-byte entry.
    res.extend([0, 0, 0, 0, 32, 0, 0, 0, 0xFF, 0xFF, 0, 0, 0xFF, 0xFF, 0, 0]);
    res.extend([0u8; 16]);

    let mut group = Vec::new();
    group.extend(0u16.to_le_bytes());
    group.extend(1u16.to_le_bytes());
    group.extend((count as u16).to_le_bytes());
    for i in 0..count {
        let e = 6 + i * 16;
        let size = u32_at(ico, e + 8) as usize;
        let offset = u32_at(ico, e + 12) as usize;
        let id = (i + 1) as u16;
        entry(&mut res, RT_ICON, id, 0x1010, &ico[offset..offset + size]);
        // GRPICONDIRENTRY: the ICONDIRENTRY fields with the offset replaced by the id.
        group.extend(&ico[e..e + 12]);
        group.extend(id.to_le_bytes());
    }
    entry(&mut res, RT_GROUP_ICON, 1, 0x1030, &group);
    res
}
