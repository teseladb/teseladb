//! Reading a hash index: the entries with the hash of a value, whose rows are always looked at again.

use teseladb_rel_core::array::Array;
use teseladb_rel_core::services::ScanKey;
use teseladb_rel_core::{Datum, Session, SqlError, SqlResult};

use crate::key::KeyColumn;
use crate::kv::Span;
use crate::scan::bounds::Bounds;
use crate::scan::condition::{self, BTREE_EQUAL, element_layout};
use crate::table::Index;

/// The strategy of `=` in a hash index.
const HASH_EQUAL: u16 = 1;

/// The spans with the hashes of an equality.
pub fn bounds(
    s: &mut Session,
    index: &Index,
    prefix: &[u8],
    keys: &[ScanKey],
) -> SqlResult<Bounds> {
    let mut equal = keys.iter().filter(|k| k.strategy == HASH_EQUAL);
    let found = equal.find_map(|k| k.argument.as_ref().map(|a| (k, a)));
    let Some((key, argument)) = found else {
        return Err(SqlError::internal("a hash index is read by an equality"));
    };
    let values = if key.any_of {
        let layout = element_layout(s, key.subtype)?;
        Array::from_datum(argument, layout)?.values
    } else {
        vec![Some(argument.clone())]
    };
    let mut spans = Vec::new();
    for value in &values {
        if let Some(hash) = index.hash_of(s, value.as_ref())? {
            spans.push(Span::prefix([prefix, &hash.to_be_bytes()].concat()));
        }
    }
    spans.sort();
    spans.dedup();
    Ok(Bounds { spans, rest: (0..keys.len()).collect() })
}

/// Whether a value meets a condition. The function of the operator decides, when it is given.
pub fn meets(
    s: &mut Session,
    column: &KeyColumn,
    key: &ScanKey,
    value: Option<&Datum>,
) -> SqlResult<bool> {
    if key.argument.is_none() {
        return condition::meets(s, column, key, value);
    }
    // No strategy of an order, so that the function is called.
    let strategy = if key.function.is_valid() { 0 } else { BTREE_EQUAL };
    condition::meets(s, column, &ScanKey { strategy, ..key.clone() }, value)
}
