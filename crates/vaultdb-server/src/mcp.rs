//! The MCP interface (D5): thin tools over [`crate::ops`]. Failures are tool
//! results with `isError` and a message saying what to do next.

use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock, Implementation, ServerCapabilities, ServerConfig};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::{Json, ServerHandler, tool, tool_handler, tool_router};

use crate::core::Handle;
use crate::log::Log;
use crate::ops::{self, Res};

const INSTRUCTIONS: &str = "\
VaultDB serves a folder of Markdown notes (an Obsidian-compatible vault) as a database. \
The files are the data; there is no fixed schema: frontmatter properties are discovered as \
they are used. Start with vault_info to see which properties, folders and tags exist. Use \
query (VaultDB SQL) for structured questions, search for words in the text, read_note to \
read one note, read_notes for several at once, read_file to see an image; grep only as a fallback, for regular expressions or exact punctuation. \
Prefer the specific tool or edit over a generic one even when a generic one (grep, text \
replacement, rewriting a note) would also work: the specific ones keep notes intact and \
need less text. Results may carry a `hint` when a specific tool would have served better; \
follow it in later calls. To see what a folder holds, query its notes with any summary-like property \
vault_info lists, e.g. SELECT path, summary FROM documents WHERE folder = 'Projects' OR folder LIKE \
'Projects/%' ORDER BY folder, path. To change notes: update_properties (frontmatter only, nothing else in the \
file changes), edit_body (set_task to tick a task by its text, append to add lines under a \
heading, replace_section, and replace_text only as a last resort; the rest of the note is \
kept), create_note, move_note to move or rename a note or folder (every link is updated; never \
copy and delete instead), delete_note (to the vault's trash), attach_file to add an image, PDF or other file at an exact path (optionally \
embedding it in a note), replace_file to give one a new version, and replace_note only to \
rewrite a whole note. Every change to an existing note needs the \
revision from read_note; a conflict means the note changed since: read it again before \
retrying. Paths are relative to the vault, like \"Projects/Alpha.md\".";

#[derive(Clone)]
pub struct VaultMcp {
    core: Handle,
    log: Log,
    /// Signs links to files; `None` over stdio, where no HTTP server runs.
    links: Option<std::sync::Arc<crate::links::Links>>,
    tool_router: ToolRouter<Self>,
}

fn who(ctx: &RequestContext<RoleServer>) -> String {
    let client = ctx
        .client_info()
        .map(|c| format!("{} {}", c.name, c.version))
        .unwrap_or_else(|| "?".into());
    let proto = ctx
        .protocol_version()
        .map(|p| p.to_string())
        .unwrap_or_else(|| "?".into());
    format!("client={client:?} protocol={proto}")
}

impl VaultMcp {
    fn note(&self, tool: &str, ctx: &RequestContext<RoleServer>, detail: &str) {
        self.log
            .line(&format!("[mcp] {tool} {} {detail}", who(ctx)));
    }

    async fn run<A: Send + 'static, T: Send + 'static>(
        &self,
        tool: &'static str,
        args: A,
        f: fn(&mut vaultdb_engine::Vault, A) -> Res<T>,
    ) -> Result<Json<T>, String> {
        let (result, copies) = self
            .core
            .call(move |v| {
                v.take_conflict_copies();
                let r = f(v, args);
                (r, v.take_conflict_copies())
            })
            .await;
        match result {
            Ok(t) => Ok(Json(t)),
            Err(e) => {
                self.log
                    .line(&format!("[mcp] {tool} failed: {}", e.message));
                let mut message = e.message;
                if let Some(t) = ops::conflict_copies_text(&copies) {
                    message = format!("{message} {t}");
                }
                Err(message)
            }
        }
    }
}

#[tool_router]
impl VaultMcp {
    pub fn new(core: Handle, log: Log, links: Option<std::sync::Arc<crate::links::Links>>) -> Self {
        Self {
            core,
            log,
            links,
            tool_router: Self::tool_router(),
        }
    }

