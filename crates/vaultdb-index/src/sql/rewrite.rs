//! VaultDB SQL -> engine SQL.
//!
//! Users query the virtual relations as if every property were a column:
//!
//! ```sql
//! SELECT name, location FROM documents WHERE type = 'inventory-item' AND quantity > 1
//! ```
//!
//! The rewriter:
//! 1. accepts a single read-only `SELECT` (anything else is refused),
//! 2. turns property identifiers into JSON lookups (`props ->> '$."quantity"'`);
//!    system columns (`path`, `folder`, ...) and SELECT aliases are left alone,
//! 3. applies *implicit late typing* where the context is unambiguous: a property
//!    compared with a number, used in arithmetic, `BETWEEN` numbers, `IN` a list of
//!    numbers, or inside `SUM`/`AVG`, is wrapped in `as_number(...)`; compared with
//!    `TRUE`/`FALSE`, in `as_bool(...)`,
//! 4. passes a property to the JSON-aware functions (`contains`, `kind`, `get`) as
//!    a JSON fragment (`props -> '$."tags"'`), so lists and strings stay distinct.
//! 5. sorts untyped values by value, not by text: an `ORDER BY` on a property (or
//!    on `properties.value`) becomes three keys, so each value is placed by what
//!    it is, without knowing the property's type: missing values, then numbers
//!    in numeric order, then other text in text order (`DESC` reverses all of
//!    it). `950` sorts before `1200`; an explicit `as_number(...)` or
//!    `as_date(...)` is left alone.
//!
//! The output uses only `->`/`->>`, which SQLite and DuckDB both support, so the
//! rewritten SQL is the same for both engines.

use sqlparser::ast::{
    BinaryOperator, Expr, FunctionArg, FunctionArgExpr, FunctionArguments, Ident, InTarget,
    OrderByExpr, OrderByKind, Query, SelectItem, SetExpr, Statement, TableFactor, UnaryOperator,
    Value, VisitMut, VisitorMut, visit_expressions_mut,
};
use sqlparser::dialect::GenericDialect;
use sqlparser::parser::Parser;
use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;

/// Built-in columns of each relation (the schema in `schema.rs`). `documents`
/// must come first. Any other identifier used with `documents` is a property.
pub const RELATIONS: &[(&str, &[&str])] = &[
    (
        "documents",
        &[
            "path",
            "folder",
            "basename",
            "size",
            "modified",
            "revision",
            "fm_status",
            "fm_error",
            "lines",
            "props",
        ],
    ),
    (
        "files",
        &[
            "path", "folder", "name", "ext", "size", "modified", "revision",
        ],
    ),
    ("properties", &["path", "key", "idx", "value", "kind"]),
    (
        "sections",
        &["path", "heading", "level", "line_start", "line_end"],
    ),
    (
        "links",
        &[
            "path", "line", "kind", "embed", "target", "subpath", "display", "resolved", "status",
        ],
    ),
    ("tags", &["path", "tag", "source", "line"]),
    ("tasks", &["path", "line", "status", "done", "text"]),
    ("conflicts", &["path", "original", "size", "modified"]),
];

const JSON_FUNCS: &[&str] = &["contains", "kind", "get"];
const NUMERIC_AGGS: &[&str] = &["sum", "avg", "total"];

#[derive(Default)]
struct Scope {
    /// alias (or table name) -> relation
    tables: HashMap<String, String>,
    select_aliases: HashSet<String>,
}

impl VisitorMut for Scope {
    type Break = String;

