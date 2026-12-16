//! The operations VaultDB serves, with their argument and result types. MCP
//! tools and the JSON API (`POST /api/<operation>`) both call these, so the two
//! interfaces cannot drift apart (C19).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json};
use vaultdb_engine::{
    Attached, BodyEdit, ConflictCopy, Deleted, Embed, Error, FileRef, GrepOptions, Holds, Match,
    MoveOptions, Moved, Op, Params, Replaced, ScaledImage, Step, Target, Vault, Written,
    yaml_value,
};

/// Why an operation failed, for the transport to map (HTTP status, MCP error).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    BadRequest,
    NotFound,
    Conflict,
    Busy,
    Internal,
}

#[derive(Debug, Clone, Serialize)]
pub struct Failure {
    pub kind: Kind,
    pub message: String,
}

pub type Res<T> = Result<T, Failure>;

/// A conflict copy a call made, as clients see it.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct ConflictCopyOut {
    /// Vault-relative path of the copy (`Name.conflict.<UTC>.md`).
    pub path: String,
    /// `yours`: what this call tried to write, kept because it could not be.
    /// `other`: another program's version, kept so it is not lost.
    pub content: &'static str,
}

pub fn conflict_copies_out(copies: Vec<ConflictCopy>) -> Vec<ConflictCopyOut> {
    copies
        .into_iter()
        .map(|c| ConflictCopyOut {
            path: c.path,
            content: match c.holds {
                Holds::Yours => "yours",
                Holds::Other => "other",
            },
        })
        .collect()
}

/// A failure as the JSON API sends it: `{"error": {kind, message}}`, with
/// `conflict_copies` when the failed call kept versions aside.
pub fn error_json(f: &Failure, copies: Vec<ConflictCopy>) -> Json {
    let mut e = serde_json::to_value(f).unwrap_or_default();
    if !copies.is_empty()
        && let Some(m) = e.as_object_mut()
    {
        m.insert(
            "conflict_copies".into(),
            serde_json::to_value(conflict_copies_out(copies)).unwrap_or_default(),
        );
    }
    serde_json::json!({ "error": e })
}

/// The conflict copies a failed call made, as a sentence for its message.
pub fn conflict_copies_text(copies: &[ConflictCopy]) -> Option<String> {
    if copies.is_empty() {
        return None;
    }
    let list: Vec<String> = copies
        .iter()
        .map(|c| match c.holds {
            Holds::Yours => format!("{:?} (your content)", c.path),
            Holds::Other => format!("{:?} (another program's version)", c.path),
        })
        .collect();
    Some(format!(
        "Versions kept as conflict copies: {}. Tell the user.",
        list.join(", ")
    ))
}

fn bad(message: impl Into<String>) -> Failure {
    Failure {
        kind: Kind::BadRequest,
        message: message.into(),
    }
}

fn kind_of(e: &Error) -> Kind {
    match e {
        Error::Step { source, .. } => kind_of(source),
        Error::InvalidPath(_)
        | Error::OutsideVault(_)
        | Error::Protected(_)
        | Error::NotText(_)
        | Error::NotAnImage { .. }
        | Error::BadPattern(_)
        | Error::Edit { .. }
        | Error::AlreadyExists(_) => Kind::BadRequest,
        Error::NotFound(_) => Kind::NotFound,
        Error::LinksNotUpdated { .. } | Error::Refused(_) => Kind::BadRequest,
        Error::Conflict { .. } | Error::Changed { .. } | Error::Interrupted(_) => Kind::Conflict,
        Error::Busy(_) => Kind::Busy,
        Error::Index(vaultdb_index::Error::Query(_) | vaultdb_index::Error::Search(_)) => {
            Kind::BadRequest
        }
        Error::Io { .. } | Error::Index(_) => Kind::Internal,
    }
}

impl From<Error> for Failure {
    fn from(e: Error) -> Self {
        let kind = kind_of(&e);
        let mut message = e.to_string();
        let inner = match &e {
            Error::Step { source, .. } => source.as_ref(),
            e => e,
        };
        if matches!(inner, Error::Conflict { .. }) {
            message.push_str(
                ". Read the note again, check what changed, and retry with its current revision.",
            );
        }
        Failure { kind, message }
    }
}

fn limit(l: Option<i64>, default: i64) -> usize {
    l.unwrap_or(default).clamp(1, 1000) as usize
}

// ---------------------------------------------------------------- vault_info

