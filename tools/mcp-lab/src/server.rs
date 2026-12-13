//! The MCP interface: four tools over the shared core.

use std::io::Write;
use std::sync::{Arc, Mutex};

use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{Implementation, ServerCapabilities, ServerConfig};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::{Json, ServerHandler, tool, tool_handler, tool_router};
use schemars::JsonSchema;
use serde::Deserialize;

use crate::core::{Handle, Note, QueryResult, VaultInfo, Written};

/// Where interface events are logged (a file, or stderr).
pub type Log = Arc<Mutex<Box<dyn Write + Send>>>;

pub fn log(log: &Log, line: &str) {
    let mut w = log.lock().unwrap();
    let _ = writeln!(w, "{line}");
    let _ = w.flush();
}

const INSTRUCTIONS: &str = "\
VaultDB serves a Markdown vault (Obsidian-compatible) as a database. The files are \
the data; there is no fixed schema. Start with vault_info to see which frontmatter \
properties exist, then use query (VaultDB SQL) to find notes, read_note to read one, \
and set_property to change a property. Writes need the revision returned by \
read_note; a conflict means the note changed: read it again before retrying.";

#[derive(Deserialize, JsonSchema)]
pub struct QueryArgs {
    /// A single SELECT in VaultDB SQL.
    pub sql: String,
    /// Maximum rows returned (default 100, at most 1000).
    pub limit: Option<i64>,
}

#[derive(Deserialize, JsonSchema)]
pub struct ReadArgs {
    /// Vault-relative path, e.g. "Inventory/USB-C Adapter.md".
    pub path: String,
}

#[derive(Deserialize, JsonSchema)]
pub struct SetPropertyArgs {
    /// Vault-relative path of the note.
    pub path: String,
    /// Property name. Created if missing.
    pub key: String,
    /// New value as JSON: a number, boolean, string, list, object, or null (empty).
    /// It is written as YAML of the same type: 9 → `9`, "9" → `"9"`, true → `true`,
    /// ["a", "b"] → a block list.
    pub value: serde_json::Value,
    /// The revision from read_note. The write fails if the note changed since.
    pub expected_revision: String,
}

#[derive(Clone)]
pub struct VaultMcp {
    core: Handle,
    log: Log,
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

#[tool_router]
impl VaultMcp {
    pub fn new(core: Handle, log: Log) -> Self {
        Self {
            core,
            log,
            tool_router: Self::tool_router(),
        }
    }

    fn note(&self, tool: &str, ctx: &RequestContext<RoleServer>, detail: &str) {
        log(&self.log, &format!("[tool] {tool} {} {detail}", who(ctx)));
    }

    #[tool(
        description = "Overview of the vault: number of notes, folders, and every frontmatter \
                       property with how many notes use it, its kinds and example values. \
                       Call this first to learn what can be queried.",
        annotations(read_only_hint = true)
    )]
    async fn vault_info(&self, ctx: RequestContext<RoleServer>) -> Result<Json<VaultInfo>, String> {
        self.note("vault_info", &ctx, "");
        self.core.call(|c| c.info()).await.map(Json)
    }

    #[tool(
        description = "Run a read-only VaultDB SQL query (one SELECT).\n\
            Relations:\n\
            - documents: one row per note. System columns: path, folder, basename, size, mtime, \
            fm_status ('ok'|'none'|'error'). Every frontmatter property is also a column, by \
            name (quote names with spaces or dashes: \"purchase date\").\n\
            - properties(path, key, idx, value, kind): one row per property, plus one per list \
            item (idx = position; idx IS NULL for the property itself). kind: text|list|map|null.\n\
            Values are text; they are converted where the context is clear (compared with a \
            number, SUM/AVG, arithmetic). Explicit conversions: as_number(x), as_bool(x), \
            as_date(x) (ISO date or NULL), as_resistance(x, 'ohm'|'kohm'|'Mohm'). Lists and maps: \
            contains(list, 'item'), get(map, 'key'), kind(x) ('missing'|'null'|'text'|'list'|'map'). \
            link_text(x) extracts the target of a [[wikilink]]. A missing property is NULL.\n\
            Example: SELECT path, name, quantity FROM documents WHERE type = 'inventory-item' \
            AND quantity > 1 AND contains(tags, 'usb-c') ORDER BY name",
        annotations(read_only_hint = true)
    )]
    async fn query(
        &self,
        Parameters(a): Parameters<QueryArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<Json<QueryResult>, String> {
        self.note("query", &ctx, &format!("{:?}", a.sql));
        let limit = a.limit.unwrap_or(100).clamp(1, 1000) as usize;
        self.core
            .call(move |c| c.query(&a.sql, limit))
            .await
            .map(Json)
    }

    #[tool(
        description = "Read one note: its full Markdown text (frontmatter included) and its \
                       revision. Keep the revision to modify the note.",
        annotations(read_only_hint = true)
    )]
    async fn read_note(
        &self,
        Parameters(a): Parameters<ReadArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<Json<Note>, String> {
        self.note("read_note", &ctx, &format!("{:?}", a.path));
        self.core.call(move |c| c.read(&a.path)).await.map(Json)
    }

    #[tool(
        description = "Set one frontmatter property of a note, changing nothing else in the file \
                       (comments, order and formatting are kept). Requires the revision from \
                       read_note; fails with a conflict if the note changed since, and nothing is \
                       written. Returns the new revision.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true
        )
    )]
    async fn set_property(
        &self,
        Parameters(a): Parameters<SetPropertyArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<Json<Written>, String> {
        self.note(
            "set_property",
            &ctx,
            &format!("{:?} {}={}", a.path, a.key, a.value),
        );
        let r = self
            .core
            .call(move |c| c.set_property(&a.path, &a.key, &a.value, &a.expected_revision))
            .await;
        if let Err(e) = &r {
            log(&self.log, &format!("[tool] set_property failed: {e}"));
        }
        r.map(Json)
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for VaultMcp {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(
                "vaultdb-mcp-lab",
                env!("CARGO_PKG_VERSION"),
            ))
            .with_instructions(INSTRUCTIONS)
    }
}
