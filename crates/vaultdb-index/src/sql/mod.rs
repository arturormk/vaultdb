//! VaultDB SQL (D2): the rewriter (properties as plain identifiers, implicit
//! typing) and the query functions registered on every connection.

pub mod funcs;
pub mod params;
pub mod rewrite;

use rusqlite::Connection;
use rusqlite::functions::FunctionFlags;
use rusqlite::types::ValueRef;

pub use params::Params;
pub use rewrite::{RELATIONS, rewrite, rewrite_with};

fn text(v: ValueRef) -> Option<String> {
    match v {
        ValueRef::Null => None,
        ValueRef::Integer(i) => Some(i.to_string()),
        ValueRef::Real(f) => Some(f.to_string()),
        ValueRef::Text(t) | ValueRef::Blob(t) => Some(String::from_utf8_lossy(t).into_owned()),
    }
}

/// Register the late-typing functions (§9.2) on a connection.
pub fn register(conn: &Connection) -> rusqlite::Result<()> {
    // DIRECTONLY: callable from queries, never from a schema (view, trigger)
    // stored in the index file.
    let flags = FunctionFlags::SQLITE_UTF8
        | FunctionFlags::SQLITE_DETERMINISTIC
        | FunctionFlags::SQLITE_DIRECTONLY;
    macro_rules! reg {
        ($name:expr, $n:expr, $f:expr) => {{
            conn.create_scalar_function($name, $n, flags, move |ctx| {
                let owned: Vec<Option<String>> =
                    (0..$n as usize).map(|i| text(ctx.get_raw(i))).collect();
                let a: Vec<Option<&str>> = owned.iter().map(|s| s.as_deref()).collect();
                Ok(($f)(&a[..]))
            })?;
        }};
    }
    reg!("as_number", 1, |a: &[Option<&str>]| funcs::as_number(a[0]?));
    reg!("as_bool", 1, |a: &[Option<&str>]| funcs::as_bool(a[0]?));
    reg!("as_date", 1, |a: &[Option<&str>]| funcs::as_date(a[0]?));
    reg!("contains", 2, |a: &[Option<&str>]| Some(funcs::contains(
        a[0]?, a[1]?
    )));
    reg!("kind", 1, |a: &[Option<&str>]| Some(
        funcs::kind(a[0]).to_string()
    ));
    reg!("get", 2, |a: &[Option<&str>]| funcs::get(a[0]?, a[1]?));
    reg!("link_text", 1, |a: &[Option<&str>]| funcs::link_text(a[0]?));
    Ok(())
}
