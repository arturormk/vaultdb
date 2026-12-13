//! The two candidate engines behind one interface.

use crate::funcs;
use crate::vault::Doc;
use std::path::Path;

pub type R<T> = Result<T, Box<dyn std::error::Error>>;

/// A result cell, normalized so results from different engines compare equal.
#[derive(Debug, Clone, PartialEq, PartialOrd)]
pub enum Cell {
    Null,
    Int(i64),
    Real(f64),
    Text(String),
}

impl std::fmt::Display for Cell {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Cell::Null => write!(f, "NULL"),
            Cell::Int(i) => write!(f, "{i}"),
            Cell::Real(x) if x.fract() == 0.0 && x.abs() < 1e15 => write!(f, "{}", *x as i64),
            Cell::Real(x) => {
                let s = format!("{x:.9}");
                write!(f, "{}", s.trim_end_matches('0').trim_end_matches('.'))
            }
            Cell::Text(s) => write!(f, "{s}"),
        }
    }
}

pub trait Engine {
    fn name(&self) -> &'static str;
    /// Bulk-load documents into empty tables.
    fn load(&mut self, docs: &[Doc]) -> R<()>;
    /// Replace documents (the file-watcher pattern), all in one transaction.
    fn update_many(&mut self, docs: &[&Doc]) -> R<()>;
    /// Replace one document in its own transaction.
    fn update(&mut self, doc: &Doc) -> R<()> {
        self.update_many(&[doc])
    }
    fn query(&self, sql: &str) -> R<Vec<Vec<Cell>>>;
    /// Result column names of a query (empty if the engine cannot tell).
    fn columns(&self, _sql: &str) -> R<Vec<String>> {
        Ok(vec![])
    }
}

/// Documents get integer ids; property rows reference them. The user-facing
/// `properties` relation is a view that joins the path back in.
const SCHEMA: &str = "
CREATE TABLE documents (id {ID}, path VARCHAR UNIQUE, folder VARCHAR, basename VARCHAR, size BIGINT,
                        mtime BIGINT, fm_status VARCHAR, props {JSON});
CREATE TABLE property_rows (doc_id BIGINT, key VARCHAR, idx BIGINT, value VARCHAR, kind VARCHAR);
CREATE VIEW properties AS
  SELECT d.path, r.key, r.idx, r.value, r.kind FROM property_rows r JOIN documents d ON d.id = r.doc_id;
";

/// The query functions, as (name, arity, implementation, return kind).
pub enum Ret {
    Number(fn(&[Option<&str>]) -> Option<f64>),
    Bool(fn(&[Option<&str>]) -> Option<bool>),
    Text(fn(&[Option<&str>]) -> Option<String>),
}

pub fn functions() -> Vec<(&'static str, usize, Ret)> {
    vec![
        ("as_number", 1, Ret::Number(|a| funcs::as_number(a[0]?))),
        ("as_bool", 1, Ret::Bool(|a| funcs::as_bool(a[0]?))),
        ("as_date", 1, Ret::Text(|a| funcs::as_date(a[0]?))),
        (
            "as_resistance",
            2,
            Ret::Number(|a| funcs::as_resistance(a[0]?, a[1]?)),
        ),
        (
            "contains",
            2,
            Ret::Bool(|a| Some(funcs::contains(a[0]?, a[1]?))),
        ),
        (
            "kind",
            1,
            Ret::Text(|a| Some(funcs::kind(a[0]).to_string())),
        ),
        ("get", 2, Ret::Text(|a| funcs::get(a[0]?, a[1]?))),
        ("link_text", 1, Ret::Text(|a| funcs::link_text(a[0]?))),
    ]
}

// ---------------------------------------------------------------------------
// SQLite

#[cfg(feature = "sqlite")]
pub mod sqlite {
    use super::*;
    use rusqlite::functions::FunctionFlags;
    use rusqlite::types::ValueRef;
    use rusqlite::{Connection, params};

    pub struct Sqlite {
        conn: Connection,
    }

