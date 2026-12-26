//! Free names for files arriving in a folder: `a.txt`, `a (2).txt`, `a (3).txt`…

/// `name` if the folder does not have it yet, else the first free `stem (n).ext`
/// (n ≥ 2). Names without an extension and dotfiles get the suffix at the end:
/// `a` → `a (2)`, `.env` → `.env (2)`.
pub fn unique_name(dir_has: &dyn Fn(&str) -> bool, name: &str) -> String {
    if !dir_has(name) {
        return name.to_string();
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    (2u64..)
        .map(|n| format!("{stem} ({n}){ext}"))
        .find(|candidate| !dir_has(candidate))
        .expect("an unused name exists")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn has(names: &[&str]) -> impl Fn(&str) -> bool {
        let set: HashSet<String> = names.iter().map(|s| s.to_string()).collect();
        move |n: &str| set.contains(n)
    }

    #[test]
    fn unique_name_sequence() {
        assert_eq!(unique_name(&has(&[]), "a.txt"), "a.txt");
        assert_eq!(unique_name(&has(&["a.txt"]), "a.txt"), "a (2).txt");
        assert_eq!(unique_name(&has(&["a.txt", "a (2).txt"]), "a.txt"), "a (3).txt");
    }

    #[test]
    fn no_extension_and_dotfiles() {
        assert_eq!(unique_name(&has(&["a"]), "a"), "a (2)");
        assert_eq!(unique_name(&has(&[".env"]), ".env"), ".env (2)");
        assert_eq!(unique_name(&has(&[".env", ".env (2)"]), ".env"), ".env (3)");
        assert_eq!(unique_name(&has(&["x.tar.gz"]), "x.tar.gz"), "x.tar (2).gz");
    }
}