    #[tool(
        description = "Make a link to a file of the vault that a browser can open without the \
                       server's token: for <img>, <video> or <audio> in a web page, or for the \
                       user to click. Any file: image, video, audio, PDF, note. With size, an \
                       image comes scaled down. The link only reads that one file and expires \
                       (default 1 hour, at most a day); with revision it serves only that \
                       version. Works with the HTTP server (vaultdb serve --port).",
        annotations(read_only_hint = true)
    )]
    async fn sign_url(
        &self,
        Parameters(a): Parameters<ops::SignUrlArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<Json<ops::SignUrlOut>, String> {
        self.note("sign_url", &ctx, &format!("{:?}", a.path));
        crate::sign_url(&self.core, self.links.as_deref(), a)
            .await
            .map(Json)
            .map_err(|e| {
                self.log
                    .line(&format!("[mcp] sign_url failed: {}", e.message));
                e.message
            })
    }

    #[tool(
        description = "Follow changes to the vault's files: notes and attachments created, \
                       modified, deleted or moved, by VaultDB (origin vaultdb) or by any other \
                       program (origin external), oldest first. Call once without since to get \
                       a cursor; later calls with since return what changed after it, and a \
                       new cursor. With wait (seconds, at most 60) the call waits for a change \
                       if there is none yet. reset means the cursor cannot be continued: read \
                       what you need again, then continue from the new cursor. folder limits \
                       it to one folder.",
        annotations(read_only_hint = true)
    )]
    async fn changes(
        &self,
        Parameters(a): Parameters<ops::ChangesArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<Json<ops::ChangesOut>, String> {
        self.note(
            "changes",
            &ctx,
            &format!(
                "since={:?} folder={:?} wait={:?}",
                a.since, a.folder, a.wait
            ),
        );
        crate::changes(&self.core, a).await.map(Json).map_err(|e| {
            self.log
                .line(&format!("[mcp] changes failed: {}", e.message));
            e.message
        })
    }

    #[tool(
        description = "Overview of the vault: number of notes, the folders with most notes, every \
                       frontmatter property (how many notes use it, its kinds, common values), \
                       common tags, unresolved links and conflict copies. Call this first.",
        annotations(read_only_hint = true)
    )]
    async fn vault_info(
        &self,
        ctx: RequestContext<RoleServer>,
    ) -> Result<Json<ops::InfoOut>, String> {
        self.note("vault_info", &ctx, "");
        self.run("vault_info", ops::InfoArgs {}, ops::info).await
    }

    #[tool(
        description = "Run one read-only SELECT in VaultDB SQL (SQLite syntax).\n\
            Relations (one row per…):\n\
            - documents (note): path, folder, basename, size, modified, revision, frontmatter \
            ('ok'|'none'|'error'), frontmatter_error, lines, properties (all as JSON). Every frontmatter property is also a column, by name; \
            quote names with spaces or dashes: \"due date\".\n\
            - properties (property, and list item): path, key, idx (position; NULL for the \
            property itself), value, kind (text|list|map|null).\n\
            - sections (heading): path, heading, level (0 = text before the first heading), \
            line_start, line_end.\n\
            - links (link): path, line, kind (wikilink|markdown|property), embed, target, \
            subpath, display, resolved (path or NULL), status \
            (resolved|unresolved|ambiguous|external). Backlinks: WHERE resolved = 'X.md'.\n\
            - tags (tag): path, tag (without #), source (frontmatter|inline), line.\n\
            - tasks (checkbox): path, line, status (' ', 'x', …), done, text.\n\
            - files (any file, notes and attachments): path, folder, name, ext, size, modified, \
            revision.\n\
            - conflicts (conflict copy): path, original, size, modified.\n\
            Property values are text, converted where the context is clear (compared with a \
            number, SUM/AVG, arithmetic). ORDER BY a property sorts by value: missing, then \
            numbers numerically, then text. Conversions: as_number(x), as_bool(x), as_date(x) \
            (ISO date or NULL). Lists and maps: contains(list, 'item'), get(map, 'key'), kind(x) \
            ('missing'|'null'|'text'|'list'|'map'). link_text(x) gives the target of a \
            [[wikilink]]. A missing property is NULL.\n\
            Example: SELECT path, status, due FROM documents WHERE type = 'project' AND \
            as_date(due) < '2027-01-01' AND contains(tags, 'urgent') ORDER BY due\n\
            Values with quotes in them: write ? in the SQL and give the values in params, \
            e.g. sql \"... WHERE title = ?\", params [\"Rock 'n' roll\"].",
        annotations(read_only_hint = true)
    )]
    async fn query(
        &self,
        Parameters(a): Parameters<ops::QueryArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<Json<ops::QueryOut>, String> {
        self.note("query", &ctx, &format!("{:?}", a.sql));
        self.run("query", a, ops::query).await
    }

    #[tool(
        description = "Full-text search over note titles, properties and text, in English and \
                       Spanish (word forms and accents are matched: 'bombillas' finds \
                       'bombilla'). Returns notes ranked by relevance with the best-matching \
                       section, its line range, a snippet, and where it matched (title, \
                       properties.<key>, text). Syntax: words (all must match), \
                       \"exact phrase\", a OR b, -excluded, prefix*. Identifiers, paths, \
                       IPs and flags can be searched as written (HDMI-A-1, \
                       ~/apps/influxd, 192.168.1.10, --mode). OR joins only its \
                       neighbours: `a b OR c` means a AND (b OR c). Set match \"any\" to find \
                       notes with any of the words. When no note matches every group, the \
                       result says so (partial: true, with each group's note count, other \
                       ways to write a group that matches nothing, and an \
                       explanation) and returns the closest notes, each listing what it \
                       misses: an empty or partial result does not mean the vault lacks the \
                       answer; try other words. Optional `where` restricts to notes matching \
                       a VaultDB SQL condition on documents.",
        annotations(read_only_hint = true)
    )]
    async fn search(
        &self,
        Parameters(a): Parameters<ops::SearchArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<Json<ops::SearchOut>, String> {
        self.note("search", &ctx, &format!("{:?}", a.query));
        self.run("search", a, ops::search).await
    }

    #[tool(
        description = "Fallback to search: find lines in the vault's notes that contain an \
                       exact substring, or match a regular expression (regex: true), read from \
                       the files. Use search first: it handles words, word forms, accents, \
                       both languages, identifiers, paths, IPs and flags, and ranks by \
                       relevance. Use grep only for what search cannot express: regular \
                       expressions, exact punctuation (\"foo(bar)\", \"a=b;c\"), or a \
                       substring inside a longer word. Case is ignored unless \
                       case_sensitive. Hits give path, section heading, line, and context \
                       lines with the match in [brackets], like search hits. Results are \
                       capped (limit); `truncated` and the counts say how many matches \
                       exist. Optional `where` restricts to notes matching a VaultDB SQL \
                       condition on documents.",
        annotations(read_only_hint = true)
    )]
    async fn grep(
        &self,
        Parameters(a): Parameters<ops::GrepArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<Json<ops::GrepOut>, String> {
        self.note("grep", &ctx, &format!("{:?}", a.pattern));
        self.run("grep", a, ops::grep).await
    }

    #[tool(
        description = "Read one note (or any text file of the vault): its full content, \
                       frontmatter included, its properties, and its revision. Keep the \
                       revision to change the note. With part \"body\", returns only the \
                       text after the frontmatter (as `body`) instead of `content`: never \
                       strip the frontmatter yourself, since a note's text can contain `---` \
                       lines too. Read the whole note before replace_note. For a file that \
                       is not text (an image, a PDF), returns its details instead: size, \
                       type, image size, the notes that embed it, and its revision.",
        annotations(read_only_hint = true)
    )]
    async fn read_note(
        &self,
        Parameters(a): Parameters<ops::ReadArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<Json<ops::NoteOut>, String> {
        self.note("read_note", &ctx, &format!("{:?}", a.path));
        self.run("read_note", a, ops::read_note).await
    }

    #[tool(
        description = "Read several notes in one call (at most 20 paths), each returned as \
                       read_note returns it: properties, revision, and the whole content, or \
                       with part \"body\" only the text after the frontmatter. Paths that \
                       cannot be read are listed under `errors`; the others are still \
                       returned. Use it to open the notes a search or query found.",
        annotations(read_only_hint = true)
    )]
    async fn read_notes(
        &self,
        Parameters(a): Parameters<ops::ReadNotesArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<Json<ops::NotesOut>, String> {
        self.note("read_notes", &ctx, &format!("{:?}", a.paths));
        self.run("read_notes", a, ops::read_notes).await
    }

    #[tool(
        description = "Look at an image of the vault (PNG, JPEG, GIF, WebP): returns the \
                       image itself, scaled so its longer side is at most `size` pixels \
                       (128, 256, 512, 1024 or 2048; default 1024; a smaller image comes \
                       back as it is), with its revision and dimensions. Ask for a small \
                       size first and a larger one only if details matter. For other files \
                       (PDF, SVG, ...) use read_note, which gives their details.",
        annotations(read_only_hint = true)
    )]
    async fn read_file(
        &self,
        Parameters(a): Parameters<ops::ReadFileArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, String> {
        self.note(
            "read_file",
            &ctx,
            &format!("{:?} size={:?}", a.path, a.size),
        );
        let fail = |e: ops::Failure| {
            self.log
                .line(&format!("[mcp] read_file failed: {}", e.message));
            e.message
        };
        let (a, file) = self
            .core
            .call(move |v| ops::read_file_ref(v, &a).map(|f| (a, f)))
            .await
            .map_err(fail)?;
        let (mut out, _) = crate::off_thread(move || ops::read_file_finish(&file, &a))
            .await
            .map_err(fail)?;
        let data = std::mem::take(&mut out.content_base64);
        let mut details = serde_json::to_value(&out).map_err(|e| e.to_string())?;
        if let Some(m) = details.as_object_mut() {
            m.remove("content_base64");
        }
        Ok(CallToolResult::success(vec![
            ContentBlock::image(data, out.mime.clone()),
            ContentBlock::text(details.to_string()),
        ]))
    }

    #[tool(
        description = "Set and/or remove frontmatter properties of a note. Nothing else in the \
                       file changes (comments, order and formatting are kept). Needs the \
                       revision from read_note; if the note changed since, nothing is written \
                       and the call fails with a conflict. Returns the new revision.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true
        )
    )]
    async fn update_properties(
        &self,
        Parameters(a): Parameters<ops::UpdateArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<Json<ops::WrittenOut>, String> {
        self.note("update_properties", &ctx, &format!("{:?}", a.path));
        self.run("update_properties", a, ops::update_properties)
            .await
    }

    #[tool(
        description = "Change part of a note's body without rewriting the rest. Use the \
                       edit that says what you mean: set_task ticks or unticks a task found \
                       by its text (no line numbers needed); append adds lines at the end of \
                       a section (by heading) or of the note; replace_section replaces the \
                       text under a heading. replace_text (exact text that occurs once) is \
                       the last resort, for changes inside a sentence. Several edits go in \
                       one call and are applied together; line numbers and headings refer \
                       to the note as read. Frontmatter is never changed (use \
                       update_properties). Needs the revision from read_note; if the note \
                       changed since, nothing is written and the call fails with a \
                       conflict. Returns the new revision, the lines each edit wrote, and \
                       hints when a more specific edit would have been better.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false
        )
    )]
    async fn edit_body(
        &self,
        Parameters(a): Parameters<ops::EditBodyArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<Json<ops::EditBodyOut>, String> {
        self.note("edit_body", &ctx, &format!("{:?}", a.path));
        self.run("edit_body", a, ops::edit_body).await
    }

    #[tool(
        description = "Create a new note with optional frontmatter properties and body. Fails if \
                       the file exists (it is never replaced). Folders are created as needed.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false
        )
    )]
    async fn create_note(
        &self,
        Parameters(a): Parameters<ops::CreateArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<Json<ops::WrittenOut>, String> {
        self.note("create_note", &ctx, &format!("{:?}", a.path));
        self.run("create_note", a, ops::create_note).await
    }

    #[tool(
        description = "Replace the whole content of a note. Prefer update_properties for \
                       frontmatter changes and edit_body for changes inside the body. Needs the \
                       revision from read_note; if the note changed since, nothing is written and the call fails with a conflict.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = true
        )
    )]
    async fn replace_note(
        &self,
        Parameters(a): Parameters<ops::ReplaceArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<Json<ops::WrittenOut>, String> {
        self.note("replace_note", &ctx, &format!("{:?}", a.path));
        self.run("replace_note", a, ops::replace_note).await
    }

    #[tool(
        description = "Move or rename a note, an attachment or a whole folder and update \
                       every link to what moved, in one change: wikilinks, Markdown links and links in \
                       properties keep their form, heading and display text. Use this \
                       instead of creating a copy and deleting the original. new_path is \
                       the new path of what moves: a note keeps its extension, and a note \
                       given an existing folder (or a path ending in \"/\") goes into it \
                       with its name; a folder's new_path is always the folder's own new \
                       path. If a link \
                       cannot be rewritten exactly, nothing is moved and the call lists \
                       those links. Returns the notes whose links changed, and \
                       other_mentions: lines that name the old note in plain text, which \
                       are not links and were not changed.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false
        )
    )]
    async fn move_note(
        &self,
        Parameters(a): Parameters<ops::MoveArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<Json<ops::MoveOut>, String> {
        self.note(
            "move_note",
            &ctx,
            &format!("{:?} -> {:?}", a.path, a.new_path),
        );
        self.run("move_note", a, ops::move_note).await
    }

    #[tool(
        description = "Delete a note, an attachment or a folder by moving it to the vault's \
                       .trash folder, where Obsidian can restore it. permanent: true deletes \
                       a file for good; use that only when the user asks. Links to it are not changed: \
                       the result lists the notes that still link to it.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false
        )
    )]
    async fn delete_note(
        &self,
        Parameters(a): Parameters<ops::DeleteArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<Json<ops::DeleteOut>, String> {
        self.note("delete_note", &ctx, &format!("{:?}", a.path));
        self.run("delete_note", a, ops::delete_note).await
    }

    #[tool(
        description = "Make several changes to notes as one: all of them, or none. Use it \
                       when changes belong together (a note and the notes that refer to \
                       it, a reorganization, the same property fixed in many notes), so a \
                       failure never leaves half of them done. Each step is the arguments \
                       of update_properties, edit_body, create_note, replace_note or \
                       delete_note, plus \"op\" naming it; at most 1000 steps. Steps run in \
                       order, and a step sees a note as the earlier steps left it. The first \
                       step that changes an existing note needs its revision from \
                       read_note. If any step cannot be made, or a note changed since it \
                       was read, nothing is written and the error names the step. Returns \
                       each file's new revision.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false
        )
    )]
    async fn batch(
        &self,
        Parameters(a): Parameters<ops::BatchArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<Json<ops::BatchOut>, String> {
        let paths: Vec<String> = a
            .steps
            .iter()
            .take(3)
            .map(|s| format!("{:?}", s.path()))
            .collect();
        let more = if a.steps.len() > 3 { ", …" } else { "" };
        self.note(
            "batch",
            &ctx,
            &format!("{} step(s): {}{more}", a.steps.len(), paths.join(", ")),
        );
        self.run("batch", a, ops::batch).await
    }

    #[tool(
        description = "Add a binary file (image, PDF, audio, ...) to the vault at exactly the \
                       path given, name and extension included; it never replaces an \
                       existing file. Send the bytes base64-encoded in content_base64 (at \
                       most 16 MB); never put base64 into a note. The content must match \
                       the extension. With embed_in (a note) and note_revision, the same \
                       change also adds ![[file]] to that note, at the end or under \
                       heading. Returns the file's revision.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false
        )
    )]
    async fn attach_file(
        &self,
        Parameters(a): Parameters<ops::AttachArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<Json<ops::AttachOut>, String> {
        self.note(
            "attach_file",
            &ctx,
            &format!("{:?} ({} base64 chars)", a.path, a.content_base64.len()),
        );
        self.run("attach_file", a, ops::attach_file).await
    }

    #[tool(
        description = "Give an attachment (image, PDF, ...) a new version: same path, same \
                       type, new bytes (base64, at most 16 MB). Needs its revision (from \
                       read_note or attach_file); if it changed since, nothing is written. \
                       The old version is kept in the vault's .trash folder. Links and \
                       embeds stay as they are; the result lists the notes that show it. \
                       To change its name or folder, use move_note; to remove it, \
                       delete_note.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false
        )
    )]
    async fn replace_file(
        &self,
        Parameters(a): Parameters<ops::ReplaceFileArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<Json<ops::ReplaceFileOut>, String> {
        self.note("replace_file", &ctx, &format!("{:?}", a.path));
        self.run("replace_file", a, ops::replace_file).await
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for VaultMcp {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("vaultdb", env!("CARGO_PKG_VERSION")))
            .with_instructions(INSTRUCTIONS)
    }
}
