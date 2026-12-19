//! Link resolution against the vault's files (§14). A link is resolved,
//! unresolved or ambiguous; nothing is enforced (no referential integrity).
//!
//! Rules (Obsidian-compatible, case-insensitive):
//! - wikilinks and property links: `[[Name]]` matches the vault path `Name`
//!   or `Name.md` (a file at the root), else that name in the linking note's
//!   own folder, else anywhere, as Obsidian does; `[[./Name]]` and
//!   `[[../Folder/Name]]` are relative to the note's folder;
//!   `[[Folder/Name]]` matches a path ending in
//!   `Folder/Name(.md)`; `[[]]`/`[[#heading]]` is the note itself;
//! - Markdown links: relative to the note's folder (or the vault root with a
//!   leading `/`); if that fails and the target has no `/`, by name.
//!
//! A link can only resolve to a path whose name, or name without `.md`, is
//! the link's key ([`link_key`], [`path_keys`]): adding or removing a path
//! changes only the links with one of its keys, so an index re-resolves
//! just those.

use std::collections::HashMap;

use crate::markdown::{Link, LinkKind};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolution {
    Resolved(String),
    Unresolved,
    Ambiguous(usize),
    External,
}

impl Resolution {
    pub fn status(&self) -> &'static str {
        match self {
            Resolution::Resolved(_) => "resolved",
            Resolution::Unresolved => "unresolved",
            Resolution::Ambiguous(_) => "ambiguous",
            Resolution::External => "external",
        }
    }
    pub fn path(&self) -> Option<&str> {
        match self {
            Resolution::Resolved(p) => Some(p),
            _ => None,
        }
    }
}

/// Lookup tables over every file path of the vault.
pub struct Resolver {
    /// Lowercased path → the paths with it (several only when they differ
    /// just in case; the last in sorted order is the one found).
    by_path: HashMap<String, Vec<String>>,
    by_name: HashMap<String, Vec<String>>,
}

fn name_of(p: &str) -> &str {
    p.rsplit('/').next().unwrap_or(p)
}

/// Join and normalize `a/b/../c` → `a/c`. None if it climbs out of the vault.
fn normalize(path: &str) -> Option<String> {
    let mut out: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                out.pop()?;
            }
            p => out.push(p),
        }
    }
    Some(out.join("/"))
}

/// The keys under which a link can find `path`: its name, and its name
/// without `.md`, lowercased.
pub fn path_keys(path: &str) -> Vec<String> {
    let name = name_of(path).to_lowercase();
    match name.strip_suffix(".md") {
        Some(stem) => vec![stem.to_string(), name.clone()],
        None => vec![name],
    }
}

/// The key a link looks paths up by: it can only resolve to a path with
/// this key among its [`path_keys`]. `None` for links that never resolve to
/// another file (external, or to the note itself).
pub fn link_key(source: &str, link: &Link) -> Option<String> {
    if link.external || link.target.is_empty() {
        return None;
    }
    let t = link.target.trim_start_matches('/').to_lowercase();
    if link.kind == LinkKind::Markdown || is_relative(&link.target) {
        let folder = source.rsplit_once('/').map_or("", |(f, _)| f);
        let joined = if link.target.starts_with('/') {
            link.target.to_lowercase()
        } else {
            format!("{folder}/{}", link.target).to_lowercase()
        };
        // Found by the normalized path; else, without a `/`, by the name
        // itself, which is the same name (a target `.` or `..` names no file).
        if let Some(n) = normalize(&joined) {
            return Some(name_of(&n).to_string());
        }
    }
    Some(name_of(&t).to_string())
}

/// A wikilink written relative to the note's folder: `./Name`, `../Name`.
pub fn is_relative(target: &str) -> bool {
    target.starts_with("./") || target.starts_with("../")
}

fn insert_sorted(v: &mut Vec<String>, p: &str) {
    if let Err(i) = v.binary_search_by(|x| x.as_str().cmp(p)) {
        v.insert(i, p.to_string());
    }
}

