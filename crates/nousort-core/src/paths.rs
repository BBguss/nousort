//! Destination/watch paths with known-folder placeholders (`{Downloads}\Installers`).

use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// A Windows known folder (resolved by the binary via `FOLDERID_*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KnownFolder {
    Downloads,
    Desktop,
    Documents,
    Pictures,
    Videos,
    Music,
    Profile,
}

impl KnownFolder {
    pub const ALL: [KnownFolder; 7] = [
        KnownFolder::Downloads,
        KnownFolder::Desktop,
        KnownFolder::Documents,
        KnownFolder::Pictures,
        KnownFolder::Videos,
        KnownFolder::Music,
        KnownFolder::Profile,
    ];

    /// Placeholder name as written between braces.
    pub fn name(self) -> &'static str {
        match self {
            KnownFolder::Downloads => "Downloads",
            KnownFolder::Desktop => "Desktop",
            KnownFolder::Documents => "Documents",
            KnownFolder::Pictures => "Pictures",
            KnownFolder::Videos => "Videos",
            KnownFolder::Music => "Music",
            KnownFolder::Profile => "Profile",
        }
    }

    pub fn from_name(name: &str) -> Option<KnownFolder> {
        KnownFolder::ALL.into_iter().find(|k| k.name().eq_ignore_ascii_case(name))
    }
}

/// A path that is either a known folder plus an optional sub-path, or a literal
/// path. Serialised as one string: `"{Pictures}"`, `"{Downloads}\\Installers"`,
/// `"D:\\Archives"`. Sub-paths use `\` and may contain the `{yyyy-MM}` token.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum PathSpec {
    Known { folder: KnownFolder, rest: String },
    /// A literal path; relative ones resolve against the user profile.
    Absolute(String),
}

impl PathSpec {
    pub fn known(folder: KnownFolder, rest: &str) -> PathSpec {
        PathSpec::Known { folder, rest: rest.to_string() }
    }

    /// Apply `f` to the textual part that may hold tokens.
    pub fn map_text(&self, f: impl Fn(&str) -> String) -> PathSpec {
        match self {
            PathSpec::Known { folder, rest } => PathSpec::Known { folder: *folder, rest: f(rest) },
            PathSpec::Absolute(p) => PathSpec::Absolute(f(p)),
        }
    }
}

/// A string that is not a valid [`PathSpec`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PathSpecError {
    #[error("empty path")]
    Empty,
    #[error("unknown folder placeholder {{{0}}}")]
    UnknownPlaceholder(String),
}

impl FromStr for PathSpec {
    type Err = PathSpecError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let s = s.trim();
        if s.is_empty() {
            return Err(PathSpecError::Empty);
        }
        if let Some(inner) = s.strip_prefix('{') {
            if let Some((name, rest)) = inner.split_once('}') {
                // `{yyyy-MM}` and friends only appear inside a sub-path.
                let folder =
                    KnownFolder::from_name(name).ok_or_else(|| PathSpecError::UnknownPlaceholder(name.to_string()))?;
                let rest = rest.split(['\\', '/']).filter(|c| !c.is_empty()).collect::<Vec<_>>().join("\\");
                return Ok(PathSpec::Known { folder, rest });
            }
        }
        Ok(PathSpec::Absolute(s.to_string()))
    }
}

impl fmt::Display for PathSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PathSpec::Known { folder, rest } if rest.is_empty() => write!(f, "{{{}}}", folder.name()),
            PathSpec::Known { folder, rest } => write!(f, "{{{}}}\\{rest}", folder.name()),
            PathSpec::Absolute(p) => f.write_str(p),
        }
    }
}

/// `C:\…`, `C:/…`, `\\server\…` or a rooted `\…` / `/…`.
fn is_absolute(p: &str) -> bool {
    let b = p.as_bytes();
    let drive = b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/');
    drive || p.starts_with('\\') || p.starts_with('/')
}

fn push_components(mut base: PathBuf, rest: &str) -> PathBuf {
    for c in rest.split(['\\', '/']).filter(|c| !c.is_empty()) {
        base.push(c);
    }
    base
}

impl PathSpec {
    /// The same folder as `other`? Ignores case, `/` or `\` and a separator
    /// at the end, as Windows does.
    pub fn same_as(&self, other: &PathSpec) -> bool {
        let key = |p: &PathSpec| p.to_string().replace('/', "\\").trim_end_matches('\\').to_lowercase();
        key(self) == key(other)
    }

