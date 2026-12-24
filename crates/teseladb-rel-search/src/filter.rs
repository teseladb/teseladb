//! The conditions of a scan that are not a search (038 FR-004). The index finds the rows that may meet one, and the store looks at
//! them again: a number of the search has less digits than some of the database.

use teseladb_bson::{Document, Value};
use teseladb_rel_core::ids::pg_type::{FLOAT4OID, FLOAT8OID, NUMERICOID};
use teseladb_rel_core::services::ScanKey;
use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_search::index::MAX_TERM_BYTES;

use crate::entry::{Kind, ValueType};
use crate::query::operator;

/// The strategy of `<`.
pub const LESS: u16 = 3;
/// The strategy of `<=`.
pub const LESS_EQUAL: u16 = 4;
/// The strategy of `=`.
pub const EQUAL: u16 = 5;
/// The strategy of `>=`.
pub const GREATER_EQUAL: u16 = 6;
/// The strategy of `>`.
pub const GREATER: u16 = 7;

/// How the values of a column are looked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Filtered {
    /// Only by their equality.
    Same(Kind),
    /// By their order. `nan` says whether one can be what is not a number, which the database puts after all the others and
    /// the search has in no order.
    Ordered {
        /// What they are.
        kind: Kind,
        /// Whether some may not be a number.
        nan: bool,
    },
}

impl Filtered {
    /// How those of a type are, if they are in the index as they are by default.
    pub fn of(value_type: ValueType, own: bool) -> Option<Filtered> {
        let kind = value_type.kind;
        if own || value_type.array {
            return None;
        }
        match kind {
            Kind::Text | Kind::Boolean | Kind::Uuid => Some(Filtered::Same(kind)),
            Kind::Number | Kind::Date => {
                let nan = [FLOAT4OID, FLOAT8OID, NUMERICOID].contains(&value_type.base);
                Some(Filtered::Ordered { kind, nan })
            }
            Kind::Json => None,
        }
    }
}

fn range(column: &str, bounds: &[(&str, &Value)]) -> Document {
    let options = Document::new().with("path", column);
    let options = bounds.iter().fold(options, |all, (name, v)| all.with(*name, (*v).clone()));
    operator("range", options)
}

/// The query of a condition; `None` when the index does not know which rows to leave out.
pub fn filter(filtered: Filtered, column: &str, key: &ScanKey) -> SqlResult<Option<Document>> {
    let argument =
        key.argument.as_ref().ok_or_else(|| SqlError::internal("a search for a null"))?;
    let (Filtered::Same(kind) | Filtered::Ordered { kind, .. }) = filtered;
    let value = ValueType { base: key.subtype, kind, array: false }.one(argument)?;
    match &value {
        Value::Double(v) if v.is_nan() => return Ok(None),
        // The index does not keep a longer text whole.
        Value::String(text) if text.len() > MAX_TERM_BYTES => return Ok(None),
        _ => {}
    }
    let Filtered::Ordered { nan, .. } = filtered else {
        let same = Document::new().with("path", column).with("value", value);
        return Ok((key.strategy == EQUAL).then(|| operator("equals", same)));
    };
    Ok(match key.strategy {
        LESS | LESS_EQUAL => Some(range(column, &[("lte", &value)])),
        EQUAL => Some(range(column, &[("gte", &value), ("lte", &value)])),
        GREATER_EQUAL | GREATER if nan => {
            let below = Value::Document(range(column, &[("lt", &value)]));
            let not = Document::new().with("mustNot", Value::Array(vec![below]));
            Some(operator("compound", not))
        }
        GREATER_EQUAL | GREATER => Some(range(column, &[("gte", &value)])),
        other => return Err(SqlError::internal(format!("unrecognized strategy number: {other}"))),
    })
}
