//! The values behind `{tokens}` in destinations. Which tokens exist is listed
//! once, in [`crate::rules::KNOWN_TOKENS`].

use crate::calendar::DateTime;
use crate::classify::{self, Category};
use crate::facts::Subject;
use crate::rename::is_device_name;

/// Folder name used when a file has no value for a token (no extension, no
/// category), so a destination never loses a level.
pub const NO_VALUE: &str = "Other";

/// English folder name of a category, the same names the default rules use.
pub fn category_folder(c: Category) -> &'static str {
    match c {
        Category::Images => "Images",
        Category::Videos => "Videos",
        Category::Audio => "Audio",
        Category::Pdf => "PDF",
        Category::Office => "Office",
        Category::Text => "Text",
        Category::Keys => "Keys",
        Category::Installers => "Installers",
        Category::Archives => "Archives",
    }
}

/// The text for one token (without braces); `None` for an unknown token.
/// Never holds a path separator or another character Windows refuses.
pub fn value(token: &str, s: &Subject) -> Option<String> {
    let (token, date) = match token.strip_prefix("taken:") {
        Some(t @ ("yyyy-MM" | "yyyy" | "MM" | "dd")) => (t, &(|| s.taken()) as &dyn Fn() -> DateTime),
        Some(_) => return None,
        None => (token, &(|| s.probe.local(s.file.modified)) as &dyn Fn() -> DateTime),
    };
    let ext = classify::extension(s.file.name);
    Some(match token {
        "yyyy-MM" => {
            let d = date();
            format!("{:04}-{:02}", d.year, d.month)
        }
        "yyyy" => format!("{:04}", date().year),
        "MM" => format!("{:02}", date().month),
        "dd" => format!("{:02}", date().day),
        "ext" => ext.map(|e| safe(&e.to_lowercase())).unwrap_or_else(|| NO_VALUE.into()),
        "category" => ext.and_then(Category::of_ext).map_or(NO_VALUE, category_folder).to_string(),
        "source" => s.probe.source().and_then(|x| x.name().map(safe)).unwrap_or_else(|| NO_VALUE.into()),
        _ => return None,
    })
}

