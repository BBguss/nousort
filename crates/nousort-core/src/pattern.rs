//! Regular expressions for file names. The engine (`regex-lite`) always runs in
//! time proportional to pattern times name, so no pattern can hang the app;
//! its size limit refuses patterns that would need a lot of memory.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use regex_lite::{Regex, RegexBuilder};

/// Longest pattern accepted, in bytes.
pub const MAX_PATTERN: usize = 1_000;
/// Compiled patterns kept; the cache starts over when it is full.
const CACHE: usize = 64;

/// Compile a file-name pattern. Matching ignores the case of A to Z and looks
/// anywhere in the name; `^` and `$` tie it to the start and the end.
/// The error is one readable line.
pub fn compile(pattern: &str) -> Result<Regex, String> {
    if pattern.len() > MAX_PATTERN {
        return Err(format!("longer than {MAX_PATTERN} characters"));
    }
    RegexBuilder::new(pattern).case_insensitive(true).size_limit(1 << 20).build().map_err(|e| {
        let text = e.to_string();
        text.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" ")
    })
}

/// Does `pattern` match `name`? A pattern that does not compile matches nothing.
pub fn matches(pattern: &str, name: &str) -> bool {
    static SEEN: OnceLock<Mutex<HashMap<String, Option<Arc<Regex>>>>> = OnceLock::new();
    let compiled = {
        let mut seen = SEEN.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
        match seen.get(pattern) {
            Some(r) => r.clone(),
            None => {
                if seen.len() >= CACHE {
                    seen.clear();
                }
                let r = compile(pattern).ok().map(Arc::new);
                seen.insert(pattern.to_string(), r.clone());
                r
            }
        }
    };
    compiled.is_some_and(|r| r.is_match(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_anywhere_and_ignores_case() {
        assert!(matches(r"invoice[-_ ]?\d{4}", "ACME Invoice_2026.pdf"));
        assert!(!matches(r"invoice[-_ ]?\d{4}", "invoice.pdf"));
        assert!(matches(r"^IMG_\d+\.jpe?g$", "img_0042.JPG"));
        assert!(!matches(r"^IMG_\d+\.jpe?g$", "my img_0042.jpg"));
    }

    #[test]
    fn errors_are_readable_and_match_nothing() {
        for bad in ["(", "[a-", "a{2", "*x", r"\p{Greek}", "(?<n>a)(?<n>b)"] {
            let e = compile(bad).unwrap_err();
            assert!(!e.is_empty() && !e.contains('\n'), "{bad}: {e:?}");
            assert!(!matches(bad, "anything a"), "{bad}");
        }
        assert!(compile(&"a".repeat(MAX_PATTERN + 1)).is_err());
        assert!(compile("(a{1000}){1000}").is_err(), "too much memory");
    }

    #[test]
    fn hostile_patterns_stay_fast() {
        let name = "a".repeat(255);
        let started = std::time::Instant::now();
        assert!(!matches("^(a+)+$x", &name));
        assert!(!matches("(a|a|a|a)*b", &name));
        assert!(!matches("(.*)(.*)(.*)(.*)(.*)z", &name));
        assert!(started.elapsed().as_secs() < 5, "{:?}", started.elapsed());
    }

    #[test]
    fn cache_survives_many_patterns() {
        for i in 0..200 {
            assert!(matches(&format!("file{i}$"), &format!("a file{i}")));
        }
        assert!(matches("file3$", "file3"));
    }
}