    /// Store properties as binary JSONB (SQLite >= 3.45) when QL_SQLITE_JSONB=1.
    fn props_sql(n: usize) -> String {
        if std::env::var("QL_SQLITE_JSONB").is_ok_and(|v| v == "1") {
            format!("jsonb(?{n})")
        } else {
            format!("?{n}")
        }
    }

    fn text(v: ValueRef) -> Option<String> {
        match v {
            ValueRef::Null => None,
            ValueRef::Integer(i) => Some(i.to_string()),
            ValueRef::Real(f) => Some(f.to_string()),
            ValueRef::Text(t) | ValueRef::Blob(t) => Some(String::from_utf8_lossy(t).into_owned()),
        }
    }

    impl Sqlite {
        pub fn open(path: Option<&Path>) -> R<Self> {
            let conn = match path {
                Some(p) => Connection::open(p)?,
                None => Connection::open_in_memory()?,
            };
            conn.execute_batch(
                "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA cache_size=-65536;",
            )?;
            conn.execute_batch(
                &SCHEMA
                    .replace("{JSON}", "TEXT")
                    .replace("{ID}", "INTEGER PRIMARY KEY"),
            )?;
            let flags = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC;
            for (name, n, ret) in functions() {
                macro_rules! reg {
                    ($f:expr) => {{
                        let f = $f;
                        conn.create_scalar_function(name, n as i32, flags, move |ctx| {
                            let owned: Vec<Option<String>> =
                                (0..n).map(|i| text(ctx.get_raw(i))).collect();
                            let args: Vec<Option<&str>> =
                                owned.iter().map(|s| s.as_deref()).collect();
                            Ok(f(&args))
                        })?
                    }};
                }
                match ret {
                    Ret::Number(f) => reg!(f),
                    Ret::Bool(f) => reg!(f),
                    Ret::Text(f) => reg!(f),
                }
            }
            Ok(Sqlite { conn })
        }

        fn insert_rows(tx: &Connection, id: i64, d: &Doc) -> R<()> {
            let mut st =
                tx.prepare_cached("INSERT INTO property_rows VALUES (?1, ?2, ?3, ?4, ?5)")?;
            for r in &d.rows {
                st.execute(params![id, r.key, r.idx, r.value, r.kind])?;
            }
            Ok(())
        }
    }

    impl Engine for Sqlite {
        fn name(&self) -> &'static str {
            "sqlite"
        }

        fn load(&mut self, docs: &[Doc]) -> R<()> {
            let tx = self.conn.transaction()?;
            {
                let mut st = tx.prepare_cached(&format!(
                    "INSERT INTO documents VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, {})",
                    props_sql(8)
                ))?;
                for (i, d) in docs.iter().enumerate() {
                    let id = i as i64 + 1;
                    st.execute(params![
                        id,
                        d.path,
                        d.folder,
                        d.basename,
                        d.size,
                        d.mtime,
                        d.fm_status,
                        d.props.to_string()
                    ])?;
                    Self::insert_rows(&tx, id, d)?;
                }
            }
            // Indexes after the bulk insert: faster than maintaining them row by row.
            tx.execute_batch(
                "CREATE INDEX property_rows_doc ON property_rows(doc_id);
                 CREATE INDEX property_rows_key ON property_rows(key, idx, doc_id);",
            )?;
            tx.commit()?;
            Ok(())
        }

        fn update_many(&mut self, docs: &[&Doc]) -> R<()> {
            let tx = self.conn.transaction()?;
            for d in docs {
                let id: Option<i64> = tx
                    .query_row("SELECT id FROM documents WHERE path = ?1", [&d.path], |r| {
                        r.get(0)
                    })
                    .ok();
                let id = match id {
                    Some(id) => {
                        tx.execute(
                            &format!("UPDATE documents SET folder=?2, basename=?3, size=?4, mtime=?5, fm_status=?6, props={} WHERE id=?1", props_sql(7)),
                            params![id, d.folder, d.basename, d.size, d.mtime, d.fm_status, d.props.to_string()],
                        )?;
                        tx.execute("DELETE FROM property_rows WHERE doc_id = ?1", [id])?;
                        id
                    }
                    None => {
                        tx.execute(
                            &format!("INSERT INTO documents (path, folder, basename, size, mtime, fm_status, props) VALUES (?1, ?2, ?3, ?4, ?5, ?6, {})", props_sql(7)),
                            params![d.path, d.folder, d.basename, d.size, d.mtime, d.fm_status, d.props.to_string()],
                        )?;
                        tx.last_insert_rowid()
                    }
                };
                Self::insert_rows(&tx, id, d)?;
            }
            tx.commit()?;
            Ok(())
        }