    fn pre_visit_table_factor(&mut self, tf: &mut TableFactor) -> ControlFlow<String> {
        if let TableFactor::Table { name, alias, .. } = tf {
            let rel = name.to_string().to_lowercase();
            let key = alias.as_ref().map_or(rel.clone(), |a| a.name.value.clone());
            self.tables.insert(key, rel);
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_query(&mut self, q: &mut sqlparser::ast::Query) -> ControlFlow<String> {
        if let SetExpr::Select(s) = q.body.as_mut() {
            for item in &s.projection {
                if let SelectItem::ExprWithAlias { alias, .. } = item {
                    self.select_aliases.insert(alias.value.clone());
                }
            }
        }
        ControlFlow::Continue(())
    }
}

impl Scope {
    fn doc_aliases(&self) -> Vec<&str> {
        self.tables
            .iter()
            .filter(|(_, r)| *r == "documents")
            .map(|(a, _)| a.as_str())
            .collect()
    }

    fn is_system(&self, col: &str) -> bool {
        let col = col.to_lowercase();
        self.tables.values().any(|rel| {
            RELATIONS
                .iter()
                .any(|(name, cols)| name == rel && cols.contains(&col.as_str()))
        })
    }

    /// If `e` names a property, return (table qualifier, property key).
    fn property(&self, e: &Expr) -> Result<Option<(Option<String>, String)>, String> {
        match e {
            Expr::Identifier(id) => {
                if self.is_system(&id.value) || self.select_aliases.contains(&id.value) {
                    return Ok(None);
                }
                match self.doc_aliases().len() {
                    0 => Ok(None),
                    1 => Ok(Some((None, id.value.clone()))),
                    _ => Err(format!(
                        "property {} is ambiguous: qualify it with a table alias",
                        id.value
                    )),
                }
            }
            Expr::CompoundIdentifier(parts) if parts.len() == 2 => {
                let (t, c) = (&parts[0].value, &parts[1].value);
                let is_doc = self.tables.get(t).is_some_and(|r| r == "documents");
                let system = RELATIONS[0].1.contains(&c.to_lowercase().as_str());
                Ok((is_doc && !system).then(|| (Some(t.clone()), c.clone())))
            }
            _ => Ok(None),
        }
    }
}

/// Is `e` an untyped value: a property, or the `value` column of `properties`?
fn untyped(scope: &Scope, e: &Expr) -> Result<bool, String> {
    if scope.property(e)?.is_some() {
        return Ok(true);
    }
    Ok(match e {
        Expr::Identifier(id) => {
            id.value.eq_ignore_ascii_case("value")
                && !scope.select_aliases.contains(&id.value)
                && scope.tables.values().any(|r| r == "properties")
        }
        Expr::CompoundIdentifier(p) if p.len() == 2 => {
            p[1].value.eq_ignore_ascii_case("value")
                && scope
                    .tables
                    .get(&p[0].value)
                    .is_some_and(|r| r == "properties")
        }
        _ => false,
    })
}

/// What an ORDER BY item sorts on, if it is an untyped value: the item itself,
/// a SELECT alias of one, or a position (`ORDER BY 2`) naming one.
fn sort_target(scope: &Scope, projection: &[SelectItem], e: &Expr) -> Result<Option<Expr>, String> {
    if untyped(scope, e)? {
        return Ok(Some(e.clone()));
    }
    let item = match e {
        Expr::Value(v) => match &v.value {
            Value::Number(n, _) => n
                .parse::<usize>()
                .ok()
                .and_then(|i| i.checked_sub(1))
                .and_then(|i| projection.get(i)),
            _ => None,
        },
        Expr::Identifier(id) => projection.iter().find(
            |it| matches!(it, SelectItem::ExprWithAlias { alias, .. } if alias.value == id.value),
        ),
        _ => None,
    };
    let inner = match item {
        Some(SelectItem::UnnamedExpr(x)) | Some(SelectItem::ExprWithAlias { expr: x, .. }) => x,
        _ => return Ok(None),
    };
    Ok(untyped(scope, inner)?.then(|| inner.clone()))
}

/// The three sort keys for an untyped value `x`.
fn sort_keys(x: &Expr, item: &OrderByExpr) -> Vec<OrderByExpr> {
    let class = parse_expr(&format!(
        "CASE WHEN {x} IS NULL THEN 0 WHEN as_number({x}) IS NOT NULL THEN 1 ELSE 2 END"
    ));
    [class, call("as_number", x.clone()), x.clone()]
        .into_iter()
        .map(|expr| OrderByExpr {
            expr,
            options: item.options.clone(),
            with_fill: item.with_fill.clone(),
        })
        .collect()
}

struct SortByValue<'a> {
    scope: &'a Scope,
}

impl VisitorMut for SortByValue<'_> {
    type Break = String;

    fn pre_visit_query(&mut self, q: &mut Query) -> ControlFlow<String> {
        // Only a plain SELECT: the ORDER BY of a UNION refers to result columns.
        let SetExpr::Select(select) = q.body.as_ref() else {
            return ControlFlow::Continue(());
        };
        let Some(ob) = q.order_by.as_mut() else {
            return ControlFlow::Continue(());
        };
        let OrderByKind::Expressions(items) = &mut ob.kind else {
            return ControlFlow::Continue(());
        };
        let mut out = Vec::with_capacity(items.len());
        for item in items.drain(..) {
            match sort_target(self.scope, &select.projection, &item.expr) {
                Ok(Some(x)) => out.extend(sort_keys(&x, &item)),
                Ok(None) => out.push(item),
                Err(e) => return ControlFlow::Break(e),
            }
        }
        *items = out;
        ControlFlow::Continue(())
    }
}

