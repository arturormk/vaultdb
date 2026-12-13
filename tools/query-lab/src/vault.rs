//! Reading a vault into rows, and generating synthetic inventory vaults.

use serde_json::{Map, Value as Json};
use std::path::Path;
use std::time::UNIX_EPOCH;
use vaultdb_frontmatter::{Kind, Node, Style, Typed, parse};

/// One row of the `properties` relation: a top-level property (`idx` = None) or
/// one item of a list property (`idx` = position).
#[derive(Debug, Clone)]
pub struct PropRow {
    pub key: String,
    pub idx: Option<i64>,
    pub value: Option<String>,
    pub kind: &'static str,
}

/// One row of the `documents` relation.
#[derive(Debug, Clone)]
pub struct Doc {
    pub path: String,
    pub folder: String,
    pub basename: String,
    pub size: i64,
    pub mtime: i64,
    /// `ok`, `none` (no frontmatter) or `error` (unparseable).
    pub fm_status: &'static str,
    /// Properties as a JSON object. Every scalar is a string (late typing);
    /// YAML nulls are JSON null.
    pub props: Json,
    pub rows: Vec<PropRow>,
}

fn to_json(n: &Node) -> Json {
    match &n.kind {
        Kind::Scalar(s) => {
            if s.style == Style::Plain && s.tag.is_none() && n.typed() == Typed::Null {
                Json::Null
            } else {
                Json::String(s.value.clone())
            }
        }
        Kind::Seq { items, .. } => Json::Array(items.iter().map(to_json).collect()),
        Kind::Map { entries, .. } => {
            let mut m = Map::new();
            for e in entries {
                m.insert(e.key.clone(), to_json(&e.value));
            }
            Json::Object(m)
        }
        // Aliases are rare in vaults; a later version could resolve them.
        Kind::Alias(_) => Json::Null,
    }
}

fn kind_of(j: &Json) -> &'static str {
    match j {
        Json::Null => "null",
        Json::Array(_) => "list",
        Json::Object(_) => "map",
        _ => "text",
    }
}

fn text_of(j: &Json) -> Option<String> {
    match j {
        Json::Null => None,
        Json::String(s) => Some(s.clone()),
        other => Some(other.to_string()),
    }
}

/// Build a document row from a vault-relative path and its content.
pub fn doc_from(rel: &str, content: &str, size: i64, mtime: i64) -> Doc {
    let (folder, file) = rel.rsplit_once('/').unwrap_or(("", rel));
    let basename = file.strip_suffix(".md").unwrap_or(file).to_string();
    let (fm_status, props) = match parse(content) {
        Ok(p) => match p.frontmatter {
            Some(fm) => {
                let mut m = Map::new();
                for e in &fm.entries {
                    m.insert(e.key.clone(), to_json(&e.value));
                }
                ("ok", Json::Object(m))
            }
            None => ("none", Json::Object(Map::new())),
        },
        Err(_) => ("error", Json::Object(Map::new())),
    };
    let mut rows = Vec::new();
    if let Json::Object(m) = &props {
        for (k, v) in m {
            rows.push(PropRow {
                key: k.clone(),
                idx: None,
                value: text_of(v),
                kind: kind_of(v),
            });
            if let Json::Array(items) = v {
                for (i, it) in items.iter().enumerate() {
                    rows.push(PropRow {
                        key: k.clone(),
                        idx: Some(i as i64),
                        value: text_of(it),
                        kind: kind_of(it),
                    });
                }
            }
        }
    }
    Doc {
        path: rel.to_string(),
        folder: folder.to_string(),
        basename,
        size,
        mtime,
        fm_status,
        props,
        rows,
    }
}

/// Read every Markdown document under `root` (skipping tool and system folders).
pub fn read_vault(root: &Path) -> std::io::Result<Vec<Doc>> {
    const SKIP: &[&str] = &[
        ".obsidian",
        ".trash",
        ".git",
        "node_modules",
        ".venv",
        "target",
        ".vaultdb",
    ];
    let mut docs = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for e in std::fs::read_dir(&dir)?.flatten() {
            let p = e.path();
            let ft = e.file_type()?;
            if ft.is_dir() {
                if !SKIP.contains(&e.file_name().to_string_lossy().as_ref()) {
                    stack.push(p);
                }
            } else if ft.is_file() && p.extension().is_some_and(|x| x == "md") {
                let Ok(content) = std::fs::read_to_string(&p) else {
                    continue;
                };
                let md = e.metadata()?;
                let mtime = md
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_secs() as i64);
                let rel = p
                    .strip_prefix(root)
                    .unwrap_or(&p)
                    .to_string_lossy()
                    .replace('\\', "/");
                docs.push(doc_from(&rel, &content, md.len() as i64, mtime));
            }
        }
    }
    docs.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(docs)
}

// ---------------------------------------------------------------------------
// Synthetic Wherzdat-like inventory, with the messiness of hand-written data.

pub struct Rng(pub u64);

impl Rng {
    #[allow(clippy::should_implement_trait)] // a seeded RNG, not an iterator
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    pub fn pick<'a, T>(&mut self, v: &'a [T]) -> &'a T {
        &v[self.below(v.len())]
    }
    pub fn chance(&mut self, pct: usize) -> bool {
        self.below(100) < pct
    }
}