        fn columns(&self, sql: &str) -> R<Vec<String>> {
            let st = self.conn.prepare(sql)?;
            Ok(st.column_names().map(String::from).collect())
        }

        fn query(&self, sql: &str) -> R<Vec<Vec<Cell>>> {
            let mut st = self.conn.prepare(sql)?;
            let n = st.column_count();
            let mut rows = st.query([])?;
            let mut out = Vec::new();
            while let Some(row) = rows.next()? {
                out.push(
                    (0..n)
                        .map(|i| match row.get_ref(i) {
                            Ok(ValueRef::Null) | Err(_) => Cell::Null,
                            Ok(ValueRef::Integer(v)) => Cell::Int(v),
                            Ok(ValueRef::Real(v)) => Cell::Real(v),
                            Ok(ValueRef::Text(t) | ValueRef::Blob(t)) => {
                                Cell::Text(String::from_utf8_lossy(t).into())
                            }
                        })
                        .collect(),
                );
            }
            Ok(out)
        }
    }
}

// ---------------------------------------------------------------------------
// DuckDB

#[cfg(feature = "duckdb")]
pub mod duck {
    use super::*;
    use duckdb::core::{DataChunkHandle, Inserter, LogicalTypeHandle, LogicalTypeId};
    use duckdb::ffi::duckdb_string_t;
    use duckdb::types::{DuckString, ValueRef};
    use duckdb::vscalar::{ScalarFunctionSignature, VScalar};
    use duckdb::vtab::arrow::WritableVector;
    use duckdb::{Connection, params};
    use std::marker::PhantomData;

    pub struct Duck {
        conn: Connection,
    }