fn remove_from(map: &mut HashMap<String, Vec<String>>, key: &str, p: &str) {
    if let Some(v) = map.get_mut(key) {
        v.retain(|x| x != p);
        if v.is_empty() {
            map.remove(key);
        }
    }
}

impl Resolver {
    pub fn new<'a>(paths: impl IntoIterator<Item = &'a str>) -> Self {
        let mut r = Resolver {
            by_path: HashMap::new(),
            by_name: HashMap::new(),
        };
        for p in paths {
            r.by_path
                .entry(p.to_lowercase())
                .or_default()
                .push(p.to_string());
            for k in path_keys(p) {
                r.by_name.entry(k).or_default().push(p.to_string());
            }
        }
        for v in r.by_path.values_mut().chain(r.by_name.values_mut()) {
            v.sort();
            v.dedup();
        }
        r
    }

    /// Add a path to the tables (no effect if it is there).
    pub fn add(&mut self, p: &str) {
        insert_sorted(self.by_path.entry(p.to_lowercase()).or_default(), p);
        for k in path_keys(p) {
            insert_sorted(self.by_name.entry(k).or_default(), p);
        }
    }

    /// Remove a path from the tables (no effect if it is not there).
    pub fn remove(&mut self, p: &str) {
        remove_from(&mut self.by_path, &p.to_lowercase(), p);
        for k in path_keys(p) {
            remove_from(&mut self.by_name, &k, p);
        }
    }

    fn exact(&self, p: &str) -> Option<&String> {
        let p = p.to_lowercase();
        self.by_path
            .get(&p)
            .or_else(|| self.by_path.get(&format!("{p}.md")))
            .and_then(|v| v.last())
    }

    fn pick(found: Vec<String>) -> Resolution {
        match found.len() {
            0 => Resolution::Unresolved,
            1 => Resolution::Resolved(found.into_iter().next().unwrap()),
            n => Resolution::Ambiguous(n),
        }
    }

    fn by_name_or_suffix(&self, source: &str, target: &str) -> Resolution {
        let t = target.trim_start_matches('/').to_lowercase();
        // The vault path first (for a bare name, a file at the root), then a
        // bare name beside the linking note, as Obsidian does (checked: with
        // a root `Home.md`, `[[Home]]` anywhere opens it). The file beside
        // the note shares the name, so the link's key still finds it.
        if let Some(p) = self.exact(&t) {
            return Resolution::Resolved(p.clone());
        }
        if !t.contains('/')
            && let Some((folder, _)) = source.rsplit_once('/')
            && let Some(p) = self.exact(&format!("{folder}/{t}"))
        {
            return Resolution::Resolved(p.clone());
        }
        let name = name_of(&t);
        let Some(cands) = self.by_name.get(name) else {
            return Resolution::Unresolved;
        };
        if !t.contains('/') {
            return Self::pick(cands.clone());
        }
        // `Folder/Name`: a path ending with it.
        let found = cands
            .iter()
            .filter(|p| {
                let lp = p.to_lowercase();
                lp.ends_with(&format!("/{t}")) || lp.ends_with(&format!("/{t}.md"))
            })
            .cloned()
            .collect();
        Self::pick(found)
    }

    pub fn resolve(&self, source: &str, link: &Link) -> Resolution {
        if link.external {
            return Resolution::External;
        }
        if link.target.is_empty() {
            return Resolution::Resolved(source.to_string());
        }
        match link.kind {
            LinkKind::Wikilink | LinkKind::Property if is_relative(&link.target) => {
                let folder = source.rsplit_once('/').map_or("", |(f, _)| f);
                match normalize(&format!("{folder}/{}", link.target)).and_then(|n| self.exact(&n)) {
                    Some(p) => Resolution::Resolved(p.clone()),
                    None => Resolution::Unresolved,
                }
            }
            LinkKind::Wikilink | LinkKind::Property => self.by_name_or_suffix(source, &link.target),
            LinkKind::Markdown => {
                let folder = source.rsplit_once('/').map_or("", |(f, _)| f);
                let joined = if link.target.starts_with('/') {
                    link.target.clone()
                } else {
                    format!("{folder}/{}", link.target)
                };
                if let Some(p) = normalize(&joined).and_then(|n| self.exact(&n)) {
                    return Resolution::Resolved(p.clone());
                }
                if link.target.contains('/') {
                    Resolution::Unresolved
                } else {
                    self.by_name_or_suffix(source, &link.target)
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(kind: LinkKind, target: &str) -> Link {
        Link {
            line: 1,
            kind,
            embed: false,
            target: target.into(),
            subpath: None,
            display: None,
            external: false,
            span: 0..0,
        }
    }

    #[test]
    fn resolution_rules() {
        let r = Resolver::new([
            "A/Note.md",
            "B/Note.md",
            "B/Unique.md",
            "img/pic.png",
            "Sub/My File.md",
        ]);
        let w = |t| r.resolve("Sub/Here.md", &link(LinkKind::Wikilink, t));
        assert_eq!(w("Unique"), Resolution::Resolved("B/Unique.md".into()));
        assert_eq!(w("unique.md"), Resolution::Resolved("B/Unique.md".into()));
        assert_eq!(w("Note"), Resolution::Ambiguous(2));
        assert_eq!(w("A/Note"), Resolution::Resolved("A/Note.md".into()));
        assert_eq!(w("pic.png"), Resolution::Resolved("img/pic.png".into()));
        assert_eq!(w("Missing"), Resolution::Unresolved);
        assert_eq!(w(""), Resolution::Resolved("Sub/Here.md".into()));
        let m = |t| r.resolve("Sub/Here.md", &link(LinkKind::Markdown, t));
        assert_eq!(
            m("My File.md"),
            Resolution::Resolved("Sub/My File.md".into())
        );
        assert_eq!(
            m("../B/Unique.md"),
            Resolution::Resolved("B/Unique.md".into())
        );
        assert_eq!(
            m("/img/pic.png"),
            Resolution::Resolved("img/pic.png".into())
        );
        assert_eq!(m("Unique.md"), Resolution::Resolved("B/Unique.md".into()));
        assert_eq!(m("../../outside.md"), Resolution::Unresolved);
        // Several by that name: the one in the linking note's folder.
        let a = |t| r.resolve("A/Other.md", &link(LinkKind::Wikilink, t));
        assert_eq!(a("Note"), Resolution::Resolved("A/Note.md".into()));
        assert_eq!(a("note.md"), Resolution::Resolved("A/Note.md".into()));
        let b = |t| r.resolve("B/Other.md", &link(LinkKind::Property, t));
        assert_eq!(b("Note"), Resolution::Resolved("B/Note.md".into()));
        // Only the note's own folder, not a parent or child.
        let c = |t| r.resolve("A/Deep/Other.md", &link(LinkKind::Wikilink, t));
        assert_eq!(c("Note"), Resolution::Ambiguous(2));
        // The vault root comes first (checked in Obsidian), then the own
        // folder, then the rest; `./` and `../` are relative to the note.
        let r = Resolver::new([
            "Note.md",
            "A/Note.md",
            "B/Note.md",
            "A/note.MD",
            "A/Solo.md",
            "A/Only.md",
            "B/Only.md",
        ]);
        let at = |src, t| r.resolve(src, &link(LinkKind::Wikilink, t));
        assert_eq!(at("A/X.md", "Note"), Resolution::Resolved("Note.md".into()));
        assert_eq!(at("X.md", "Note"), Resolution::Resolved("Note.md".into()));
        assert_eq!(
            at("A/X.md", "Only"),
            Resolution::Resolved("A/Only.md".into())
        );
        assert_eq!(
            at("B/X.md", "only"),
            Resolution::Resolved("B/Only.md".into())
        );
        assert_eq!(at("C/X.md", "Only"), Resolution::Ambiguous(2));
        assert_eq!(
            at("A/X.md", "./Note"),
            Resolution::Resolved("A/note.MD".into())
        );
        assert_eq!(
            at("A/X.md", "../B/Note"),
            Resolution::Resolved("B/Note.md".into())
        );
        assert_eq!(
            at("A/X.md", "./Solo.md"),
            Resolution::Resolved("A/Solo.md".into())
        );
        assert_eq!(at("B/X.md", "./Solo"), Resolution::Unresolved);
        assert_eq!(at("A/X.md", "../../Note"), Resolution::Unresolved);
        assert_eq!(
            r.resolve("B/X.md", &link(LinkKind::Property, "./Note")),
            Resolution::Resolved("B/Note.md".into())
        );
        // A folder in the link is not looked up beside the note: the vault
        // path wins over one beside it (checked in Obsidian).
        assert_eq!(
            at("A/X.md", "B/Note"),
            Resolution::Resolved("B/Note.md".into())
        );
        let r = Resolver::new(["Sub/Name.md", "A/Sub/Name.md"]);
        let at = |src, t| r.resolve(src, &link(LinkKind::Wikilink, t));
        assert_eq!(
            at("A/X.md", "Sub/Name"),
            Resolution::Resolved("Sub/Name.md".into())
        );
    }

    /// Every link kind and shape against paths that collide by name, case
    /// and suffix: adding or removing a path gives the same tables as
    /// building them again, and changes only links with one of its keys.
    #[test]
    fn incremental_tables_and_keys() {
        let paths = [
            "A/Note.md",
            "B/Note.md",
            "B/note.md",
            "Note.md",
            "Note",
            "C/Note.md.md",
            "img/pic.png",
            "C/D/Other.md",
            "x.md",
            "x/y.md",
            "x/y/z.md",
        ];
        let targets = [
            "Note",
            "note.md",
            "A/Note",
            "/A/Note.md",
            "B/note",
            "Note.md",
            "pic.png",
            "C/pic.png",
            "../C/pic.png",
            "./Other",
            "D/Other",
            "Other",
            "z",
            "y/z",
            "x/y/z.md",
            "../x/y/z",
            ".",
            "..",
            "C/..",
            "Note.md.md",
            "./Note",
            "../Note.md",
            "./y/z",
            "../../x",
            "nothing",
        ];
        let sources = ["Note.md", "A/Note.md", "C/D/Other.md", "x/y/z.md", "Top.md"];
        let kinds = [LinkKind::Wikilink, LinkKind::Property, LinkKind::Markdown];
        let resolve_all = |r: &Resolver| -> Vec<Resolution> {
            let mut out = Vec::new();
            for s in sources {
                for k in kinds {
                    for t in targets {
                        out.push(r.resolve(s, &link(k, t)));
                    }
                }
            }
            out
        };
        let keys_all = || -> Vec<Option<String>> {
            let mut out = Vec::new();
            for s in sources {
                for k in kinds {
                    for t in targets {
                        out.push(link_key(s, &link(k, t)));
                    }
                }
            }
            out
        };
        let keys = keys_all();
        // Subsets of the paths (one in 7, so the test stays quick), each
        // with every path added or removed.
        for mask in (0u32..(1 << paths.len())).step_by(7) {
            let set: Vec<&str> = (0..paths.len())
                .filter(|i| mask & (1 << i) != 0)
                .map(|i| paths[i])
                .collect();
            let fresh = Resolver::new(set.iter().copied());
            let before = resolve_all(&fresh);
            for (i, p) in paths.iter().enumerate() {
                let mut inc = Resolver::new(set.iter().copied());
                let present = mask & (1 << i) != 0;
                if present {
                    inc.remove(p);
                } else {
                    inc.add(p);
                }
                let other: Vec<&str> = (0..paths.len())
                    .filter(|j| (mask ^ (1 << i)) & (1 << j) != 0)
                    .map(|j| paths[j])
                    .collect();
                let rebuilt = Resolver::new(other.iter().copied());
                let after = resolve_all(&inc);
                assert_eq!(after, resolve_all(&rebuilt), "{set:?} toggling {p}");
                let pk = path_keys(p);
                for (n, (b, a)) in before.iter().zip(&after).enumerate() {
                    if b != a {
                        assert!(
                            keys[n].as_ref().is_some_and(|k| pk.contains(k)),
                            "link #{n} changed ({b:?} -> {a:?}) toggling {p}, key {:?} not in {pk:?}",
                            keys[n]
                        );
                    }
                }
            }
        }
    }
}