fn parse_expr(sql: &str) -> Expr {
    Parser::new(&GenericDialect)
        .try_with_sql(sql)
        .and_then(|mut p| p.parse_expr())
        .expect("valid snippet")
}

fn json_path(key: &str) -> Result<String, String> {
    if key.contains('"') || key.contains('\'') || key.contains('\\') {
        return Err(format!(
            "property names with quotes are not supported yet: {key}"
        ));
    }
    Ok(format!("'$.\"{key}\"'"))
}

fn access(qual: &Option<String>, key: &str, op: &str) -> Result<Expr, String> {
    let col = match qual {
        Some(t) => format!("\"{t}\".props"),
        None => "props".to_string(),
    };
    Ok(parse_expr(&format!("{col} {op} {}", json_path(key)?)))
}

fn call(name: &str, arg: Expr) -> Expr {
    let mut f = parse_expr(&format!("{name}(x)"));
    if let Expr::Function(func) = &mut f
        && let FunctionArguments::List(l) = &mut func.args
    {
        l.args[0] = FunctionArg::Unnamed(FunctionArgExpr::Expr(arg));
    }
    f
}

fn is_number(e: &Expr) -> bool {
    match e {
        Expr::Value(v) => matches!(v.value, Value::Number(..)),
        Expr::UnaryOp {
            op: UnaryOperator::Minus | UnaryOperator::Plus,
            expr,
        } => is_number(expr),
        Expr::Nested(e) => is_number(e),
        Expr::Function(f) => {
            let n = f.name.to_string().to_lowercase();
            matches!(
                n.as_str(),
                "as_number" | "as_resistance" | "count" | "sum" | "avg" | "abs" | "round"
            )
        }
        Expr::BinaryOp { op, .. } => is_arith(op),
        _ => false,
    }
}

fn is_bool(e: &Expr) -> bool {
    matches!(e, Expr::Value(v) if matches!(v.value, Value::Boolean(_)))
}

fn is_arith(op: &BinaryOperator) -> bool {
    use BinaryOperator::*;
    matches!(op, Plus | Minus | Multiply | Divide | Modulo)
}

fn is_cmp(op: &BinaryOperator) -> bool {
    use BinaryOperator::*;
    matches!(op, Eq | NotEq | Lt | LtEq | Gt | GtEq)
}

fn func_args(f: &mut sqlparser::ast::Function) -> Vec<&mut Expr> {
    match &mut f.args {
        FunctionArguments::List(l) => l
            .args
            .iter_mut()
            .filter_map(|a| match a {
                FunctionArg::Unnamed(FunctionArgExpr::Expr(e)) => Some(e),
                _ => None,
            })
            .collect(),
        _ => vec![],
    }
}

