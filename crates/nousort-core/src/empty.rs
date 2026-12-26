//! Empty folders: which ones may be offered for removal. A folder counts as
//! empty when it holds nothing at all, or only such folders. Anything that
//! cannot be listed, any link and any file (hidden ones too) makes it not empty.

use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::filter::is_excluded_dir;

/// Deeper trees are left alone.
const MAX_DEPTH: usize = 64;

/// One thing in a folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub name: String,
    pub kind: NodeKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeKind {
    /// An ordinary folder.
    Dir,
    /// A hidden or system folder: never entered, never offered.
    SpecialDir,
    /// A file, or a link of any kind.
    Other,
}

/// Lists folders.
pub trait Tree {
    /// `None` = it could not be listed completely.
    fn list(&self, dir: &Path) -> Option<Vec<Node>>;
}

/// Folders that are never offered: these, everything around them, and with
/// `tree` set everything in them too.
#[derive(Debug, Clone, Default)]
pub struct Protect {
    items: Vec<(Vec<String>, bool)>,
    markers: Vec<String>,
}

fn parts(p: &Path) -> Vec<String> {
    let t = p.to_string_lossy().to_lowercase();
    let t = t.strip_prefix(r"\\?\").unwrap_or(&t);
    t.split(['\\', '/']).filter(|c| !c.is_empty()).map(str::to_string).collect()
}

impl Protect {
    /// `markers`: the settings' project markers; a folder in a project is
    /// never offered, whatever the project setting says.
    pub fn new(markers: &[String]) -> Protect {
        Protect { items: Vec::new(), markers: markers.to_vec() }
    }

    /// Never offer `path` itself or a folder holding it.
    pub fn folder(&mut self, path: &Path) {
        self.items.push((parts(path), false));
    }

    /// Never offer `path`, a folder holding it, or anything in it.
    pub fn tree(&mut self, path: &Path) {
        self.items.push((parts(path), true));
    }

    pub fn covers(&self, dir: &Path) -> bool {
        let d = parts(dir);
        // A drive root (`c:`), or the top of a share.
        d.len() < 2 || self.items.iter().any(|(p, tree)| p.starts_with(&d) || (*tree && d.starts_with(p)))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EmptyFolder {
    pub path: PathBuf,
    /// Empty folders in it (they go with it).
    pub inside: usize,
}

struct Finder<'a> {
    tree: &'a dyn Tree,
    protect: &'a Protect,
    stop: &'a dyn Fn() -> bool,
    out: Vec<EmptyFolder>,
}

fn is_special(name: &str) -> bool {
    name.starts_with('.') || is_excluded_dir(name)
}

impl Finder<'_> {
    /// `Some(n)` = empty, with `n` empty folders in it; otherwise the empty
    /// folders below are in `out`.
    fn walk(&mut self, dir: &Path, depth: usize) -> Option<usize> {
        if depth > MAX_DEPTH || (self.stop)() {
            return None;
        }
        let nodes = self.tree.list(dir)?;
        let names: Vec<String> = nodes.iter().map(|n| n.name.clone()).collect();
        if crate::filter::is_project_dir(&names, &self.protect.markers) {
            return None;
        }
        let first = self.out.len();
        let mut empty = Some(0);
        for n in &nodes {
            if n.kind != NodeKind::Dir || is_special(&n.name) {
                empty = None;
                continue;
            }
            let path = dir.join(&n.name);
            match self.walk(&path, depth + 1).filter(|_| !self.protect.covers(&path)) {
                Some(inside) => {
                    empty = empty.map(|e| e + inside + 1);
                    self.out.push(EmptyFolder { path, inside });
                }
                None => empty = None,
            }
        }
        if empty.is_some() && depth > 0 && !self.protect.covers(dir) {
            // The caller offers `dir` instead of the folders in it.
            self.out.truncate(first);
        }
        empty
    }
}

/// The empty folders below `root` that may be removed, outermost only. `root`
/// itself is never one. `stop` ends the search early.
pub fn find(tree: &dyn Tree, root: &Path, protect: &Protect, stop: &dyn Fn() -> bool) -> Vec<EmptyFolder> {
    let mut f = Finder { tree, protect, stop, out: Vec::new() };
    f.walk(root, 0);
    f.out
}

/// Checked again right before `dir` is removed: still nothing in it, and
/// neither it nor a folder around it is special or part of a project.
pub fn may_remove(tree: &dyn Tree, dir: &Path, protect: &Protect) -> bool {
    if protect.covers(dir) {
        return false;
    }
    let around_ok = dir.ancestors().skip(1).filter(|a| parts(a).len() > 1).all(|a| {
        let name = parts(a).pop().unwrap_or_default();
        let nodes = tree.list(a);
        !is_special(&name)
            && nodes.is_some_and(|n| {
                !crate::filter::is_project_dir(&n.into_iter().map(|n| n.name).collect::<Vec<_>>(), &protect.markers)
            })
    });
    let name = parts(dir).pop().unwrap_or_default();
    let mut f = Finder { tree, protect, stop: &|| false, out: Vec::new() };
    around_ok && !is_special(&name) && f.walk(dir, 1).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// Folders by path; `!` in front of a path = cannot be listed.
    struct Fake(BTreeMap<PathBuf, Option<Vec<Node>>>);

    /// `a/` = folder, `~a/` = hidden folder, `a` = file.
    fn fake(paths: &[&str]) -> Fake {
        let mut m: BTreeMap<PathBuf, Option<Vec<Node>>> = BTreeMap::new();
        for p in paths {
            if let Some(p) = p.strip_prefix('!') {
                m.insert(p.into(), None);
                continue;
            }
            let (text, kind) = match (p.strip_suffix('/'), p.contains('~')) {
                (Some(d), false) => (d.to_string(), NodeKind::Dir),
                (Some(d), true) => (d.replace('~', ""), NodeKind::SpecialDir),
                (None, _) => (p.to_string(), NodeKind::Other),
            };
            let (dir, name) = text.rsplit_once('/').unwrap();
            if kind != NodeKind::Other {
                m.entry(text.clone().into()).or_insert_with(|| Some(Vec::new()));
            }
            if let Some(v) = m.entry(dir.into()).or_insert_with(|| Some(Vec::new())) {
                v.push(Node { name: name.into(), kind });
            }
        }
        Fake(m)
    }

    impl Tree for Fake {
        fn list(&self, dir: &Path) -> Option<Vec<Node>> {
            self.0.get(dir).cloned().flatten()
        }
    }

    /// With `/` between the names on every system, as in [`fake`].
    fn found(t: &Fake, p: &Protect) -> Vec<(String, usize)> {
        find(t, Path::new("/d/w"), p, &|| false).into_iter().map(|e| (e.path.to_string_lossy().replace('\\', "/"), e.inside)).collect()
    }

    fn markers() -> Protect {
        Protect::new(&[".git".to_string(), "*.sln".to_string()])
    }

    #[test]
    fn protected_trees_cover_their_files() {
        let mut p = markers();
        p.tree(Path::new(r"C:\Windows"));
        p.folder(Path::new(r"C:\Users\a\Downloads"));
        assert!(p.covers(Path::new(r"\\?\c:\windows\system32\big.dll")));
        assert!(!p.covers(Path::new(r"C:\Users\a\Downloads\big.iso")));
        assert!(!p.covers(Path::new(r"C:\WindowsOld\big.iso")));
    }

    #[test]
    fn outermost_empty_folders_only() {
        let t = fake(&["/d/w/a/", "/d/w/b/", "/d/w/b/c/", "/d/w/b/c/e/", "/d/w/f/", "/d/w/f/x.txt", "/d/w/f/g/"]);
        assert_eq!(found(&t, &markers()), [("/d/w/a".into(), 0), ("/d/w/b".into(), 2), ("/d/w/f/g".into(), 0)]);
        // The searched folder itself is never offered.
        assert_eq!(found(&fake(&["/d/w/"]), &markers()), []);
    }

    #[test]
    fn anything_unusual_is_not_empty() {
        let t = fake(&[
            "/d/w/file/", "/d/w/file/desktop.ini",
            "/d/w/hidden/", "/d/w/hidden/~h/",
            "/d/w/locked/", "!/d/w/locked",
            "/d/w/dot/", "/d/w/dot/.cache/",
            "/d/w/~sys/",
            "/d/w/AppData/",
            "/d/w/.git2/",
        ]);
        assert_eq!(found(&t, &markers()), []);
    }

    #[test]
    fn projects_are_left_alone() {
        let t = fake(&["/d/w/p/", "/d/w/p/.git/", "/d/w/p/out/", "/d/w/q/", "/d/w/q/App.SLN", "/d/w/q/bin/"]);
        assert_eq!(found(&t, &markers()), []);
        let p = markers();
        assert!(!may_remove(&t, Path::new("/d/w/p/out"), &p) && !may_remove(&t, Path::new("/d/w/q/bin"), &p));
    }

    #[test]
    fn protected_folders_and_what_holds_them() {
        let t = fake(&["/d/w/dest/", "/d/w/dest/new/", "/d/w/a/", "/d/w/a/kept/", "/d/w/a/other/", "/d/w/sys/", "/d/w/sys/x/"]);
        let mut p = markers();
        p.folder(Path::new("/d/w/DEST"));
        p.folder(Path::new("/d/w/a/kept"));
        p.tree(Path::new("/d/w/sys"));
        assert_eq!(found(&t, &p), [("/d/w/dest/new".into(), 0), ("/d/w/a/other".into(), 0)]);
        for path in ["/d/w/dest", "/d/w/a", "/d/w", "/d", "/d/w/sys/x"] {
            assert!(p.covers(Path::new(path)) && !may_remove(&t, Path::new(path), &p), "{path}");
        }
        assert!(may_remove(&t, Path::new("/d/w/dest/new"), &p));
        assert!(p.covers(Path::new(r"C:\")) && p.covers(Path::new(r"\\?\C:\")));
    }

    #[test]
    fn checked_again_before_removal() {
        let p = markers();
        let t = fake(&["/d/w/a/", "/d/w/a/b/"]);
        assert!(may_remove(&t, Path::new("/d/w/a"), &p));
        let t = fake(&["/d/w/a/", "/d/w/a/b/", "/d/w/a/b/new.txt"]);
        assert!(!may_remove(&t, Path::new("/d/w/a"), &p), "something arrived");
        assert!(!may_remove(&t, Path::new("/d/w/gone"), &p));
        let t = fake(&["/d/w/.x/", "/d/w/.x/a/"]);
        assert!(!may_remove(&t, Path::new("/d/w/.x/a"), &p) && !may_remove(&t, Path::new("/d/w/.x"), &p));
    }

    #[test]
    fn can_be_stopped() {
        let t = fake(&["/d/w/a/"]);
        assert_eq!(find(&t, Path::new("/d/w"), &markers(), &|| true), []);
    }
}