    /// Output type of a scalar function.
    trait Out: Sized + 'static {
        fn ty() -> LogicalTypeId;
        fn write(out: &mut dyn WritableVector, vals: Vec<Option<Self>>);
    }

    fn write_prim<T: Copy>(out: &mut dyn WritableVector, vals: Vec<Option<T>>, default: T) {
        let mut v = out.flat_vector();
        let mut nulls = Vec::new();
        {
            let s = unsafe { v.as_mut_slice_with_len::<T>(vals.len()) };
            for (i, x) in vals.iter().enumerate() {
                match x {
                    Some(x) => s[i] = *x,
                    None => {
                        s[i] = default;
                        nulls.push(i);
                    }
                }
            }
        }
        for i in nulls {
            v.set_null(i);
        }
    }

    impl Out for f64 {
        fn ty() -> LogicalTypeId {
            LogicalTypeId::Double
        }
        fn write(out: &mut dyn WritableVector, vals: Vec<Option<Self>>) {
            write_prim(out, vals, 0.0)
        }
    }

    impl Out for bool {
        fn ty() -> LogicalTypeId {
            LogicalTypeId::Boolean
        }
        fn write(out: &mut dyn WritableVector, vals: Vec<Option<Self>>) {
            write_prim(out, vals, false)
        }
    }

    impl Out for String {
        fn ty() -> LogicalTypeId {
            LogicalTypeId::Varchar
        }
        fn write(out: &mut dyn WritableVector, vals: Vec<Option<Self>>) {
            let mut v = out.flat_vector();
            for (i, x) in vals.iter().enumerate() {
                match x {
                    Some(s) => v.insert(i, s.as_str()),
                    None => v.set_null(i),
                }
            }
        }
    }

    /// Adapter: a plain Rust function over string arguments as a DuckDB scalar function.
    struct Udf<O, const N: usize>(PhantomData<O>);

    impl<O: Out, const N: usize> VScalar for Udf<O, N> {
        type State = fn(&[Option<&str>]) -> Option<O>;

        fn invoke(
            f: &Self::State,
            input: &mut DataChunkHandle,
            output: &mut dyn WritableVector,
        ) -> Result<(), Box<dyn std::error::Error>> {
            let len = input.len();
            let mut cols: Vec<Vec<Option<String>>> = Vec::with_capacity(N);
            for c in 0..N {
                let v = input.flat_vector(c);
                let raw = unsafe { v.as_slice_with_len::<duckdb_string_t>(len) };
                cols.push(
                    (0..len)
                        .map(|i| {
                            (!v.row_is_null(i as u64))
                                .then(|| DuckString::new(&mut { raw[i] }).as_str().to_string())
                        })
                        .collect(),
                );
            }
            let vals = (0..len)
                .map(|i| {
                    let args: Vec<Option<&str>> = cols.iter().map(|c| c[i].as_deref()).collect();
                    f(&args)
                })
                .collect();
            O::write(output, vals);
            Ok(())
        }

        fn signatures() -> Vec<ScalarFunctionSignature> {
            vec![ScalarFunctionSignature::exact(
                (0..N)
                    .map(|_| LogicalTypeHandle::from(LogicalTypeId::Varchar))
                    .collect(),
                LogicalTypeHandle::from(O::ty()),
            )]
        }
    }

    impl Duck {
        pub fn open(path: Option<&Path>) -> R<Self> {
            let conn = match path {
                Some(p) => Connection::open(p)?,
                None => Connection::open_in_memory()?,
            };
            conn.execute_batch(
                &SCHEMA
                    .replace("{JSON}", "JSON")
                    .replace("{ID}", "BIGINT PRIMARY KEY"),
            )?;
            for (name, n, ret) in functions() {
                match (ret, n) {
                    (Ret::Number(f), 1) => {
                        conn.register_scalar_function_with_state::<Udf<f64, 1>>(name, &f)?
                    }
                    (Ret::Number(f), 2) => {
                        conn.register_scalar_function_with_state::<Udf<f64, 2>>(name, &f)?
                    }
                    (Ret::Bool(f), 1) => {
                        conn.register_scalar_function_with_state::<Udf<bool, 1>>(name, &f)?
                    }
                    (Ret::Bool(f), 2) => {
                        conn.register_scalar_function_with_state::<Udf<bool, 2>>(name, &f)?
                    }
                    (Ret::Text(f), 1) => {
                        conn.register_scalar_function_with_state::<Udf<String, 1>>(name, &f)?
                    }
                    (Ret::Text(f), 2) => {
                        conn.register_scalar_function_with_state::<Udf<String, 2>>(name, &f)?
                    }
                    _ => unreachable!("arity"),
                }
            }
            Ok(Duck { conn })
        }

        fn replace(&self, d: &Doc) -> R<()> {
            let id: Option<i64> = self
                .conn
                .query_row("SELECT id FROM documents WHERE path = ?", [&d.path], |r| {
                    r.get(0)
                })
                .ok();
            let id = match id {
                Some(id) => {
                    self.conn.execute(
                        "UPDATE documents SET folder=?, basename=?, size=?, mtime=?, fm_status=?, props=? WHERE id=?",
                        params![d.folder, d.basename, d.size, d.mtime, d.fm_status, d.props.to_string(), id],
                    )?;
                    self.conn
                        .execute("DELETE FROM property_rows WHERE doc_id = ?", [id])?;
                    id
                }
                None => {
                    let id: i64 = self.conn.query_row(
                        "SELECT coalesce(max(id), 0) + 1 FROM documents",
                        [],
                        |r| r.get(0),
                    )?;
                    self.conn.execute(
                        "INSERT INTO documents VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
                        params![
                            id,
                            d.path,
                            d.folder,
                            d.basename,
                            d.size,
                            d.mtime,
                            d.fm_status,
                            d.props.to_string()
                        ],
                    )?;
                    id
                }
            };
            let mut st = self
                .conn
                .prepare_cached("INSERT INTO property_rows VALUES (?, ?, ?, ?, ?)")?;
            for r in &d.rows {
                st.execute(params![id, r.key, r.idx, r.value, r.kind])?;
            }
            Ok(())
        }
    }

    impl Engine for Duck {
        fn name(&self) -> &'static str {
            "duckdb"
        }

        fn load(&mut self, docs: &[Doc]) -> R<()> {
            // Appenders are DuckDB's fast bulk-load path.
            {
                let mut app = self.conn.appender("documents")?;
                for (i, d) in docs.iter().enumerate() {
                    let id = i as i64 + 1;
                    app.append_row(params![
                        id,
                        d.path,
                        d.folder,
                        d.basename,
                        d.size,
                        d.mtime,
                        d.fm_status,
                        d.props.to_string()
                    ])?;
                }
            }
            let mut app = self.conn.appender("property_rows")?;
            for (i, d) in docs.iter().enumerate() {
                for r in &d.rows {
                    app.append_row(params![i as i64 + 1, r.key, r.idx, r.value, r.kind])?;
                }
            }
            Ok(())
        }

        fn update_many(&mut self, docs: &[&Doc]) -> R<()> {
            self.conn.execute_batch("BEGIN TRANSACTION")?;
            let res = (|| -> R<()> {
                for d in docs {
                    self.replace(d)?;
                }
                Ok(())
            })();
            match res {
                Ok(()) => self.conn.execute_batch("COMMIT")?,
                Err(e) => {
                    self.conn.execute_batch("ROLLBACK")?;
                    return Err(e);
                }
            }
            Ok(())
        }

        fn query(&self, sql: &str) -> R<Vec<Vec<Cell>>> {
            let mut st = self.conn.prepare(sql)?;
            let mut rows = st.query([])?;
            let mut out = Vec::new();
            while let Some(row) = rows.next()? {
                let n = row.as_ref().column_count();
                out.push(
                    (0..n)
                        .map(|i| match row.get_ref(i) {
                            Ok(ValueRef::Null) | Err(_) => Cell::Null,
                            Ok(ValueRef::Boolean(b)) => Cell::Int(b as i64),
                            Ok(ValueRef::TinyInt(v)) => Cell::Int(v as i64),
                            Ok(ValueRef::SmallInt(v)) => Cell::Int(v as i64),
                            Ok(ValueRef::Int(v)) => Cell::Int(v as i64),
                            Ok(ValueRef::BigInt(v)) => Cell::Int(v),
                            Ok(ValueRef::HugeInt(v)) => Cell::Int(v as i64),
                            Ok(ValueRef::UBigInt(v)) => Cell::Int(v as i64),
                            Ok(ValueRef::Float(v)) => Cell::Real(v as f64),
                            Ok(ValueRef::Double(v)) => Cell::Real(v),
                            Ok(ValueRef::Decimal(d)) => {
                                Cell::Real(d.to_string().parse().unwrap_or(f64::NAN))
                            }
                            Ok(ValueRef::Text(t)) => Cell::Text(String::from_utf8_lossy(t).into()),
                            Ok(other) => Cell::Text(format!("{other:?}")),
                        })
                        .collect(),
                );
            }
            Ok(out)
        }
    }
}

pub fn open(name: &str, path: Option<&Path>) -> R<Box<dyn Engine>> {
    match name {
        #[cfg(feature = "sqlite")]
        "sqlite" => Ok(Box::new(sqlite::Sqlite::open(path)?)),
        #[cfg(feature = "duckdb")]
        "duckdb" => Ok(Box::new(duck::Duck::open(path)?)),
        other => Err(format!("engine {other} not available in this build").into()),
    }
}

#[allow(clippy::vec_init_then_push)]
pub fn available() -> Vec<&'static str> {
    let mut v = Vec::new();
    #[cfg(feature = "sqlite")]
    v.push("sqlite");
    #[cfg(feature = "duckdb")]
    v.push("duckdb");
    v
}