    /// Can this be a folder at all? `false` for characters Windows does not
    /// allow in names, a colon anywhere but after the drive letter, and a drive
    /// letter without `\` (`D:`, `D:x`), which would depend on the current folder.
    pub fn is_well_formed(&self) -> bool {
        let names = match self {
            PathSpec::Known { rest, .. } => rest.as_str(),
            PathSpec::Absolute(p) => {
                let b = p.as_bytes();
                let drive = b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':';
                if drive && !is_absolute(p) {
                    return false;
                }
                if drive { &p[2..] } else { p }
            }
        };
        !names.chars().any(|c| c.is_control() || matches!(c, '<' | '>' | '"' | '|' | '?' | '*' | ':'))
    }

    /// Real path, with known folders looked up through `kf`. Relative literal
    /// paths hang off the user profile.
    pub fn resolve(&self, kf: &dyn Fn(KnownFolder) -> PathBuf) -> PathBuf {
        match self {
            PathSpec::Known { folder, rest } => push_components(kf(*folder), rest),
            PathSpec::Absolute(p) if is_absolute(p) => PathBuf::from(p),
            PathSpec::Absolute(p) => push_components(kf(KnownFolder::Profile), p),
        }
    }
}

impl Serialize for PathSpec {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for PathSpec {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake(k: KnownFolder) -> PathBuf {
        PathBuf::from("/home/u").join(k.name())
    }

    #[test]
    fn pathspec_roundtrip() {
        let p: PathSpec = "{Downloads}\\Installers".parse().unwrap();
        assert_eq!(p, PathSpec::known(KnownFolder::Downloads, "Installers"));
        assert_eq!(p.to_string(), "{Downloads}\\Installers");

        let p: PathSpec = "{Pictures}".parse().unwrap();
        assert_eq!(p, PathSpec::known(KnownFolder::Pictures, ""));
        assert_eq!(p.to_string(), "{Pictures}");

        let p: PathSpec = "{Pictures}\\Screenshots\\{yyyy-MM}".parse().unwrap();
        assert_eq!(p, PathSpec::known(KnownFolder::Pictures, "Screenshots\\{yyyy-MM}"));
        assert_eq!(p.to_string(), "{Pictures}\\Screenshots\\{yyyy-MM}");

        let p: PathSpec = "D:\\Archives".parse().unwrap();
        assert_eq!(p, PathSpec::Absolute("D:\\Archives".into()));
        assert_eq!(p.to_string(), "D:\\Archives");
    }

    #[test]
    fn pathspec_rejects_bad_input() {
        assert_eq!("".parse::<PathSpec>(), Err(PathSpecError::Empty));
        assert_eq!("{Nope}\\x".parse::<PathSpec>(), Err(PathSpecError::UnknownPlaceholder("Nope".into())));
    }

    #[test]
    fn pathspec_placeholder_case_and_separators() {
        let p: PathSpec = "{downloads}/Installers/".parse().unwrap();
        assert_eq!(p, PathSpec::known(KnownFolder::Downloads, "Installers"));
    }

    #[test]
    fn resolve_known_and_absolute() {
        let p = PathSpec::known(KnownFolder::Pictures, "Screenshots\\2026-11");
        assert_eq!(p.resolve(&fake), PathBuf::from("/home/u/Pictures/Screenshots/2026-11"));
        assert_eq!(PathSpec::known(KnownFolder::Music, "").resolve(&fake), PathBuf::from("/home/u/Music"));
        assert_eq!(PathSpec::Absolute("D:\\Archives".into()).resolve(&fake), PathBuf::from("D:\\Archives"));
        // relative literal paths hang off the profile
        assert_eq!(PathSpec::Absolute("Stuff\\Old".into()).resolve(&fake), PathBuf::from("/home/u/Profile/Stuff/Old"));
    }

    #[test]
    fn serde_as_string() {
        #[derive(Serialize, Deserialize, PartialEq, Debug)]
        struct T {
            p: PathSpec,
        }
        let t = T { p: PathSpec::known(KnownFolder::Downloads, "Installers") };
        let text = toml::to_string(&t).unwrap();
        assert!(text.contains(r#"p = '{Downloads}\Installers'"#) || text.contains(r#"p = "{Downloads}\\Installers""#), "{text}");
        assert_eq!(toml::from_str::<T>(&text).unwrap(), t);
    }
}
