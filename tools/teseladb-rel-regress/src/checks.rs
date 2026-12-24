//! The functions that try a piece of the server that no statement reaches.

use teseladb_rel_catalog::foreign::mapping;
use teseladb_rel_catalog::typcache::is_binary_coercible;
use teseladb_rel_core::fmgr::PgFn;
use teseladb_rel_core::{Datum, FnCall, Session, SqlError, SqlResult};
use teseladb_rel_store::row::pglz;
use teseladb_rel_types::collation::{self, Letters, Locale};

use crate::{Given, void};

pub(crate) const FUNCTIONS: &[(&str, PgFn)] = &[
    ("binary_coercible", |s, call| {
        let (from, to) = (call.arg_oid(0)?, call.arg_oid(1)?);
        Ok(Some(is_binary_coercible(s, from, to)?.into()))
    }),
    ("test_fdw_handler", |_, _| Err(SqlError::internal("test_fdw_handler is not implemented"))),
    ("test_fdw_connection", connection),
    ("test_opclass_options_func", |_, _| Ok(None)),
    ("test_pglz_compress", |_, call| Ok(pglz::compress(call.arg_bytes(0)?).map(Datum::from))),
    ("test_pglz_decompress", decompress),
    ("test_pg_locale_apis", locale),
    ("test_translation", translation),
    // Nothing here is what these look at: the operations of the processor on a word, the clock in its ticks, the files
    // of a table, the characters of four bytes, the list of the indexes over texts of the catalogs, and what the planner
    // asks of a function that says how much another costs.
    ("test_atomic_ops", absent),
    ("test_instr_time", absent),
    ("test_relpath", absent),
    ("test_text_to_wchars", absent),
    ("test_wchars_to_text", absent),
    ("is_catalog_text_unique_index_oid", absent),
    ("test_support_func", absent),
    ("test_inline_in_from_support_func", absent),
    ("test_canonicalize_path", absent),
];

#[cold]
fn absent(_: &mut Session, call: &mut FnCall<'_>) -> Given {
    let message = format!("this server has nothing that {} tries", call.info.source);
    Err(SqlError::unsupported(message))
}

fn connection(s: &mut Session, call: &mut FnCall<'_>) -> Given {
    mapping(s, call.arg_oid(0)?, call.arg_oid(1)?)?;
    Ok(Some("dbname=regress_doesnotexist user=doesnotexist password=secret".into()))
}

/// What some bytes were. Without `is_whole` they may be more or fewer than it says.
fn decompress(_: &mut Session, call: &mut FnCall<'_>) -> Given {
    let (bytes, is_whole) = (call.arg_bytes(0)?, call.arg_bool(2)?);
    let size = usize::try_from(call.arg_i32(1)?)
        .map_err(|_| SqlError::internal("rawsize must not be negative"))?;
    let mut found = pglz::decompress(bytes, size);
    if !is_whole {
        // The last copy is cut at the size asked for, so several sizes read all the bytes: the largest is that of the text.
        found = found
            .or_else(|| (0..size).rev().find_map(|size| pglz::decompress(bytes, size)))
            .or_else(|| (0..bytes.len()).find_map(|end| pglz::decompress(&bytes[..end], size)));
    }
    let found = found.ok_or_else(|| SqlError::internal("pglz_decompress failed"))?;
    Ok(Some(found.into()))
}

/// Tries the order and the letters of a collation.
fn locale(s: &mut Session, call: &mut FnCall<'_>) -> Given {
    let locale = collation::locale(s, call.arg_oid(0)?)?;
    order(&locale)?;
    letters(&locale)?;
    void()
}

fn order(locale: &Locale) -> SqlResult<()> {
    let compare = |a: &str, b: &str| locale.compare(a.as_bytes(), b.as_bytes());
    if compare("abc", "abc").is_ne() || compare("", "").is_ne() {
        return Err(SqlError::internal("equal strings did not compare equal"));
    }
    if !locale.is_c() {
        return Ok(());
    }
    if compare("abc", "abd").is_ge()
        || compare("abd", "abc").is_le()
        || compare("ab", "abc").is_ge()
        || compare("abc", "ab").is_le()
        || compare("xyz", "ab").is_le()
    {
        return Err(SqlError::internal("C-locale comparison result is wrong"));
    }
    let key = locale.sort_key(b"abc");
    if key != b"abc" {
        let key = String::from_utf8_lossy(&key);
        return Err(SqlError::internal(format!("pg_strnxfrm() produced \"{key}\"")));
    }
    Ok(())
}

fn letters(locale: &Locale) -> SqlResult<()> {
    for (name, given, wanted) in [
        ("pg_strlower", locale.lower("AbC"), "abc"),
        ("pg_strupper", locale.upper("AbC"), "ABC"),
        ("pg_strfold", locale.fold("AbC"), "abc"),
    ] {
        if given != wanted {
            return Err(SqlError::internal(format!("{name}() produced \"{given}\"")));
        }
    }
    let title = locale.title("hello-world");
    let is_wrong = locale.letters == Letters::C && title != "Hello-World";
    if title.len() != "hello-world".len() || is_wrong {
        return Err(SqlError::internal(format!("pg_strtitle() produced \"{title}\"")));
    }
    Ok(())
}

/// The messages of the reference that would be in another language, which a server without them says as they are.
fn translation(s: &mut Session, _: &mut FnCall<'_>) -> Given {
    let small = -1234_i32;
    let unsigned = small.cast_unsigned();
    s.notice(SqlError::notice("NLS is not enabled"));
    for (name, value) in [
        ("PRId64", "424242424242".to_owned()),
        ("PRId32", small.to_string()),
        ("PRIdMAX", "-123456789012".to_owned()),
        ("PRIdPTR", "-9999".to_owned()),
        ("PRIu64", "424242424242".to_owned()),
        ("PRIu32", unsigned.to_string()),
        ("PRIuMAX", "123456789012".to_owned()),
        ("PRIuPTR", "9999".to_owned()),
        ("PRIx64", format!("{:x}", 424_242_424_242_u64)),
        ("PRIx32", format!("{unsigned:x}")),
        ("PRIxMAX", format!("{:x}", 123_456_789_012_u64)),
        ("PRIxPTR", format!("{:x}", 9999)),
        ("PRIX64", format!("{:X}", 424_242_424_242_u64)),
        ("PRIX32", format!("{unsigned:X}")),
        ("PRIXMAX", format!("{:X}", 123_456_789_012_u64)),
        ("PRIXPTR", format!("{:X}", 9999)),
    ] {
        s.notice(SqlError::notice(format!("translated {name} = {value}")));
    }
    void()
}