#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct InfoArgs {}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Count {
    pub name: String,
    pub notes: i64,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Property {
    pub key: String,
    /// Notes that have it.
    pub notes: i64,
    /// Kinds seen: text, list, map, null.
    pub kinds: Vec<String>,
    /// Most common values.
    pub examples: Vec<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct InfoOut {
    pub notes: i64,
    pub files: i64,
    /// Folders with the most notes ("" is the vault root).
    pub folders: Vec<Count>,
    /// Frontmatter properties, most used first.
    pub properties: Vec<Property>,
    /// Properties left out of the list (it is capped at 150).
    pub more_properties: i64,
    pub tags: Vec<Count>,
    pub unresolved_links: i64,
    /// `Name.conflict.<time>.md` copies waiting for someone to look at them.
    pub conflict_copies: i64,
}

pub fn info(v: &mut Vault, _: InfoArgs) -> Res<InfoOut> {
    let o = v.overview(150)?;
    let i = v.info()?;
    let counts = |x: Vec<(String, i64)>| {
        x.into_iter()
            .map(|(name, notes)| Count { name, notes })
            .collect()
    };
    Ok(InfoOut {
        notes: o.documents,
        files: o.files,
        folders: counts(o.folders),
        properties: o
            .properties
            .into_iter()
            .map(|p| Property {
                key: p.key,
                notes: p.notes,
                kinds: p.kinds,
                examples: p.examples,
            })
            .collect(),
        more_properties: o.more_properties,
        tags: counts(o.tags),
        unresolved_links: i.unresolved_links,
        conflict_copies: i.conflicts,
    })
}

// ---------------------------------------------------------------- query

#[derive(Debug, Deserialize, JsonSchema)]
pub struct QueryArgs {
    /// One SELECT in VaultDB SQL.
    pub sql: String,
    /// Maximum rows (default 100, at most 1000).
    pub limit: Option<i64>,
    /// Values for the placeholders in `sql`: an array for `?` (in order),
    /// or an object for `:name`. A value acts as the same literal written in
    /// the query (1000 is a number, "1000" text); a list fits `x IN (?)`.
    /// Use them for every value that comes from outside, instead of quoting.
    pub params: Option<Json>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct QueryOut {
    pub columns: Vec<String>,
    /// One array per row, in column order.
    pub rows: Vec<Vec<Json>>,
    /// More rows matched than were returned.
    pub truncated: bool,
}

fn params(p: Option<Json>) -> Res<Params> {
    Params::from_json(p).map_err(bad)
}

pub fn query(v: &mut Vault, a: QueryArgs) -> Res<QueryOut> {
    let r = v.query_with(&a.sql, &params(a.params)?, limit(a.limit, 100))?;
    Ok(QueryOut {
        columns: r.columns,
        rows: r.rows,
        truncated: r.truncated,
    })
}

// ---------------------------------------------------------------- changes

/// The longest a `changes` call may wait for a change.
pub const MAX_WAIT_SECS: f64 = 60.0;

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct ChangesArgs {
    /// The `cursor` a previous call returned. Leave it out (or null) to get
    /// the current cursor: the point to follow changes from.
    pub since: Option<String>,
    /// Only changes to files in this folder and its subfolders, e.g.
    /// "Projects". A move counts if either its old or its new path is in it.
    pub folder: Option<String>,
    /// Maximum changes (default 500, at most 1000).
    pub limit: Option<i64>,
    /// When there is no change yet, wait up to this many seconds for one
    /// (default 0, at most 60): a long poll.
    pub wait: Option<f64>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ChangeOut {
    /// Position in the log.
    pub seq: i64,
    /// created, modified, deleted or moved.
    pub kind: String,
    /// The file (after a move, its new path).
    pub path: String,
    /// Before a move, the old path; otherwise null.
    pub old_path: Option<String>,
    /// The revision now; null after a deletion.
    pub revision: Option<String>,
    /// The revision before; null for a new file.
    pub previous_revision: Option<String>,
    /// vaultdb (a write through VaultDB) or external (any other program).
    pub origin: String,
    /// When VaultDB saw the change (UTC).
    pub at: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ChangesOut {
    /// Oldest first.
    pub changes: Vec<ChangeOut>,
    /// Pass this as `since` in the next call.
    pub cursor: String,
    /// More changes are waiting: call again at once with `cursor`.
    pub more: bool,
    /// `since` cannot be continued (the index was rebuilt, or its changes are
    /// no longer kept): read what you need again (query), then continue
    /// from `cursor`.
    pub reset: bool,
}

/// `changes` without waiting: what the log holds now.
pub fn changes(v: &mut Vault, a: ChangesArgs) -> Res<ChangesOut> {
    let c = v.changes(a.since.as_deref(), a.folder.as_deref(), limit(a.limit, 500))?;
    Ok(ChangesOut {
        changes: c
            .changes
            .into_iter()
            .map(|c| ChangeOut {
                seq: c.seq,
                kind: c.kind,
                path: c.path,
                old_path: c.old_path,
                revision: c.revision,
                previous_revision: c.previous_revision,
                origin: c.origin,
                at: c.at,
            })
            .collect(),
        cursor: c.cursor,
        more: c.more,
        reset: c.reset,
    })
}

/// The `wait` of a `changes` call, checked.
pub fn wait_of(a: &ChangesArgs) -> Res<std::time::Duration> {
    match a.wait {
        None => Ok(std::time::Duration::ZERO),
        Some(w) if w.is_finite() && w >= 0.0 => {
            Ok(std::time::Duration::from_secs_f64(w.min(MAX_WAIT_SECS)))
        }
        Some(w) => Err(bad(format!(
            "wait must be a number of seconds from 0 to {MAX_WAIT_SECS}, not {w}"
        ))),
    }
}

// ---------------------------------------------------------------- search

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SearchArgs {
    /// Words, "exact phrases", a OR b, -excluded, prefix*. Every group must
    /// match; OR joins only its neighbours: `a b OR c` means a AND (b OR c).
    pub query: String,
    /// Optional VaultDB SQL condition on documents, e.g. "folder = 'Projects' AND status = 'active'".
    #[serde(rename = "where")]
    pub condition: Option<String>,
    /// Maximum notes (default 10, at most 1000).
    pub limit: Option<i64>,
    /// "all" (default): every group must match. "any": notes with any of the
    /// words or phrases, those matching more ranked higher.
    #[serde(rename = "match")]
    pub mode: Option<MatchMode>,
    /// Values for the placeholders in `where`: an array for `?` (in order),
    /// or an object for `:name`. A value acts as the same literal written in
    /// the query (1000 is a number, "1000" text); a list fits `x IN (?)`.
    /// Use them for every value that comes from outside, instead of quoting.
    pub params: Option<Json>,
}

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum MatchMode {
    All,
    Any,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct HitOut {
    pub path: String,
    /// Best-matching section ("" when only the title or properties matched).
    pub heading: String,
    pub line_start: i64,
    pub line_end: i64,
    /// Matched words in [brackets], from the section, else from the title or
    /// the matching properties.
    pub snippet: String,
    pub score: f64,
    /// Where the query matched: "title", "properties.<key>", "text".
    pub matched: Vec<String>,
    /// Query groups this note does not match (partial results and match "any").
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub missing: Vec<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct GroupOut {
    /// The group as written, e.g. "(resolución OR resolution)".
    pub group: String,
    /// Notes matching this group alone (within `where`).
    pub notes: i64,
    /// For a group matching no note: other ways to write it that match notes
    /// (a split word, a joined phrase, close spellings), best first.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub suggestions: Vec<SuggestionOut>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct SuggestionOut {
    /// As it would be written in a query, e.g. "\"Full HD\"".
    pub text: String,
    pub notes: i64,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct SearchOut {
    pub hits: Vec<HitOut>,
    /// True when no note matches the whole query and `hits` are the closest
    /// notes, each listing the groups it misses.
    pub partial: bool,
    /// When no note matches every group: each group with its note count.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<GroupOut>,
    /// Why nothing matched in full, and what to try.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub explanation: Option<String>,
}

pub fn search(v: &mut Vault, a: SearchArgs) -> Res<SearchOut> {
    let mode = match a.mode {
        Some(MatchMode::Any) => Match::Any,
        _ => Match::All,
    };
    let r = v.search_with(
        &a.query,
        a.condition.as_deref(),
        &params(a.params)?,
        limit(a.limit, 10),
        mode,
    )?;
    Ok(SearchOut {
        explanation: r.explanation(),
        partial: r.partial,
        groups: r
            .groups
            .into_iter()
            .map(|g| GroupOut {
                group: g.text,
                notes: g.notes as i64,
                suggestions: g
                    .suggestions
                    .into_iter()
                    .map(|x| SuggestionOut {
                        text: x.text,
                        notes: x.notes as i64,
                    })
                    .collect(),
            })
            .collect(),
        hits: r
            .hits
            .into_iter()
            .map(|h| HitOut {
                path: h.path,
                heading: h.heading,
                line_start: h.line_start as i64,
                line_end: h.line_end as i64,
                snippet: h.snippet,
                score: h.score,
                matched: h.matched,
                missing: h.missing,
            })
            .collect(),
    })
}

// ---------------------------------------------------------------- read_note

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ReadArgs {
    /// Vault-relative path, e.g. "Projects/Alpha.md".
    pub path: String,
    /// "all" (default): the whole file, frontmatter included; use this before
    /// replace_note. "body": only the text after the frontmatter (properties
    /// come parsed anyway).
    pub part: Option<Part>,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Part {
    All,
    Body,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct NoteOut {
    pub path: String,
    /// Pass this as expected_revision to modify the note.
    pub revision: String,
    /// ok, none (no frontmatter) or error (frontmatter not parseable).
    pub frontmatter: String,
    /// Frontmatter properties; values are text as written.
    pub properties: Json,
    /// The whole file, frontmatter included (part "all").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    /// The text after the frontmatter (part "body").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    /// Line of the file where the body starts (1 when there is no frontmatter),
    /// so line numbers from search map onto the body.
    pub body_line: i64,
    /// For a file that is not text (an image, a PDF): its details instead of
    /// its content.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<FileOut>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct FileOut {
    pub size: i64,
    /// MIME type read from the content, when known.
    #[serde(rename = "type")]
    pub mime: Option<String>,
    /// Pixels, for images.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<i64>,
    /// Notes that embed or link to it.
    pub linked_from: Vec<String>,
}

/// Most notes one read_notes call returns.
pub const MAX_NOTES: usize = 20;

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ReadNotesArgs {
    /// Vault-relative paths, at most 20.
    pub paths: Vec<String>,
    /// "all" (default) or "body", as for read_note; applies to every note.
    pub part: Option<Part>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ReadError {
    pub path: String,
    /// bad_request or not_found.
    pub kind: Kind,
    pub message: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct NotesOut {
    /// The notes read, in the order asked, each as read_note returns it.
    pub notes: Vec<NoteOut>,
    /// Paths that could not be read, with why; the others are still returned.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<ReadError>,
}

pub fn read_notes(v: &mut Vault, a: ReadNotesArgs) -> Res<NotesOut> {
    if a.paths.is_empty() {
        return Err(bad("paths is empty"));
    }
    if a.paths.len() > MAX_NOTES {
        return Err(bad(format!(
            "at most {MAX_NOTES} paths per call ({} given)",
            a.paths.len()
        )));
    }
    let mut out = NotesOut {
        notes: Vec::new(),
        errors: Vec::new(),
    };
    let mut seen = std::collections::HashSet::new();
    for path in a.paths {
        if !seen.insert(path.clone()) {
            continue;
        }
        match read_note(
            v,
            ReadArgs {
                path: path.clone(),
                part: a.part,
            },
        ) {
            Ok(n) => out.notes.push(n),
            Err(f) => out.errors.push(ReadError {
                path,
                kind: f.kind,
                message: f.message,
            }),
        }
    }
    Ok(out)
}

pub fn read_note(v: &mut Vault, a: ReadArgs) -> Res<NoteOut> {
    let d = match v.read(&a.path) {
        Err(Error::NotText(_)) => {
            let f = v.file_info(&a.path)?;
            return Ok(NoteOut {
                path: f.path,
                revision: f.revision,
                frontmatter: "none".into(),
                properties: Json::Object(Map::new()),
                content: None,
                body: None,
                body_line: 0,
                file: Some(FileOut {
                    size: f.size as i64,
                    mime: f.mime,
                    width: f.dimensions.map(|d| d.0 as i64),
                    height: f.dimensions.map(|d| d.1 as i64),
                    linked_from: f.linked_from,
                }),
            });
        }
        other => other?,
    };
    let body = (a.part == Some(Part::Body)).then(|| d.body().to_string());
    Ok(NoteOut {
        path: d.path,
        revision: d.revision,
        frontmatter: d.fm_status.to_string(),
        body_line: d.body_line as i64,
        body,
        content: (a.part != Some(Part::Body)).then_some(d.content),
        properties: d.props,
        file: None,
    })
}

// ---------------------------------------------------------------- grep

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GrepArgs {
    /// Text to find, as written (a substring of a line), or a regular
    /// expression with regex: true.
    pub pattern: String,
    /// Treat pattern as a regular expression (Rust regex syntax; one line at a time).
    pub regex: Option<bool>,
    /// Match case exactly (default: ignore case).
    pub case_sensitive: Option<bool>,
    /// Optional VaultDB SQL condition on documents, e.g. "folder = 'Projects'".
    #[serde(rename = "where")]
    pub condition: Option<String>,
    /// Lines of context before and after each match (default 1, at most 5).
    pub context: Option<i64>,
    /// Maximum matches returned (default 50, at most 1000).
    pub limit: Option<i64>,
    /// Values for the placeholders in `where`: an array for `?` (in order),
    /// or an object for `:name`. A value acts as the same literal written in
    /// the query (1000 is a number, "1000" text); a list fits `x IN (?)`.
    /// Use them for every value that comes from outside, instead of quoting.
    pub params: Option<Json>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct GrepHitOut {
    pub path: String,
    /// Section holding the line ("" before the first heading and in the frontmatter).
    pub heading: String,
    /// The matching line.
    pub line: i64,
    /// Lines shown in the snippet.
    pub line_start: i64,
    pub line_end: i64,
    /// Those lines, matches in [brackets].
    pub snippet: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct GrepOut {
    pub hits: Vec<GrepHitOut>,
    /// Matching lines in all notes searched (more than hits when truncated).
    pub matches: i64,
    /// Notes with a match.
    pub notes: i64,
    pub notes_searched: i64,
    /// More matches than the limit: narrow the pattern or use `where`.
    pub truncated: bool,
    /// Advice for later calls, when search would have served better.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

/// Plain words (no regex, no punctuation search cannot express): search
/// finds them too, with word forms, accents and ranking.
fn grep_hint(a: &GrepArgs) -> Option<String> {
    let plain = !a.regex.unwrap_or(false)
        && a.pattern.chars().any(char::is_alphanumeric)
        && a.pattern
            .chars()
            .all(|c| c.is_alphanumeric() || c.is_whitespace() || "-_.'".contains(c));
    plain.then(|| {
        format!(
            "{:?} is plain words: search finds them too, with their other forms \
             (plural, accents, both languages), ranked, with the best section of each \
             note. Use search for words; keep grep for regular expressions and exact \
             punctuation.",
            a.pattern
        )
    })
}

pub fn grep(v: &mut Vault, a: GrepArgs) -> Res<GrepOut> {
    let hint = grep_hint(&a);
    let p = params(a.params)?;
    let r = v.grep(&GrepOptions {
        pattern: &a.pattern,
        regex: a.regex.unwrap_or(false),
        case_sensitive: a.case_sensitive.unwrap_or(false),
        filter: a.condition.as_deref(),
        params: Some(&p),
        context: a.context.unwrap_or(1).clamp(0, 5) as usize,
        limit: limit(a.limit, 50),
    })?;
    Ok(GrepOut {
        hint,
        matches: r.matches as i64,
        notes: r.notes as i64,
        notes_searched: r.notes_searched as i64,
        truncated: r.truncated,
        hits: r
            .hits
            .into_iter()
            .map(|h| GrepHitOut {
                path: h.path,
                heading: h.heading,
                line: h.line as i64,
                line_start: h.line_start as i64,
                line_end: h.line_end as i64,
                snippet: h.snippet,
            })
            .collect(),
    })
}

// ---------------------------------------------------------------- writes

#[derive(Debug, Serialize, JsonSchema)]
pub struct WrittenOut {
    pub path: String,
    /// The note's revision now.
    pub revision: String,
    /// The revision replaced (null for a new note).
    pub previous_revision: Option<String>,
    /// False if the change was already there (nothing written).
    pub changed: bool,
    /// Another program wrote to the note while it was replaced; its version is
    /// kept in this file. Tell the user.
    pub preserved_external_copy: Option<String>,
    pub warning: Option<String>,
}

impl From<Written> for WrittenOut {
    fn from(w: Written) -> Self {
        let mut warning = w
            .index_warning
            .map(|e| format!("written, but the index was not refreshed: {e}"));
        if w.fallback && warning.is_none() {
            warning =
                Some("this filesystem lacks atomic exchange; a checked rename was used".into());
        }
        WrittenOut {
            path: w.path,
            revision: w.revision,
            previous_revision: w.previous,
            changed: w.changed,
            preserved_external_copy: w.preserved,
            warning,
        }
    }
}

fn values(m: &Map<String, Json>) -> Res<Vec<Op>> {
    m.iter()
        .map(|(k, v)| {
            Ok(Op::Set {
                key: k.clone(),
                value: yaml_value(v).map_err(bad)?,
            })
        })
        .collect()
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct UpdateArgs {
    /// Vault-relative path of the note.
    pub path: String,
    /// The revision from read_note. Nothing is written if the note changed since.
    pub expected_revision: String,
    /// Properties to set (created if missing), as JSON values written as YAML of
    /// the same type: 9 → `9`, "9" → `"9"`, true → `true`, ["a"] → a list, null → empty.
    pub set: Option<Map<String, Json>>,
    /// Properties to remove.
    pub remove: Option<Vec<String>>,
}

pub fn update_properties(v: &mut Vault, a: UpdateArgs) -> Res<WrittenOut> {
    let mut ops = a.set.as_ref().map(values).transpose()?.unwrap_or_default();
    ops.extend(
        a.remove
            .unwrap_or_default()
            .into_iter()
            .map(|key| Op::Remove { key }),
    );
    if ops.is_empty() {
        return Err(bad("nothing to do: give `set` and/or `remove`"));
    }
    Ok(v.edit(&a.path, &ops, Some(&a.expected_revision))?.into())
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CreateArgs {
    /// Vault-relative path ending in .md. Folders are created as needed.
    pub path: String,
    /// Frontmatter properties, as in update_properties.
    pub properties: Option<Map<String, Json>>,
    /// Markdown body.
    pub body: Option<String>,
}

pub fn create_note(v: &mut Vault, a: CreateArgs) -> Res<WrittenOut> {
    let content = new_note(a.properties.as_ref(), a.body)?;
    Ok(v.create(&a.path, &content)?.into())
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ReplaceArgs {
    /// Vault-relative path of the note.
    pub path: String,
    /// The complete new file, frontmatter included.
    pub content: String,
    /// The revision from read_note. Nothing is written if the note changed since.
    pub expected_revision: String,
}

pub fn replace_note(v: &mut Vault, a: ReplaceArgs) -> Res<WrittenOut> {
    Ok(v.write(&a.path, &a.content, &a.expected_revision)?.into())
}

/// One change to a note's body. Line numbers and headings refer to the note
/// as read at `expected_revision`, even after other edits of the same call.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum BodyEditArg {
    /// Last resort, when no other edit fits (a fix inside a sentence):
    /// replace text that occurs exactly once in the body, copied exactly from
    /// read_note, line breaks included. Not for tasks (set_task) or adding
    /// lines (append).
    ReplaceText { old: String, new: String },
    /// Mark a task done (`- [x]`) or, with done false, open (`- [ ]`). Only
    /// the box changes. Give the task's text as it reads in the note (or a
    /// part of it that only that task has); `line` is optional.
    SetTask {
        text: Option<String>,
        line: Option<i64>,
        /// Default true.
        done: Option<bool>,
    },
    /// Add lines at the end of a section's own text (before its first
    /// subheading), or of the whole note when no heading is given. The text
    /// goes right after the last non-blank line, so a list item joins the
    /// list; start it with an empty line to begin a new paragraph.
    Append {
        /// Heading text, e.g. "Tasks" (or "## Tasks" to also fix the level).
        heading: Option<String>,
        /// Line of the heading, to choose among headings with the same text.
        heading_line: Option<i64>,
        text: String,
    },
    /// Replace the text under a heading; the heading line and the blank
    /// lines around the old text stay. Subsections stay too, unless
    /// with_subsections is true.
    ReplaceSection {
        heading: Option<String>,
        heading_line: Option<i64>,
        text: String,
        with_subsections: Option<bool>,
    },
}

fn line_no(n: i64, what: &str) -> Res<usize> {
    usize::try_from(n)
        .ok()
        .filter(|&n| n >= 1)
        .ok_or_else(|| bad(format!("{what} must be a line number (1 or more), got {n}")))
}

fn target(heading: Option<String>, line: Option<i64>) -> Res<Option<Target>> {
    let line = line.map(|l| line_no(l, "heading_line")).transpose()?;
    Ok((heading.is_some() || line.is_some()).then_some(Target { heading, line }))
}

impl BodyEditArg {
    /// The engine's edit, with line numbers checked.
    pub fn into_edit(self) -> Res<BodyEdit> {
        Ok(match self {
            BodyEditArg::ReplaceText { old, new } => BodyEdit::ReplaceText { old, new },
            BodyEditArg::SetTask { text, line, done } => {
                if text.is_none() && line.is_none() {
                    return Err(bad("set_task needs the task's `text` (or its `line`)"));
                }
                BodyEdit::SetTask {
                    text,
                    line: line.map(|l| line_no(l, "line")).transpose()?,
                    done: done.unwrap_or(true),
                }
            }
            BodyEditArg::Append {
                heading,
                heading_line,
                text,
            } => BodyEdit::Append {
                target: target(heading, heading_line)?,
                text,
            },
            BodyEditArg::ReplaceSection {
                heading,
                heading_line,
                text,
                with_subsections,
            } => BodyEdit::ReplaceSection {
                target: target(heading, heading_line)?.ok_or_else(|| {
                    bad("replace_section needs `heading` (its text) or `heading_line`")
                })?,
                text,
                with_subsections: with_subsections.unwrap_or(false),
            },
        })
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct EditBodyArgs {
    /// Vault-relative path of the note.
    pub path: String,
    /// The revision from read_note. Nothing is written if the note changed since.
    pub expected_revision: String,
    /// The changes, applied together: if one cannot be made, nothing is written.
    pub edits: Vec<BodyEditArg>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct EditedLines {
    /// First line the edit wrote, in the new revision.
    pub line_start: i64,
    /// Last line it wrote (line_start - 1 when it only removed text).
    pub line_end: i64,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct EditBodyOut {
    #[serde(flatten)]
    pub written: WrittenOut,
    /// Where each edit landed in the new revision, in the order given.
    pub edits: Vec<EditedLines>,
    /// Edits that worked but that a more specific edit does more safely:
    /// follow this advice in later calls.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub hints: Vec<String>,
}

pub fn edit_body(v: &mut Vault, a: EditBodyArgs) -> Res<EditBodyOut> {
    if a.edits.is_empty() {
        return Err(bad("nothing to do: give at least one edit"));
    }
    let edits = a
        .edits
        .into_iter()
        .map(BodyEditArg::into_edit)
        .collect::<Res<Vec<_>>>()?;
    let (w, report) = v.edit_body(&a.path, &edits, Some(&a.expected_revision))?;
    Ok(EditBodyOut {
        written: w.into(),
        hints: report.hints,
        edits: report
            .ranges
            .into_iter()
            .map(|r| EditedLines {
                line_start: r.line_start as i64,
                line_end: r.line_end as i64,
            })
            .collect(),
    })
}

// ---------------------------------------------------------------- moves and deletes

#[derive(Debug, Deserialize, JsonSchema)]
pub struct MoveArgs {
    /// Vault-relative path of the note, attachment or folder to move or rename.
    pub path: String,
    /// Its new path. A note keeps its extension; a note given an existing
    /// folder, or a path ending in "/", goes into it with its name. For a
    /// folder this is always the folder's own new path. Missing parent
    /// folders are created.
    pub new_path: String,
    /// The revision from read_note, to move only if the note did not change
    /// since. Optional: the links are checked either way. Not for folders.
    pub expected_revision: Option<String>,
    /// Move even if some links to it cannot be rewritten exactly (they will
    /// point nowhere). Without it such a move is refused and lists them.
    pub allow_unfixed_links: Option<bool>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct LinkChangeOut {
    pub line: i64,
    pub old: String,
    pub new: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct UpdatedNoteOut {
    /// The note's path now.
    pub path: String,
    /// Its revision now.
    pub revision: String,
    pub links: Vec<LinkChangeOut>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct MentionOut {
    pub path: String,
    pub line: i64,
    pub text: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct MoveOut {
    pub path: String,
    pub new_path: String,
    /// The moved note's revision at its new path (null for a folder).
    pub revision: Option<String>,
    /// How many files moved (more than 1 for a folder).
    pub files_moved: i64,
    /// Notes whose links were rewritten to the new path, the moved note included.
    pub updated_notes: Vec<UpdatedNoteOut>,
    /// Links left pointing nowhere (only with allow_unfixed_links).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unfixed_links: Vec<String>,
    /// Lines that still name the old note in plain text, HTML or plugin
    /// syntax: not links, so not changed. Check them; edit with edit_body.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub other_mentions: Vec<MentionOut>,
    /// Other programs wrote to files this replaced while it did; their
    /// versions are kept in these files. Tell the user.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub preserved_external_copies: Vec<String>,
    pub warning: Option<String>,
}

pub fn move_note(v: &mut Vault, a: MoveArgs) -> Res<MoveOut> {
    let opts = MoveOptions {
        allow_unfixed_links: a.allow_unfixed_links.unwrap_or(false),
        ..MoveOptions::default()
    };
    let m = v.move_path(&a.path, &a.new_path, a.expected_revision.as_deref(), &opts)?;
    Ok(m.into())
}

impl From<Moved> for MoveOut {
    fn from(m: Moved) -> Self {
        MoveOut {
            path: m.from,
            new_path: m.to,
            revision: m.revision,
            files_moved: m.files as i64,
            updated_notes: m
                .updated
                .into_iter()
                .map(|u| UpdatedNoteOut {
                    path: u.path,
                    revision: u.revision,
                    links: u
                        .changes
                        .into_iter()
                        .map(|c| LinkChangeOut {
                            line: c.line as i64,
                            old: c.old,
                            new: c.new,
                        })
                        .collect(),
                })
                .collect(),
            unfixed_links: m.unfixed,
            other_mentions: m
                .mentions
                .into_iter()
                .map(|x| MentionOut {
                    path: x.path,
                    line: x.line as i64,
                    text: x.text,
                })
                .collect(),
            preserved_external_copies: m.preserved,
            warning: m
                .index_warning
                .map(|e| format!("moved, but the index was not refreshed: {e}")),
        }
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DeleteArgs {
    /// Vault-relative path of the note, attachment or folder to delete.
    pub path: String,
    /// The revision from read_note, to delete only if the note did not
    /// change since.
    pub expected_revision: Option<String>,
    /// Delete for good instead of moving it to the vault's .trash folder.
    /// Only when the user asks for it; not for folders.
    pub permanent: Option<bool>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct DeleteOut {
    pub path: String,
    /// Where the file is now (null when deleted permanently).
    pub trash_path: Option<String>,
    /// Notes that still link to it: those links now point nowhere.
    pub linked_from: Vec<String>,
    /// Other programs wrote to files this replaced while it did; their
    /// versions are kept in these files. Tell the user.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub preserved_external_copies: Vec<String>,
    pub warning: Option<String>,
}

pub fn delete_note(v: &mut Vault, a: DeleteArgs) -> Res<DeleteOut> {
    let d = v.delete_path(
        &a.path,
        a.expected_revision.as_deref(),
        a.permanent.unwrap_or(false),
    )?;
    Ok(d.into())
}

impl From<Deleted> for DeleteOut {
    fn from(d: Deleted) -> Self {
        DeleteOut {
            path: d.path,
            trash_path: d.trash,
            linked_from: d.linked_from,
            preserved_external_copies: d.preserved,
            warning: d
                .index_warning
                .map(|e| format!("deleted, but the index was not refreshed: {e}")),
        }
    }
}

// ---------------------------------------------------------------- batch

/// One change of a batch: the arguments of the operation it names.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum StepArg {
    /// As update_properties.
    UpdateProperties {
        path: String,
        /// Required on the first step that changes a note; later steps on
        /// the same note may leave it out (if given, it is the same one).
        expected_revision: Option<String>,
        set: Option<Map<String, Json>>,
        remove: Option<Vec<String>>,
    },
    /// As edit_body. Line numbers and headings refer to the note as the
    /// earlier steps of the batch left it.
    EditBody {
        path: String,
        expected_revision: Option<String>,
        edits: Vec<BodyEditArg>,
    },
    /// As create_note.
    CreateNote {
        path: String,
        properties: Option<Map<String, Json>>,
        body: Option<String>,
    },
    /// As replace_note.
    ReplaceNote {
        path: String,
        expected_revision: Option<String>,
        content: String,
    },
    /// As delete_note, for files (notes and attachments), not folders.
    DeleteNote {
        path: String,
        expected_revision: Option<String>,
        permanent: Option<bool>,
    },
}

/// The content create_note writes.
fn new_note(properties: Option<&Map<String, Json>>, body: Option<String>) -> Res<String> {
    let mut content = body.unwrap_or_default();
    if let Some(p) = properties
        && !p.is_empty()
    {
        content = vaultdb_write::edit_all(&content, &values(p)?).map_err(|e| bad(e.to_string()))?;
    }
    Ok(content)
}

impl StepArg {
    pub fn path(&self) -> &str {
        match self {
            StepArg::UpdateProperties { path, .. }
            | StepArg::EditBody { path, .. }
            | StepArg::CreateNote { path, .. }
            | StepArg::ReplaceNote { path, .. }
            | StepArg::DeleteNote { path, .. } => path,
        }
    }

    fn into_step(self) -> Res<Step> {
        Ok(match self {
            StepArg::UpdateProperties {
                path,
                expected_revision,
                set,
                remove,
            } => {
                let mut ops = set.as_ref().map(values).transpose()?.unwrap_or_default();
                ops.extend(
                    remove
                        .unwrap_or_default()
                        .into_iter()
                        .map(|key| Op::Remove { key }),
                );
                Step::Properties {
                    path,
                    expected: expected_revision,
                    ops,
                }
            }
            StepArg::EditBody {
                path,
                expected_revision,
                edits,
            } => Step::Body {
                path,
                expected: expected_revision,
                edits: edits
                    .into_iter()
                    .map(BodyEditArg::into_edit)
                    .collect::<Res<_>>()?,
            },
            StepArg::CreateNote {
                path,
                properties,
                body,
            } => Step::Create {
                content: new_note(properties.as_ref(), body)?,
                path,
            },
            StepArg::ReplaceNote {
                path,
                expected_revision,
                content,
            } => Step::Replace {
                path,
                expected: expected_revision,
                content,
            },
            StepArg::DeleteNote {
                path,
                expected_revision,
                permanent,
            } => Step::Delete {
                path,
                expected: expected_revision,
                permanent: permanent.unwrap_or(false),
            },
        })
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct BatchArgs {
    /// The changes, in order (at most 1000). They are applied together as
    /// one transaction: if any cannot be made, or a note changed since it
    /// was read, nothing is changed.
    pub steps: Vec<StepArg>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct StepOut {
    pub op: String,
    pub path: String,
    /// False when the step left the note as it was.
    pub changed: bool,
    /// For edit_body: where each edit landed, in the note as this step left it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edits: Option<Vec<EditedLines>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub hints: Vec<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct BatchFileOut {
    pub path: String,
    /// Its revision now (null: deleted). Use it for the next change.
    pub revision: Option<String>,
    /// Its revision before the batch (null: created by it).
    pub previous_revision: Option<String>,
    /// Where a deleted file went (absent: not deleted, or deleted for good).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trash_path: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct BatchOut {
    /// False when no step changed anything, so nothing was written.
    pub changed: bool,
    /// One per step, in order.
    pub steps: Vec<StepOut>,
    /// Every file the batch touched, once, as it is now.
    pub files: Vec<BatchFileOut>,
    /// Other programs wrote to some of these files during the batch; their
    /// versions are kept in these files. Tell the user.
    pub preserved_external_copies: Vec<String>,
    pub warning: Option<String>,
}

const STEP_OPS: [&str; 5] = [
    "update_properties",
    "edit_body",
    "create_note",
    "replace_note",
    "delete_note",
];

pub fn batch(v: &mut Vault, a: BatchArgs) -> Res<BatchOut> {
    let names: Vec<&str> = a
        .steps
        .iter()
        .map(|s| match s {
            StepArg::UpdateProperties { .. } => STEP_OPS[0],
            StepArg::EditBody { .. } => STEP_OPS[1],
            StepArg::CreateNote { .. } => STEP_OPS[2],
            StepArg::ReplaceNote { .. } => STEP_OPS[3],
            StepArg::DeleteNote { .. } => STEP_OPS[4],
        })
        .collect();
    let steps = a
        .steps
        .into_iter()
        .enumerate()
        .map(|(i, s)| {
            s.into_step().map_err(|f| Failure {
                kind: f.kind,
                message: format!(
                    "step {} failed, so nothing was changed: {}",
                    i + 1,
                    f.message
                ),
            })
        })
        .collect::<Res<Vec<_>>>()?;
    let b = v.batch(&steps)?;
    Ok(BatchOut {
        changed: b.changed,
        steps: b
            .steps
            .into_iter()
            .zip(names)
            .map(|(s, op)| {
                let (edits, hints) = match s.body {
                    Some(r) => (
                        Some(
                            r.ranges
                                .into_iter()
                                .map(|r| EditedLines {
                                    line_start: r.line_start as i64,
                                    line_end: r.line_end as i64,
                                })
                                .collect(),
                        ),
                        r.hints,
                    ),
                    None => (None, Vec::new()),
                };
                StepOut {
                    op: op.to_string(),
                    path: s.path,
                    changed: s.changed,
                    edits,
                    hints,
                }
            })
            .collect(),
        files: b
            .files
            .into_iter()
            .map(|f| BatchFileOut {
                path: f.path,
                revision: f.revision,
                previous_revision: f.previous,
                trash_path: f.trash,
            })
            .collect(),
        preserved_external_copies: b.preserved,
        warning: b
            .index_warning
            .map(|e| format!("written, but the index was not refreshed: {e}")),
    })
}

// ---------------------------------------------------------------- attachments

/// Decode base64 leniently: standard or URL-safe alphabet, padding optional,
/// whitespace and a `data:...;base64,` prefix ignored.
pub fn decode_base64(text: &str) -> Res<Vec<u8>> {
    use base64::Engine;
    use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
    let text = match text.find(";base64,") {
        Some(i) if text.starts_with("data:") => &text[i + 8..],
        _ => text,
    };
    let clean: String = text.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    if clean.len() > vaultdb_engine::MAX_ATTACHMENT / 3 * 4 + 8 {
        return Err(bad(format!(
            "the file is over the limit of {} MB",
            vaultdb_engine::MAX_ATTACHMENT >> 20
        )));
    }
    let cfg = GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent);
    GeneralPurpose::new(&base64::alphabet::STANDARD, cfg)
        .decode(&clean)
        .or_else(|_| GeneralPurpose::new(&base64::alphabet::URL_SAFE, cfg).decode(&clean))
        .map_err(|e| bad(format!("content_base64 is not valid base64: {e}")))
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct AttachArgs {
    /// Exactly where to store the file, with its name and extension, e.g.
    /// "Attachments/Projects/diagram.png". Nothing there may exist yet;
    /// folders are created as needed.
    pub path: String,
    /// The file's bytes, base64-encoded (at most 16 MB of file).
    pub content_base64: String,
    /// A note to embed the file in (`![[…]]`), in the same change.
    pub embed_in: Option<String>,
    /// The note's revision from read_note (required with embed_in).
    pub note_revision: Option<String>,
    /// Put the embed at the end of this section of the note (default: the
    /// end of the note).
    pub heading: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct EmbeddedOut {
    pub note: String,
    /// The note's revision now.
    pub revision: String,
    /// The line holding the embed.
    pub line: i64,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct AttachOut {
    pub path: String,
    /// The file's revision: pass it to replace_file.
    pub revision: String,
    pub size: i64,
    #[serde(rename = "type")]
    pub mime: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub embedded: Option<EmbeddedOut>,
    /// Other programs wrote to files this replaced while it did; their
    /// versions are kept in these files. Tell the user.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub preserved_external_copies: Vec<String>,
    pub warning: Option<String>,
}

pub fn attach_file(v: &mut Vault, a: AttachArgs) -> Res<AttachOut> {
    let bytes = decode_base64(&a.content_base64)?;
    let embed = match (&a.embed_in, &a.note_revision) {
        (Some(note), Some(rev)) => Some(Embed {
            note: note.clone(),
            expected: rev.clone(),
            heading: a.heading.clone(),
        }),
        (Some(_), None) => {
            return Err(bad(
                "embed_in needs note_revision: read the note first (read_note) and pass its revision",
            ));
        }
        (None, _) if a.heading.is_some() => return Err(bad("heading needs embed_in")),
        (None, _) => None,
    };
    Ok(v.attach(&a.path, &bytes, embed.as_ref())?.into())
}

impl From<Attached> for AttachOut {
    fn from(x: Attached) -> Self {
        AttachOut {
            path: x.path,
            revision: x.revision,
            size: x.size as i64,
            mime: x.mime,
            embedded: x.embedded.map(|(note, revision, line)| EmbeddedOut {
                note,
                revision,
                line: line as i64,
            }),
            preserved_external_copies: x.preserved,
            warning: x
                .index_warning
                .map(|e| format!("written, but the index was not refreshed: {e}")),
        }
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ReplaceFileArgs {
    /// Vault-relative path of the attachment to replace.
    pub path: String,
    /// The new bytes, base64-encoded (at most 16 MB), of the same type.
    pub content_base64: String,
    /// The file's revision (from read_note, attach_file or query). Nothing is
    /// written if it changed since.
    pub expected_revision: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ReplaceFileOut {
    pub path: String,
    pub revision: String,
    pub previous_revision: String,
    pub size: i64,
    #[serde(rename = "type")]
    pub mime: Option<String>,
    /// Where the replaced version is kept (in the vault's .trash folder).
    pub previous_version: String,
    /// Notes that embed or link to the file: they show the new version now.
    pub linked_from: Vec<String>,
    /// Other programs wrote to files this replaced while it did; their
    /// versions are kept in these files. Tell the user.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub preserved_external_copies: Vec<String>,
    pub warning: Option<String>,
}

pub fn replace_file(v: &mut Vault, a: ReplaceFileArgs) -> Res<ReplaceFileOut> {
    let bytes = decode_base64(&a.content_base64)?;
    Ok(v.replace_file(&a.path, &bytes, &a.expected_revision)?
        .into())
}

impl From<Replaced> for ReplaceFileOut {
    fn from(x: Replaced) -> Self {
        ReplaceFileOut {
            path: x.path,
            revision: x.revision,
            previous_revision: x.previous,
            size: x.size as i64,
            mime: x.mime,
            previous_version: x.previous_kept,
            linked_from: x.linked_from,
            preserved_external_copies: x.preserved,
            warning: x
                .index_warning
                .map(|e| format!("written, but the index was not refreshed: {e}")),
        }
    }
}

// ---------------------------------------------------------------- read_file

/// Formats `read_file` returns (those MCP clients and models accept).
pub const IMAGE_TYPES: [&str; 4] = ["image/png", "image/jpeg", "image/gif", "image/webp"];

/// Size `read_file` scales to when none is given.
pub const DEFAULT_IMAGE_SIZE: u32 = 1024;

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SignUrlArgs {
    /// Vault-relative path of the file (any file: image, video, audio, PDF, note).
    pub path: String,
    /// For an image: serve it scaled so its longest side is at most this many
    /// pixels (rounded up to 128, 256, 512, 1024 or 2048).
    pub size: Option<i64>,
    /// Serve only this revision; the link stops working when the file
    /// changes, and browsers may cache it for good. Without it the link
    /// follows the file.
    pub revision: Option<String>,
    /// Seconds the link works (default 3600, at most 86400).
    pub expires_in: Option<i64>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct SignUrlOut {
    /// The whole link, for a browser: `<img src>`, `<video src>`, a link.
    pub url: String,
    /// The same link without the server's address.
    pub relative_url: String,
    pub path: String,
    /// When the link stops working (UTC).
    pub expires: String,
}

/// Check what a link would allow, on the engine thread: an existing file
/// the caller may read, a valid size and lifetime. Returns the grant.
pub fn sign_url_check(v: &mut Vault, a: &SignUrlArgs) -> Res<crate::links::Grant> {
    use crate::links::{DEFAULT_TTL, MAX_TTL, now};
    v.file_ref(&a.path)?;
    let size = match a.size {
        None => None,
        Some(s) if s >= 1 && s <= i64::from(u32::MAX) => Some(s as u32),
        Some(s) => return Err(bad(format!("size must be 1 or more (pixels), got {s}"))),
    };
    let ttl = match a.expires_in {
        None => DEFAULT_TTL,
        Some(t) if t >= 1 && t as u64 <= MAX_TTL => t as u64,
        Some(t) => {
            return Err(bad(format!(
                "expires_in must be 1 to {MAX_TTL} seconds (a day), got {t}"
            )));
        }
    };
    if let Some(r) = &a.revision
        && !r.starts_with("blake3:")
    {
        return Err(bad(format!(
            "revision must be a VaultDB revision, \"blake3:<hex>\", got {r:?}"
        )));
    }
    Ok(crate::links::Grant {
        path: a.path.clone(),
        size,
        rev: a.revision.clone(),
        exp: now() + ttl,
    })
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ReadFileArgs {
    /// Vault-relative path of an image (PNG, JPEG, GIF or WebP).
    pub path: String,
    /// Longest side in pixels, rounded up to 128, 256, 512, 1024 or 2048
    /// (default 1024). An image already this small comes back as it is.
    pub size: Option<i64>,
    /// Only if the file is still at this revision.
    pub expected_revision: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ReadFileOut {
    pub path: String,
    /// The original file's revision.
    pub revision: String,
    /// Type of the bytes returned (a scaled image may change format).
    #[serde(rename = "type")]
    pub mime: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// False when the original is returned because it already fits.
    pub scaled: bool,
    /// The bytes, base64-encoded.
    pub content_base64: String,
}

/// The engine-thread half of `read_file`: check the path.
pub fn read_file_ref(v: &mut Vault, a: &ReadFileArgs) -> Res<FileRef> {
    Ok(v.file_ref(&a.path)?)
}

/// The rest of `read_file`, to run off the engine thread: read and scale.
pub fn read_file_finish(f: &FileRef, a: &ReadFileArgs) -> Res<(ReadFileOut, ScaledImage)> {
    let size = match a.size {
        None => DEFAULT_IMAGE_SIZE,
        Some(s) => u32::try_from(s).ok().filter(|&s| s > 0).ok_or_else(|| {
            bad(format!(
                "size must be a number of pixels (1 or more), got {s}"
            ))
        })?,
    };
    let not_image = |mime: &str| {
        bad(format!(
            "{:?} is {mime}, not an image read_file returns (PNG, JPEG, GIF, WebP): use read_note \
             for its details; programs can fetch its bytes from GET /files/<path>",
            f.path
        ))
    };
    let img = match f.scaled(size, a.expected_revision.as_deref()) {
        Err(Error::NotAnImage { mime, .. }) => return Err(not_image(&mime)),
        r => r?,
    };
    if !IMAGE_TYPES.contains(&img.mime.as_str()) {
        return Err(not_image(&img.mime));
    }
    use base64::Engine;
    let out = ReadFileOut {
        path: img.path.clone(),
        revision: img.revision.clone(),
        mime: img.mime.clone(),
        width: img.width,
        height: img.height,
        scaled: img.size.is_some(),
        content_base64: base64::engine::general_purpose::STANDARD.encode(&img.bytes),
    };
    Ok((out, img))
}

pub fn read_file(v: &mut Vault, a: ReadFileArgs) -> Res<ReadFileOut> {
    let f = read_file_ref(v, &a)?;
    Ok(read_file_finish(&f, &a)?.0)
}

/// The JSON API: run an operation by name on JSON arguments.
pub fn dispatch(v: &mut Vault, op: &str, args: Json) -> Res<Json> {
    fn run<A: for<'de> Deserialize<'de>, T: Serialize>(
        v: &mut Vault,
        args: Json,
        f: fn(&mut Vault, A) -> Res<T>,
    ) -> Res<Json> {
        let a: A =
            serde_json::from_value(args).map_err(|e| bad(format!("invalid arguments: {e}")))?;
        serde_json::to_value(f(v, a)?).map_err(|e| Failure {
            kind: Kind::Internal,
            message: e.to_string(),
        })
    }
    match op {
        "vault_info" => run(v, args, info),
        "query" => run(v, args, query),
        "changes" => run(v, args, changes),
        "search" => run(v, args, search),
        "grep" => run(v, args, grep),
        "read_note" => run(v, args, read_note),
        "read_notes" => run(v, args, read_notes),
        "read_file" => run(v, args, read_file),
        "update_properties" => run(v, args, update_properties),
        "edit_body" => run(v, args, edit_body),
        "create_note" => run(v, args, create_note),
        "replace_note" => run(v, args, replace_note),
        "move_note" => run(v, args, move_note),
        "delete_note" => run(v, args, delete_note),
        "batch" => run(v, args, batch),
        "attach_file" => run(v, args, attach_file),
        "replace_file" => run(v, args, replace_file),
        _ => Err(Failure {
            kind: Kind::NotFound,
            message: format!("no such operation: {op:?}"),
        }),
    }
}

/// Names served by [`dispatch`], for listings.
pub const OPERATIONS: &[&str] = &[
    "vault_info",
    "query",
    "changes",
    "search",
    "grep",
    "read_note",
    "read_notes",
    "read_file",
    "sign_url",
    "update_properties",
    "edit_body",
    "create_note",
    "replace_note",
    "move_note",
    "delete_note",
    "batch",
    "attach_file",
    "replace_file",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failures_name_the_conflict_copies_they_made() {
        let f = Failure {
            kind: Kind::Conflict,
            message: "conflict".into(),
        };
        assert_eq!(
            error_json(&f, Vec::new()),
            serde_json::json!({"error": {"kind": "conflict", "message": "conflict"}})
        );
        let copies = vec![
            ConflictCopy {
                path: "a.conflict.20261216T000000Z.md".into(),
                holds: Holds::Yours,
            },
            ConflictCopy {
                path: "a.conflict.20261216T000000Z-1.md".into(),
                holds: Holds::Other,
            },
        ];
        assert_eq!(
            error_json(&f, copies.clone()),
            serde_json::json!({"error": {
                "kind": "conflict",
                "message": "conflict",
                "conflict_copies": [
                    {"path": "a.conflict.20261216T000000Z.md", "content": "yours"},
                    {"path": "a.conflict.20261216T000000Z-1.md", "content": "other"},
                ],
            }})
        );
        let text = conflict_copies_text(&copies).unwrap();
        assert!(
            text.contains("\"a.conflict.20261216T000000Z.md\" (your content)"),
            "{text}"
        );
        assert!(conflict_copies_text(&[]).is_none());
    }
}
