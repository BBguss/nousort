//! Extension → category table (the default-rules table of the spec).

use serde::{Deserialize, Serialize};

/// A file type family. The extension lists are the ones of the default rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Category {
    Images,
    Videos,
    Audio,
    Pdf,
    Office,
    Text,
    Keys,
    Installers,
    Archives,
}

impl Category {
    pub const ALL: [Category; 9] = [
        Category::Images,
        Category::Videos,
        Category::Audio,
        Category::Pdf,
        Category::Office,
        Category::Text,
        Category::Keys,
        Category::Installers,
        Category::Archives,
    ];

    /// The name used in files and in the page.
    pub fn id(self) -> &'static str {
        match self {
            Category::Images => "images",
            Category::Videos => "videos",
            Category::Audio => "audio",
            Category::Pdf => "pdf",
            Category::Office => "office",
            Category::Text => "text",
            Category::Keys => "keys",
            Category::Installers => "installers",
            Category::Archives => "archives",
        }
    }

    /// Lowercase extensions (no dot) that belong to this category.
    pub fn extensions(self) -> &'static [&'static str] {
        match self {
            Category::Images => &[
                "jpg", "jpeg", "png", "gif", "webp", "heic", "heif", "bmp", "tif", "tiff", "avif", "svg",
            ],
            Category::Videos => &["mp4", "mkv", "mov", "avi", "webm", "wmv", "flv", "3gp", "m4v"],
            Category::Audio => &["mp3", "m4a", "wav", "flac", "ogg", "opus", "aac", "wma"],
            Category::Pdf => &["pdf"],
            Category::Office => &["doc", "docx", "xls", "xlsx", "ppt", "pptx", "odt", "ods", "odp", "rtf"],
            Category::Text => &["txt", "md", "csv", "json", "xml", "log"],
            Category::Keys => &["pem", "key", "pfx", "p12", "ovpn"],
            Category::Installers => &["exe", "msi", "msix", "appx", "apk"],
            Category::Archives => &["zip", "rar", "7z", "tar", "gz", "tgz", "xz"],
        }
    }

    /// Category of an extension (with or without a leading dot), case-insensitive.
    pub fn of_ext(ext: &str) -> Option<Category> {
        let ext = ext.trim_start_matches('.').to_ascii_lowercase();
        if ext.is_empty() {
            return None;
        }
        Category::ALL.into_iter().find(|c| c.extensions().contains(&ext.as_str()))
    }
}

/// Extension of a file name (text after the last dot), or `None` when there is
/// none. A name whose only dot is the first character (`.bashrc`) has none.
pub fn extension(name: &str) -> Option<&str> {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() => Some(ext),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_the_written_names() {
        for c in Category::ALL {
            assert_eq!(serde_json::to_value(c).unwrap(), c.id());
        }
    }

    #[test]
    fn of_ext_is_case_insensitive() {
        assert_eq!(Category::of_ext("MP4"), Some(Category::Videos));
        assert_eq!(Category::of_ext(".Jpg"), Some(Category::Images));
        assert_eq!(Category::of_ext("pem"), Some(Category::Keys));
        assert_eq!(Category::of_ext("7z"), Some(Category::Archives));
        assert_eq!(Category::of_ext("xyz"), None);
        assert_eq!(Category::of_ext(""), None);
    }

    #[test]
    fn extension_of_names() {
        assert_eq!(extension("a.tar.gz"), Some("gz"));
        assert_eq!(extension("README"), None);
        assert_eq!(extension(".bashrc"), None);
        assert_eq!(extension("trailing."), None);
    }

    #[test]
    fn no_extension_in_two_categories() {
        let mut seen = std::collections::HashSet::new();
        for c in Category::ALL {
            for e in c.extensions() {
                assert!(seen.insert(*e), "{e} listed twice");
            }
        }
    }
}
