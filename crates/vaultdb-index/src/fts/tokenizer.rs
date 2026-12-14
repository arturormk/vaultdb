//! The `vaultdb` FTS5 tokenizer (D3), registered through the FTS5 C API: each
//! word is indexed as its folded form plus its English and Spanish stems at the
//! same position. A query string starting with `=` (or a prefix query) matches
//! only the folded form, which ranks literal matches above stem-only ones.

use super::analyzer::{Analyzer, words};
use rusqlite::Connection;
use rusqlite::ffi;
use std::ffi::{CStr, c_char, c_int, c_void};

// --- Custom tokenizer through the FTS5 C API ---------------------------------

/// Tokenizer instance handed to FTS5 (as `Fts5Tokenizer*`). Each word's forms
/// are cached: a vault's vocabulary is far smaller than its token count.
struct TokInstance {
    analyzer: Analyzer,
    cache: std::cell::RefCell<std::collections::HashMap<String, Vec<String>>>,
}

unsafe extern "C" fn tok_create(
    _ud: *mut c_void,
    az_arg: *mut *const c_char,
    n_arg: c_int,
    pp_out: *mut *mut ffi::Fts5Tokenizer,
) -> c_int {
    let mut langs = Vec::new();
    for i in 0..n_arg as usize {
        // SAFETY: FTS5 passes `n_arg` valid NUL-terminated strings.
        let s = unsafe { CStr::from_ptr(*az_arg.add(i)) }
            .to_string_lossy()
            .into_owned();
        langs.push(s);
    }
    let refs: Vec<&str> = langs.iter().map(String::as_str).collect();
    let inst = Box::new(TokInstance {
        analyzer: Analyzer::new(&refs),
        cache: Default::default(),
    });
    // SAFETY: pp_out is a valid out-pointer provided by FTS5.
    unsafe { *pp_out = Box::into_raw(inst) as *mut ffi::Fts5Tokenizer };
    ffi::SQLITE_OK
}

unsafe extern "C" fn tok_delete(p: *mut ffi::Fts5Tokenizer) {
    // SAFETY: created by `tok_create` with Box::into_raw.
    drop(unsafe { Box::from_raw(p as *mut TokInstance) });
}

type XToken = unsafe extern "C" fn(*mut c_void, c_int, *const c_char, c_int, c_int, c_int) -> c_int;

unsafe extern "C" fn tok_tokenize(
    p: *mut ffi::Fts5Tokenizer,
    ctx: *mut c_void,
    flags: c_int,
    text: *const c_char,
    n_text: c_int,
    x_token: Option<XToken>,
) -> c_int {
    let Some(x_token) = x_token else {
        return ffi::SQLITE_ERROR;
    };
    // SAFETY: `p` is our TokInstance; `text` points to `n_text` bytes for this call.
    let inst = unsafe { &*(p as *const TokInstance) };
    let bytes = unsafe { std::slice::from_raw_parts(text as *const u8, n_text.max(0) as usize) };
    let text = String::from_utf8_lossy(bytes);
    // Only the folded (unstemmed) form for prefix queries (`curat*`) and for
    // exact-form query strings marked with a leading `=` (used to rank literal
    // matches above stem-only matches).
    let exact = flags & ffi::FTS5_TOKENIZE_PREFIX != 0
        || (flags & ffi::FTS5_TOKENIZE_QUERY != 0 && text.trim_start().starts_with('='));
    let mut cache = inst.cache.borrow_mut();
    if cache.len() > 1_000_000 {
        cache.clear();
    }
    for (start, end, word) in words(&text) {
        if !cache.contains_key(word) {
            cache.insert(word.to_string(), inst.analyzer.forms(word));
        }
        let forms = &cache[word];
        let n = if exact { 1 } else { forms.len() };
        for (i, f) in forms.iter().take(n).enumerate() {
            let tflags = if i == 0 { 0 } else { ffi::FTS5_TOKEN_COLOCATED };
            // SAFETY: FTS5 copies the token before returning.
            let rc = unsafe {
                x_token(
                    ctx,
                    tflags,
                    f.as_ptr() as *const c_char,
                    f.len() as c_int,
                    start as c_int,
                    end as c_int,
                )
            };
            if rc != ffi::SQLITE_OK {
                return rc;
            }
        }
    }
    ffi::SQLITE_OK
}

/// Register the `vaultdb` tokenizer on a connection (`tokenize = 'vaultdb en es'`).
pub fn register(conn: &Connection) -> Result<(), String> {
    // SAFETY: standard FTS5 API retrieval (`SELECT fts5(?1)` with a bound pointer),
    // then registration of static callbacks. The tokenizer struct is copied by FTS5.
    unsafe {
        let db = conn.handle();
        let mut api: *mut ffi::fts5_api = std::ptr::null_mut();
        let mut stmt: *mut ffi::sqlite3_stmt = std::ptr::null_mut();
        let sql = c"SELECT fts5(?1)";
        if ffi::sqlite3_prepare_v2(db, sql.as_ptr(), -1, &mut stmt, std::ptr::null_mut())
            != ffi::SQLITE_OK
        {
            return Err("cannot prepare fts5() lookup".to_string());
        }
        ffi::sqlite3_bind_pointer(
            stmt,
            1,
            &mut api as *mut *mut ffi::fts5_api as *mut c_void,
            c"fts5_api_ptr".as_ptr(),
            None,
        );
        ffi::sqlite3_step(stmt);
        ffi::sqlite3_finalize(stmt);
        if api.is_null() {
            return Err("FTS5 API not available".to_string());
        }
        let mut t = ffi::fts5_tokenizer {
            xCreate: Some(tok_create),
            xDelete: Some(tok_delete),
            xTokenize: Some(tok_tokenize),
        };
        let create = (*api).xCreateTokenizer.ok_or("no xCreateTokenizer")?;
        let rc = create(api, c"vaultdb".as_ptr(), std::ptr::null_mut(), &mut t, None);
        if rc != ffi::SQLITE_OK {
            return Err(format!("xCreateTokenizer failed: {rc}"));
        }
    }
    Ok(())
}
