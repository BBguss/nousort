//! New names for files a rule moves: a template with the destination tokens
//! plus `{name}` (the old name without its extension). The extension always
//! stays, and the result is always a name Windows accepts. Whether that name
//! is free is decided when the file is moved, as for any other move.

use crate::classify;
use crate::facts::Subject;
use crate::rules::KNOWN_TOKENS;
use crate::tokens;

/// Longest new name in UTF-16 units. Leaves room under the 255 of NTFS for
/// ` (123)` and for the suffix of a copy that is still being written.
pub const MAX_NAME: usize = 220;

/// The tokens a rename template may hold: `name` and [`KNOWN_TOKENS`].
pub fn known_tokens() -> impl Iterator<Item = &'static str> {
    std::iter::once("name").chain(KNOWN_TOKENS.iter().copied())
}

/// What is wrong with a template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TemplateProblem {
    /// This `{…}` (or loose brace) is not one of [`known_tokens`].
    UnknownToken(String),
    /// Empty, or holds a character that cannot be in a file name.
    BadName,
}

pub fn check(template: &str) -> Option<TemplateProblem> {
    if let Some(t) = crate::rules::unknown_token(&template.replace("{name}", "")) {
        return Some(TemplateProblem::UnknownToken(t));
    }
    let bad = crate::rules::without_tokens(template)
        .chars()
        .any(|c| c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'));
    (bad || template.trim().is_empty()).then_some(TemplateProblem::BadName)
}

/// The name `template` gives the file: tokens replaced, unsafe characters
/// `_`, never a device name (`CON`, `NUL`…), never too long, the old
/// extension kept. A template that leaves nothing keeps the old name.
pub fn new_name(template: &str, s: &Subject) -> String {
    let old = s.file.name;
    let ext = classify::extension(old);
    let stem = ext.map_or(old, |e| &old[..old.len() - e.len() - 1]);
    // Pieces around {name} are expanded one by one, so braces in the old name
    // are never taken for tokens.
    let text = template.split("{name}").map(|part| tokens::expand(part, s)).collect::<Vec<_>>().join(stem);
    let mut text: String = text
        .chars()
        .map(|c| if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') { '_' } else { c })
        .collect();
    // "{name}.{ext}" means the same as "{name}".
    if let Some(e) = ext {
        let end = format!(".{}", e.to_lowercase());
        if text.to_lowercase().ends_with(&end) && text.is_char_boundary(text.len() - end.len()) {
            text.truncate(text.len() - end.len());
        }
    }
    let ext_len = ext.map_or(0, |e| e.encode_utf16().count() + 1);
    let mut left = MAX_NAME.saturating_sub(ext_len + 1);
    let cut: String = text
        .trim()
        .chars()
        .take_while(|c| {
            let fits = c.len_utf16() <= left;
            left = left.saturating_sub(c.len_utf16());
            fits
        })
        .collect();
    let mut stem = cut.trim_matches(|c: char| c == ' ').trim_end_matches(['.', ' ']).to_string();
    if stem.is_empty() {
        return old.to_string();
    }
    if is_device_name(&stem) {
        stem.insert(0, '_');
    }
    match ext {
        Some(e) => format!("{stem}.{e}"),
        None => stem,
    }
}

/// Names Windows takes for a device, whatever follows the first dot.
pub(crate) fn is_device_name(name: &str) -> bool {
    let base = name.split('.').next().unwrap_or("").trim_end().to_uppercase();
    if ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&base.as_str()) {
        return true;
    }
    let mut c = base.chars();
    let (head, last): (String, Option<char>) = (c.by_ref().take(3).collect(), c.next());
    (head == "COM" || head == "LPT") && last.is_some_and(|d| "0123456789¹²³".contains(d)) && c.next().is_none()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::facts::NoProbe;
    use crate::rules::FileFacts;

    /// 2026-11-15T09:31:12Z
    const NOV_15_2026: i64 = 1_794_735_072;

    fn name(template: &str, old: &str) -> String {
        new_name(template, &Subject::plain(FileFacts { name: old, size: 1, modified: NOV_15_2026 }, &NoProbe))
    }

    #[test]
    fn templates() {
        assert_eq!(name("{yyyy}-{MM}-{dd} {name}", "Invoice.PDF"), "2026-11-15 Invoice.PDF");
        assert_eq!(name("{category} {name}", "a.b.jpg"), "Images a.b.jpg");
        assert_eq!(name("scan", "x.pdf"), "scan.pdf");
        assert_eq!(name("{yyyy} {name}", "Makefile"), "2026 Makefile");
        assert_eq!(name("{name}", ".bashrc"), ".bashrc");
    }

    #[test]
    fn extension_is_never_changed_or_doubled() {
        assert_eq!(name("{name}.{ext}", "Photo.JPG"), "Photo.JPG");
        assert_eq!(name("{name}.exe", "Photo.jpg"), "Photo.exe.jpg");
        assert_eq!(name("x.JPG", "Photo.jpg"), "x.jpg");
    }

    #[test]
    fn result_is_always_a_valid_name() {
        assert_eq!(name("a/b\\c:d*e", "x.txt"), "a_b_c_d_e.txt");
        assert_eq!(name("CON", "x.txt"), "_CON.txt");
        assert_eq!(name("com1", "x"), "_com1");
        assert_eq!(name("lpt9.old", "x.txt"), "_lpt9.old.txt");
        assert_eq!(name("COMMON", "x.txt"), "COMMON.txt");
        assert_eq!(name("com10", "x.txt"), "com10.txt");
        assert_eq!(name("{name} . .", "x.txt"), "x.txt");
        assert_eq!(name("  ", "x.txt"), "x.txt");
        assert_eq!(name("..", "x.txt"), "x.txt");
    }

    #[test]
    fn long_names_are_cut_before_the_extension() {
        let long = "é".repeat(240);
        let out = name("{yyyy} {name}", &format!("{long}.jpeg"));
        assert!(out.starts_with("2026 é") && out.ends_with("é.jpeg"));
        assert!(out.encode_utf16().count() <= MAX_NAME);
        // A pair of UTF-16 units is never split.
        let out = name("{name}", &format!("{}.png", "😀".repeat(200)));
        assert!(out.ends_with("😀.png") && out.encode_utf16().count() <= MAX_NAME);
    }

    #[test]
    fn braces_in_the_old_name_are_text() {
        assert_eq!(name("{name}-{dd}", "{MM}{name}.txt"), "{MM}{name}-15.txt");
    }

    #[test]
    fn template_problems() {
        assert_eq!(check("{yyyy}-{MM} {name}"), None);
        assert_eq!(check("photo"), None);
        assert_eq!(check("{artist} {name}"), Some(TemplateProblem::UnknownToken("{artist}".into())));
        assert_eq!(check("{name"), Some(TemplateProblem::UnknownToken("{name".into())));
        for bad in ["", "  ", "a\\{name}", "a/b", "what?", "a:b"] {
            assert_eq!(check(bad), Some(TemplateProblem::BadName), "{bad:?}");
        }
    }
}
