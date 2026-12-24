//! How the values are written for another server to read them: `set_transmission_modes`.

use teseladb_names::rel::PRODUCT_LOWER;
use teseladb_rel_core::{Session, SqlResult};

/// The digits that let a number be read again as it was.
const DIGITS: i64 = 3;

/// Does something with the variables that make every value be written in a way that another server reads the same.
pub fn portably<C, T>(
    context: &mut C,
    session: impl Fn(&mut C) -> &mut Session,
    f: impl FnOnce(&mut C) -> SqlResult<T>,
) -> SqlResult<T> {
    let s = session(context);
    let mut wanted = vec![
        ("datestyle", "ISO, MDY".to_owned()),
        ("intervalstyle", PRODUCT_LOWER.to_owned()),
        // The names of what the `reg` types say depend on it.
        ("search_path", "pg_catalog".to_owned()),
    ];
    if s.guc.int("extra_float_digits", 1) < DIGITS {
        wanted.push(("extra_float_digits", DIGITS.to_string()));
    }
    let before: Vec<_> =
        wanted.iter().map(|(name, _)| (*name, s.guc.get(name).map(str::to_owned))).collect();
    for (name, value) in &wanted {
        s.guc.set(name, value);
    }
    let result = f(context);
    let s = session(context);
    for (name, value) in before {
        match value {
            Some(value) => s.guc.set(name, &value),
            None => s.guc.clear(name),
        }
    }
    result
}
