//! A vault as searchable sections: heading to heading, with line ranges.

use std::path::Path;

#[derive(Debug, Clone)]
pub struct Section {
    pub id: i64,
    pub path: String,
    pub heading: String,
    pub level: u8,
    /// 1-based, inclusive line range in the file (heading line included).
    pub line_start: usize,
    pub line_end: usize,
    pub body: String,
}

/// A whole note: ranking happens at this level; sections only locate hits.
#[derive(Debug, Clone)]
pub struct Document {
    pub id: i64,
    pub path: String,
    /// File name without `.md`.
    pub title: String,
    /// Frontmatter as JSON (for property filters).
    pub props: String,
    /// Text of the frontmatter's string values (summary, keywords, ...).
    pub props_text: String,
    /// Markdown body after the frontmatter.
    pub body: String,
    /// Line number of the body's first line.
    pub body_line: usize,
    pub lines: usize,
}

fn heading(line: &str) -> Option<(u8, &str)> {
    let t = line.trim_end_matches(['\r', '\n']);
    let hashes = t.bytes().take_while(|&b| b == b'#').count();
    if (1..=6).contains(&hashes) && (t.len() == hashes || t.as_bytes()[hashes] == b' ') {
        Some((
            hashes as u8,
            t[hashes..].trim().trim_end_matches('#').trim(),
        ))
    } else {
        None
    }
}

/// Split a Markdown document (after its frontmatter) into sections. ATX headings
/// inside fenced code blocks are ignored.
pub fn sections_of(path: &str, content: &str, first_id: i64) -> Vec<Section> {
    let body_start = vaultdb_frontmatter::split(content)
        .ok()
        .and_then(|s| s.close.map(|c| c.end))
        .unwrap_or(0);
    let skipped_lines = content[..body_start].matches('\n').count();
    let mut out: Vec<Section> = Vec::new();
    let mut cur = Section {
        id: 0,
        path: path.to_string(),
        heading: String::new(),
        level: 0,
        line_start: skipped_lines + 1,
        line_end: skipped_lines,
        body: String::new(),
    };
    let mut fence: Option<&str> = None;
    for (i, line) in content[body_start..].lines().enumerate() {
        let lineno = skipped_lines + i + 1;
        let t = line.trim_start();
        if let Some(f) = fence {
            if t.starts_with(f) {
                fence = None;
            }
        } else if t.starts_with("```") || t.starts_with("~~~") {
            fence = Some(&t[..3]);
        } else if let Some((level, text)) = heading(line) {
            out.push(std::mem::replace(
                &mut cur,
                Section {
                    id: 0,
                    path: path.to_string(),
                    heading: text.to_string(),
                    level,
                    line_start: lineno,
                    line_end: lineno,
                    body: String::new(),
                },
            ));
            continue;
        }
        cur.body.push_str(line);
        cur.body.push('\n');
        cur.line_end = lineno;
    }
    out.push(cur);
    out.retain(|s| !s.heading.is_empty() || !s.body.trim().is_empty());
    for (i, s) in out.iter_mut().enumerate() {
        s.id = first_id + i as i64;
    }
    out
}

/// Read all Markdown under `root`, skipping system folders and any folder whose
/// vault-relative path starts with one of `exclude`. With `replicate` > 1 the vault
/// is repeated under `copyN/` prefixes, to measure scale with real text.
pub fn read_vault(
    root: &Path,
    exclude: &[String],
    replicate: usize,
) -> std::io::Result<(Vec<Section>, Vec<Document>)> {
    const SKIP: &[&str] = &[
        ".obsidian",
        ".trash",
        ".git",
        "node_modules",
        ".venv",
        "target",
        ".vaultdb",
    ];
    let mut files = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for e in std::fs::read_dir(&dir)?.flatten() {
            let p = e.path();
            let rel = p
                .strip_prefix(root)
                .unwrap_or(&p)
                .to_string_lossy()
                .replace('\\', "/");
            if e.file_type()?.is_dir() {
                if !SKIP.contains(&e.file_name().to_string_lossy().as_ref())
                    && !exclude.iter().any(|x| rel.starts_with(x))
                {
                    stack.push(p);
                }
            } else if p.extension().is_some_and(|x| x == "md")
                && let Ok(c) = std::fs::read_to_string(&p)
            {
                files.push((rel, c));
            }
        }
    }
    files.sort();
    let mut sections = Vec::new();
    let mut docs = Vec::new();
    for copy in 0..replicate.max(1) {
        for (rel, content) in &files {
            let path = if copy == 0 {
                rel.clone()
            } else {
                format!("copy{copy}/{rel}")
            };
            let next = sections.len() as i64 + 1;
            sections.extend(sections_of(&path, content, next));
            docs.push(document(docs.len() as i64 + 1, path, content));
        }
    }
    Ok((sections, docs))
}

pub fn document(id: i64, path: String, content: &str) -> Document {
    use serde_json::{Map, Value as J};
    use vaultdb_frontmatter::{Kind, Node};
    fn j(n: &Node, text: &mut String) -> J {
        match &n.kind {
            Kind::Scalar(s) => {
                // Only words are worth indexing: skip numbers, dates, booleans.
                if s.value.chars().any(char::is_alphabetic) {
                    text.push_str(&s.value);
                    text.push('\n');
                }
                J::String(s.value.clone())
            }
            Kind::Seq { items, .. } => J::Array(items.iter().map(|i| j(i, text)).collect()),
            Kind::Map { entries, .. } => J::Object(
                entries
                    .iter()
                    .map(|e| (e.key.clone(), j(&e.value, text)))
                    .collect(),
            ),
            Kind::Alias(_) => J::Null,
        }
    }
    let mut m = Map::new();
    let mut props_text = String::new();
    let parsed = vaultdb_frontmatter::parse(content).ok();
    if let Some(fm) = parsed.as_ref().and_then(|p| p.frontmatter.as_ref()) {
        for e in &fm.entries {
            m.insert(e.key.clone(), j(&e.value, &mut props_text));
        }
    }
    let body_start = parsed
        .and_then(|p| p.split.close.map(|c| c.end))
        .unwrap_or(0);
    let title = path
        .rsplit('/')
        .next()
        .unwrap_or(&path)
        .trim_end_matches(".md")
        .to_string();
    Document {
        id,
        title,
        props: J::Object(m).to_string(),
        props_text,
        body: content[body_start..].to_string(),
        body_line: content[..body_start].matches('\n').count() + 1,
        lines: content.lines().count(),
        path,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_sections_with_lines() {
        let doc =
            "---\na: 1\n---\nintro\n# One\ntext\n```\n# not a heading\n```\n## Two ##\nmore\n";
        let s = sections_of("x.md", doc, 1);
        let got: Vec<(String, usize, usize)> = s
            .iter()
            .map(|s| (s.heading.clone(), s.line_start, s.line_end))
            .collect();
        assert_eq!(
            got,
            vec![
                ("".into(), 4, 4),
                ("One".into(), 5, 9),
                ("Two".into(), 10, 11)
            ]
        );
        assert!(s[1].body.contains("# not a heading"));
    }
}
