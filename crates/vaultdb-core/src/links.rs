//! Link resolution against the vault's files (§14). A link is resolved,
//! unresolved or ambiguous; nothing is enforced (no referential integrity).
//!
//! Rules (Obsidian-compatible, case-insensitive):
//! - wikilinks and property links: `[[Name]]` matches a file named `Name` or
//!   `Name.md` anywhere; `[[Folder/Name]]` matches a path ending in
//!   `Folder/Name(.md)`; `[[]]`/`[[#heading]]` is the note itself;
//! - Markdown links: relative to the note's folder (or the vault root with a
//!   leading `/`); if that fails and the target has no `/`, by name.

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
    by_path: HashMap<String, String>,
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

impl Resolver {
    pub fn new<'a>(paths: impl IntoIterator<Item = &'a str>) -> Self {
        let mut by_path = HashMap::new();
        let mut by_name: HashMap<String, Vec<String>> = HashMap::new();
        for p in paths {
            by_path.insert(p.to_lowercase(), p.to_string());
            let name = name_of(p).to_lowercase();
            if let Some(stem) = name.strip_suffix(".md") {
                by_name
                    .entry(stem.to_string())
                    .or_default()
                    .push(p.to_string());
            }
            by_name.entry(name).or_default().push(p.to_string());
        }
        for v in by_name.values_mut() {
            v.sort();
            v.dedup();
        }
        Resolver { by_path, by_name }
    }

    fn exact(&self, p: &str) -> Option<&String> {
        let p = p.to_lowercase();
        self.by_path
            .get(&p)
            .or_else(|| self.by_path.get(&format!("{p}.md")))
    }

    fn pick(found: Vec<String>) -> Resolution {
        match found.len() {
            0 => Resolution::Unresolved,
            1 => Resolution::Resolved(found.into_iter().next().unwrap()),
            n => Resolution::Ambiguous(n),
        }
    }

    fn by_name_or_suffix(&self, target: &str) -> Resolution {
        let t = target.trim_start_matches('/').to_lowercase();
        if let Some(p) = self.exact(&t) {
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
            LinkKind::Wikilink | LinkKind::Property => self.by_name_or_suffix(&link.target),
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
                    self.by_name_or_suffix(&link.target)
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
    }
}