/// Replace every known token in `text`. Values are inserted as they are: a
/// value that looks like a token is not expanded again. Unknown tokens stay.
pub fn expand(text: &str, s: &Subject) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find('{') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        match tail.find('}').and_then(|end| Some((end, value(&tail[1..end], s)?))) {
            Some((end, v)) => {
                out.push_str(&v);
                rest = &tail[end + 1..];
            }
            None => {
                out.push('{');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// [`expand`] for a destination: each folder that holds a token gets a name
/// Windows accepts, also when only the whole of it would be refused (`co{ext}`).
/// Folders without a token stay as the user typed them.
pub fn expand_path(text: &str, s: &Subject) -> String {
    let mut out = String::with_capacity(text.len());
    for part in text.split_inclusive(['\\', '/']) {
        let name = part.trim_end_matches(['\\', '/']);
        let filled = expand(name, s);
        if filled == name {
            out.push_str(name);
        } else {
            out.push_str(&folder_name(&filled));
        }
        out.push_str(&part[name.len()..]);
    }
    out
}

/// `name` without the dots and spaces at the end that Windows drops, and
/// never a device (`AUX`, `COM1`…).
fn folder_name(name: &str) -> String {
    let name = name.trim_end_matches([' ', '.']);
    match name {
        "" => NO_VALUE.to_string(),
        n if is_device_name(n) => format!("_{n}"),
        n => n.to_string(),
    }
}

/// One part of a path made from outside text: characters Windows refuses
/// become `_`, and the rest as for [`expand_path`].
pub(crate) fn safe(text: &str) -> String {
    let clean: String = text
        .chars()
        .map(|c| if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') { '_' } else { c })
        .collect();
    folder_name(clean.trim_start())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::facts::{NoProbe, Probe};
    use crate::rules::FileFacts;

    /// 2026-11-15T09:31:12Z
    const NOV_15_2026: i64 = 1_794_735_072;

    fn of(name: &str) -> Subject<'_> {
        Subject::plain(FileFacts { name, size: 1, modified: NOV_15_2026 }, &NoProbe)
    }

    #[test]
    fn date_parts() {
        assert_eq!(expand("{yyyy}\\{MM}\\{dd}", &of("a.pdf")), "2026\\11\\15");
        assert_eq!(expand("{yyyy}-{MM}-{dd} {yyyy-MM}", &of("a.pdf")), "2026-11-15 2026-11");
    }

    #[test]
    fn dates_follow_the_local_calendar() {
        struct Plus15h;
        impl Probe for Plus15h {
            fn local(&self, unix: i64) -> DateTime {
                DateTime::utc(unix + 15 * 3600)
            }
        }
        let s = Subject { probe: &Plus15h, ..of("a.pdf") };
        assert_eq!(expand("{dd}", &s), "16");
    }

    #[test]
    fn type_tokens() {
        assert_eq!(expand("By type\\{category}\\{ext}", &of("Report.PDF")), "By type\\PDF\\pdf");
        assert_eq!(expand("{category}", &of("song.mp3")), "Audio");
        assert_eq!(expand("{category}\\{ext}", &of("x.xyz")), "Other\\xyz");
        assert_eq!(expand("{category}\\{ext}", &of("Makefile")), "Other\\Other", "never an empty level");
    }

    #[test]
    fn source_token_is_the_site() {
        struct From(&'static str);
        impl Probe for From {
            fn source(&self) -> Option<crate::source::Source> {
                crate::source::parse_zone(self.0.as_bytes())
            }
        }
        let s = Subject { probe: &From("ReferrerUrl=https://www.example.com/a?b=c"), ..of("a.pdf") };
        assert_eq!(expand("Web\\{source}", &s), "Web\\example.com");
        assert_eq!(expand("Web\\{source}", &of("a.pdf")), "Web\\Other");
    }

    #[test]
    fn date_taken_falls_back_to_name_then_last_change() {
        struct Photo(Option<DateTime>);
        impl Probe for Photo {
            fn taken(&self) -> Option<DateTime> {
                self.0
            }
        }
        let photo = Photo(DateTime::new(2024, 7, 3, 8, 0, 0));
        let s = Subject { probe: &photo, ..of("IMG_20250101.jpg") };
        assert_eq!(expand("{taken:yyyy}\\{taken:yyyy-MM}\\{taken:MM}.{taken:dd}", &s), "2024\\2024-07\\07.03");
        assert_eq!(expand("{yyyy-MM}", &s), "2026-11", "the plain tokens keep meaning the last change");
        assert_eq!(expand("{taken:yyyy-MM}", &of("IMG_20250101.jpg")), "2025-01");
        assert_eq!(expand("{taken:yyyy-MM}", &of("cat.jpg")), "2026-11");
        assert_eq!(expand("{taken:ext}", &of("cat.jpg")), "{taken:ext}");
    }

    #[test]
    fn unknown_tokens_and_loose_braces_stay() {
        assert_eq!(expand("{artist}\\{yyyy}", &of("a.mp3")), "{artist}\\2026");
        assert_eq!(expand("a{yyyy", &of("a.mp3")), "a{yyyy");
        assert_eq!(expand("a}{MM}{", &of("a.mp3")), "a}11{");
    }

    #[test]
    fn values_are_never_expanded_again() {
        assert_eq!(expand("{ext}", &of("a.{MM}")), "{mm}");
    }

    #[test]
    fn values_are_safe_folder_names() {
        assert_eq!(expand("{ext}", &of("a.b:c")), "b_c");
        assert_eq!(safe("a/b\\c"), "a_b_c");
        assert_eq!(safe("name. . "), "name");
        assert_eq!(safe(" .. "), NO_VALUE);
        assert_eq!(safe(""), NO_VALUE);
    }

    #[test]
    fn values_are_never_device_names() {
        for (file, folder) in [("paper.aux", "_aux"), ("x.NUL", "_nul"), ("x.com1", "_com1"), ("x.com", "com"), ("x.auxi", "auxi")] {
            assert_eq!(expand("{ext}", &of(file)), folder);
        }
        assert_eq!(safe("con .txt"), "_con .txt", "whatever follows the first dot");
        assert_eq!(safe("aux. ."), "_aux");
    }

    #[test]
    fn every_folder_of_a_destination_is_a_name_windows_accepts() {
        let of_ext = |text: &str, file: &str| expand_path(text, &of(file));
        assert_eq!(of_ext("By type\\{ext}\\{yyyy}", "paper.aux"), "By type\\_aux\\2026");
        // Not a device on its own, but together with the text around it.
        assert_eq!(of_ext("D:\\co{ext}\\x", "a.n"), "D:\\_con\\x");
        assert_eq!(of_ext("l{ext}.{yyyy}", "a.pt1"), "_lpt1.2026");
        // Dots and spaces at the end of a folder name.
        assert_eq!(of_ext("{ext}. \\{MM} .", "a.pdf"), "pdf\\11");
        assert_eq!(of_ext("a/{ext}/b", "a.pdf"), "a/pdf/b");
        // What the user typed without a token is left as it is.
        assert_eq!(of_ext("C:\\Docs.\\{MM}", "a.pdf"), "C:\\Docs.\\11");
        assert_eq!(of_ext("\\\\nas\\share\\{ext}", "a.prn"), "\\\\nas\\share\\_prn");
    }
}