const CATEGORIES: &[&str] = &[
    "adapters",
    "cables",
    "resistors",
    "tools",
    "boards",
    "sensors",
    "fasteners",
];
const NOUNS: &[&str] = &[
    "adapter",
    "cable",
    "resistor",
    "screwdriver",
    "board",
    "sensor",
    "screw",
    "hub",
    "probe",
];
const ADJ: &[&str] = &[
    "USB-C",
    "HDMI",
    "precision",
    "spare",
    "red",
    "long",
    "mini",
    "ESP32",
    "Raspberry Pi",
];
const TAGS: &[&str] = &[
    "usb-c", "hdmi", "video", "power", "lab", "portable", "spare", "fragile", "smd",
];
const WORDS: &[&str] = &[
    "supports",
    "connector",
    "damaged",
    "slightly",
    "works",
    "fine",
    "bought",
    "for",
    "the",
    "lab",
    "bench",
    "spare",
    "unit",
    "voltage",
    "maximum",
    "cable",
    "length",
    "metre",
    "replaced",
    "warranty",
    "Raspberry",
    "Pi",
    "drawer",
];

fn q(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Generate `n` inventory items plus location notes, as (relative path, content).
pub fn generate(n: usize, seed: u64) -> Vec<(String, String)> {
    let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let locations: Vec<String> = (0..(n / 20).max(5))
        .map(|i| format!("Drawer {}{:02}", (b'A' + (i % 8) as u8) as char, i / 8))
        .collect();
    let mut out = Vec::new();
    for (i, loc) in locations.iter().enumerate() {
        let room = ["Lab", "Garage", "Office", "Basement"][i % 4];
        out.push((
            format!("Locations/{loc}.md"),
            format!("---\ntype: location\nroom: {room}\n---\n# {loc}\n"),
        ));
    }
    for i in 0..n {
        let cat = *r.pick(CATEGORIES);
        let name = format!("{} {} {i}", r.pick(ADJ), r.pick(NOUNS));
        let mut fm = String::new();
        match r.below(100) {
            0..=89 => fm.push_str("type: inventory-item\n"),
            90..=94 => fm.push_str("type: Inventory-Item\n"),
            _ => {}
        }
        fm.push_str(&format!("name: {}\n", q(&name)));
        if r.chance(92) {
            fm.push_str(&format!("category: {cat}\n"));
        }
        match r.below(100) {
            0..=79 => fm.push_str(&format!("location: \"[[{}]]\"\n", r.pick(&locations))),
            80..=84 => fm.push_str("location:\n"),
            85..=94 => {}
            _ => fm.push_str("location: Garage shelf\n"),
        }
        match r.below(100) {
            0..=69 => fm.push_str(&format!("quantity: {}\n", 1 + r.below(20))),
            70..=79 => fm.push_str(&format!("quantity: \"{}\"\n", 1 + r.below(20))),
            80..=84 => fm.push_str("quantity: two\n"),
            85..=89 => fm.push_str("quantity: ~3\n"),
            _ => {}
        }
        if cat == "resistors" {
            let v = *r.pick(&[
                "4k7",
                "470R",
                "1 kΩ",
                "1000 ohms",
                "2M2",
                "10k",
                "220",
                "100",
                "4R7",
                "abc",
                "1,5k",
            ]);
            fm.push_str(&format!("resistance: {}\n", q(v)));
        }
        match r.below(10) {
            0..=4 => fm.push_str(&format!(
                "purchased: 20{:02}-{:02}-{:02}\n",
                15 + r.below(11),
                1 + r.below(12),
                1 + r.below(28)
            )),
            5 => fm.push_str(&format!(
                "purchased: 20{:02}/{:02}/{:02}\n",
                15 + r.below(11),
                1 + r.below(12),
                1 + r.below(28)
            )),
            6 => fm.push_str(&format!(
                "purchased: \"{:02}.{:02}.20{:02}\"\n",
                1 + r.below(28),
                1 + r.below(12),
                15 + r.below(11)
            )),
            7 => fm.push_str("purchased: March 2024\n"),
            _ => {}
        }
        match r.below(10) {
            0..=5 => {
                fm.push_str("tags:\n");
                for _ in 0..1 + r.below(4) {
                    fm.push_str(&format!("  - {}\n", r.pick(TAGS)));
                }
            }
            6 => fm.push_str(&format!("tags: {}\n", r.pick(TAGS))),
            7 => fm.push_str("tags: []\n"),
            _ => {}
        }
        if r.chance(30) {
            fm.push_str(&format!(
                "dimensions:\n  w: {}\n  h: {}\n  unit: mm\n",
                5 + r.below(200),
                5 + r.below(100)
            ));
        }
        let mut body = format!("# {name}\n\n");
        for _ in 0..2 + r.below(4) {
            let words: Vec<&str> = (0..8 + r.below(30)).map(|_| *r.pick(WORDS)).collect();
            body.push_str(&words.join(" "));
            body.push_str(".\n\n");
        }
        out.push((
            format!("Inventory/{}/{name}.md", cat),
            format!("---\n{fm}---\n{body}"),
        ));
    }
    out
}