/// Rewrite one VaultDB SQL query into engine SQL.
pub fn rewrite(sql: &str) -> Result<String, String> {
    let mut stmts = Parser::parse_sql(&GenericDialect, sql).map_err(|e| e.to_string())?;
    if stmts.len() != 1 {
        return Err("exactly one statement expected".into());
    }
    if !matches!(stmts[0], Statement::Query(_)) {
        return Err("only SELECT queries are allowed".into());
    }
    // Result column names: remember what the user wrote for each unaliased
    // top-level SELECT item, to name the column after it once rewritten.
    let names: Vec<Option<(String, String)>> = top_projection(&mut stmts[0])
        .map(|p| {
            p.iter()
                .map(|item| match item {
                    SelectItem::UnnamedExpr(e) => Some((
                        e.to_string(),
                        match e {
                            Expr::Identifier(id) => id.value.clone(),
                            Expr::CompoundIdentifier(ids) => {
                                ids.last().map_or(e.to_string(), |i| i.value.clone())
                            }
                            _ => e.to_string(),
                        },
                    )),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();
    let mut scope = Scope::default();
    if let ControlFlow::Break(e) = stmts.visit(&mut scope) {
        return Err(e);
    }
    // Unknown base tables (and CTE names) get no special treatment: the engine
    // rejects tables that do not exist.

    // Pass 0: ORDER BY on untyped values sorts by value (before the passes
    // below, which then rewrite the property references it introduces).
    if let ControlFlow::Break(e) = stmts.visit(&mut SortByValue { scope: &scope }) {
        return Err(e);
    }

    // Pass 1: implicit typing and JSON-context arguments. Identifiers are not yet
    // replaced, so properties are still recognisable here.
    let mut err = None;
    let _ = visit_expressions_mut(&mut stmts, |e| {
        let r = (|| -> Result<(), String> {
            match e {
                Expr::BinaryOp { left, op, right } => {
                    let num = is_arith(op) || (is_cmp(op) && (is_number(left) || is_number(right)));
                    let boolean = is_cmp(op) && (is_bool(left) || is_bool(right));
                    for side in [left, right] {
                        if scope.property(side)?.is_some() {
                            if num {
                                **side = call("as_number", (**side).clone());
                            } else if boolean {
                                **side = call("as_bool", (**side).clone());
                            }
                        }
                    }
                }
                Expr::Between {
                    expr, low, high, ..
                } if is_number(low) && is_number(high) => {
                    if scope.property(expr)?.is_some() {
                        **expr = call("as_number", (**expr).clone());
                    }
                }
                Expr::In {
                    expr,
                    target: InTarget::List(list),
                    ..
                } if !list.is_empty() && list.iter().all(is_number) => {
                    if scope.property(expr)?.is_some() {
                        **expr = call("as_number", (**expr).clone());
                    }
                }
                Expr::Function(f) => {
                    let name = f.name.to_string().to_lowercase();
                    if NUMERIC_AGGS.contains(&name.as_str()) {
                        for a in func_args(f) {
                            if scope.property(a)?.is_some() {
                                *a = call("as_number", a.clone());
                            }
                        }
                    } else if JSON_FUNCS.contains(&name.as_str())
                        && let Some(a) = func_args(f).into_iter().next()
                    {
                        if let Some((q, k)) = scope.property(a)? {
                            *a = access(&q, &k, "->")?;
                        }
                        if name == "kind" {
                            // DuckDB never passes NULL into a scalar function, so make
                            // "missing" an explicit value both engines see.
                            // (DuckDB types `->` results as JSON, where '' is invalid,
                            // so cast to text first.)
                            *a = parse_expr(&format!("coalesce(CAST({a} AS VARCHAR), '')"));
                        }
                    }
                }
                _ => {}
            }
            Ok(())
        })();
        if let Err(m) = r {
            err = Some(m);
            return ControlFlow::Break(());
        }
        ControlFlow::Continue(())
    });
    if let Some(m) = err {
        return Err(m);
    }

    // Pass 2: remaining property identifiers become text lookups.
    let mut err = None;
    let _ = visit_expressions_mut(&mut stmts, |e| {
        match scope.property(e) {
            Ok(Some((q, k))) => match access(&q, &k, "->>") {
                Ok(x) => *e = x,
                Err(m) => {
                    err = Some(m);
                    return ControlFlow::Break(());
                }
            },
            Ok(None) => {}
            Err(m) => {
                err = Some(m);
                return ControlFlow::Break(());
            }
        }
        ControlFlow::Continue(())
    });
    if let Some(m) = err {
        return Err(m);
    }
    if let Some(p) = top_projection(&mut stmts[0]) {
        for (item, name) in p.iter_mut().zip(names) {
            if let (SelectItem::UnnamedExpr(e), Some((original, name))) = (&*item, name)
                && e.to_string() != original
            {
                *item = SelectItem::ExprWithAlias {
                    expr: e.clone(),
                    alias: Ident::with_quote('"', name),
                };
            }
        }
    }
    Ok(stmts[0].to_string())
}

/// The projection of a plain top-level SELECT (not UNION etc.).
fn top_projection(stmt: &mut Statement) -> Option<&mut Vec<SelectItem>> {
    match stmt {
        Statement::Query(q) => match q.body.as_mut() {
            SetExpr::Select(s) => Some(&mut s.projection),
            _ => None,
        },
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::rewrite;

    #[test]
    fn result_columns_named_after_what_was_written() {
        let out = rewrite(
            "SELECT path, location, SUM(quantity), d.name, kind(tags) AS k FROM documents d GROUP BY path, location, d.name, tags",
        )
        .unwrap();
        let select = out.split(" FROM ").next().unwrap();
        assert!(select.starts_with("SELECT path, "), "{select}"); // system column untouched
        assert!(select.contains(" AS \"location\""), "{select}");
        assert!(select.contains(" AS \"SUM(quantity)\""), "{select}");
        assert!(select.contains(" AS \"name\""), "{select}");
        assert!(select.ends_with(" AS k"), "{select}"); // user alias kept
    }

    #[test]
    fn properties_and_late_typing() {
        let out = rewrite(
            "SELECT name, quantity FROM documents WHERE type = 'inventory-item' AND quantity > 1",
        )
        .unwrap();
        assert_eq!(
            out,
            "SELECT props ->> '$.\"name\"' AS \"name\", props ->> '$.\"quantity\"' AS \"quantity\" FROM documents \
             WHERE props ->> '$.\"type\"' = 'inventory-item' AND as_number(props ->> '$.\"quantity\"') > 1"
        );
    }

    #[test]
    fn system_columns_and_aliases_untouched() {
        // `f` is an alias, not a property named "f". (Ordering by an alias of a
        // property sorts by value: see order_by_untyped_values_sorts_by_value.)
        let out =
            rewrite("SELECT path, folder AS f, name AS n FROM documents WHERE f <> '' ORDER BY f")
                .unwrap();
        assert_eq!(
            out,
            "SELECT path, folder AS f, props ->> '$.\"name\"' AS n FROM documents WHERE f <> '' ORDER BY f"
        );
    }

    #[test]
    fn aggregates_json_functions_and_joins() {
        let out =
            rewrite("SELECT location, SUM(quantity) FROM documents GROUP BY location").unwrap();
        assert!(
            out.contains("SUM(as_number(props ->> '$.\"quantity\"'))"),
            "{out}"
        );
        let out = rewrite("SELECT path FROM documents WHERE contains(tags, 'usb-c')").unwrap();
        assert!(
            out.contains("contains(props -> '$.\"tags\"', 'usb-c')"),
            "{out}"
        );
        let out = rewrite("SELECT d.name, l.room FROM documents d JOIN documents l ON l.basename = link_text(d.location)").unwrap();
        assert!(
            out.contains("\"l\".props ->> '$.\"room\"'")
                && out.contains("link_text(\"d\".props ->> '$.\"location\"')"),
            "{out}"
        );
        assert!(rewrite("SELECT name FROM documents a, documents b").is_err());
    }

    #[test]
    fn order_by_untyped_values_sorts_by_value() {
        let key = |x: &str, dir: &str| {
            format!(
                "CASE WHEN {x} IS NULL THEN 0 WHEN as_number({x}) IS NOT NULL THEN 1 ELSE 2 END{dir}, as_number({x}){dir}, {x}{dir}"
            )
        };
        let budget = "props ->> '$.\"budget\"'";
        assert_eq!(
            rewrite("SELECT basename FROM documents ORDER BY budget DESC, path").unwrap(),
            format!(
                "SELECT basename FROM documents ORDER BY {}, path",
                key(budget, " DESC")
            )
        );
        // Positions and aliases that name a property; properties.value.
        assert_eq!(
            rewrite("SELECT basename, budget AS b FROM documents ORDER BY 2").unwrap(),
            format!(
                "SELECT basename, {budget} AS b FROM documents ORDER BY {}",
                key(budget, "")
            )
        );
        assert!(
            rewrite("SELECT budget AS b FROM documents ORDER BY b")
                .unwrap()
                .ends_with(&key(budget, ""))
        );
        assert!(
            rewrite("SELECT p.value FROM properties AS p ORDER BY p.value")
                .unwrap()
                .ends_with(&key("p.value", ""))
        );
        // Explicit typing, system columns, other positions: untouched.
        for sql in [
            "SELECT path FROM documents ORDER BY as_date(due)",
            "SELECT path FROM documents ORDER BY size DESC",
            "SELECT path, size FROM documents ORDER BY 2",
            "SELECT tag, count(*) AS n FROM tags GROUP BY tag ORDER BY n DESC",
        ] {
            assert!(!rewrite(sql).unwrap().contains("CASE WHEN"), "{sql}");
        }
        // Subqueries too; a UNION's ORDER BY is left alone.
        assert!(
            rewrite("SELECT * FROM (SELECT path FROM documents ORDER BY budget LIMIT 3)")
                .unwrap()
                .contains("CASE WHEN")
        );
        assert!(
            !rewrite("SELECT path FROM documents UNION SELECT path FROM files ORDER BY 1")
                .unwrap()
                .contains("CASE WHEN")
        );
    }

    #[test]
    fn refuses_writes() {
        assert!(rewrite("DELETE FROM documents").is_err());
        assert!(rewrite("SELECT 1; SELECT 2").is_err());
    }
}
