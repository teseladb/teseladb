//! The default values of the arguments of the first functions. The seed writes them as an array of texts, `{0,true}`; the
//! catalog has the list of their constants.

use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::{Datum, HashMap, Oid, SqlError, SqlResult};
use teseladb_rel_nodes::to_text;
use teseladb_rel_nodes::{Const, Node};

use super::Initial;
use crate::forms::*;

/// The bytes of a `jsonb` object without keys.
const EMPTY_OBJECT: [u8; 4] = 0x2000_0000u32.to_le_bytes();

/// Puts the constants in the place of the texts, and how many there are.
pub(super) fn set(out: &mut Initial, types: &HashMap<Oid, PgType>) -> SqlResult<()> {
    for row in out.rows_mut(PgProc::CATALOG)? {
        let mut proc = PgProc::of(row)?;
        let Some(text) = &proc.proargdefaults else { continue };
        let values = elements(text)?;
        let first = proc.proargtypes.0.len().checked_sub(values.len());
        let first = first.ok_or_else(|| SqlError::internal("too many proargdefaults entries"))?;
        let constants: SqlResult<Vec<Node>> = proc.proargtypes.0[first..]
            .iter()
            .zip(&values)
            .map(|(of, value)| constant(types, *of, value.as_deref()))
            .collect();
        proc.pronargdefaults = values.len() as i16;
        proc.proargdefaults = Some(to_text(&Node::List(constants?)));
        *row = proc.row();
    }
    Ok(())
}

/// The elements of an array of texts of one dimension; a `NULL` without quotes is null.
fn elements(text: &str) -> SqlResult<Vec<Option<String>>> {
    let malformed = || SqlError::internal(format!("malformed proargdefaults: {text}"));
    let inner = text.strip_prefix('{').and_then(|t| t.strip_suffix('}')).ok_or_else(malformed)?;
    let read = |element: &str| match element.strip_prefix('"') {
        Some(quoted) => quoted.strip_suffix('"').map(|q| Some(q.to_owned())).ok_or_else(malformed),
        None if element == "NULL" => Ok(None),
        None => Ok(Some(element.to_owned())),
    };
    inner.split(',').map(read).collect()
}

fn constant(types: &HashMap<Oid, PgType>, of: Oid, text: Option<&str>) -> SqlResult<Node> {
    let form =
        types.get(&of).ok_or_else(|| SqlError::internal(format!("the seed has no type {of}")))?;
    Ok(Node::Const(Box::new(Const {
        consttype: of,
        consttypmod: -1,
        constcollid: form.typcollation,
        constlen: form.typlen.into(),
        constvalue: text.map(|text| value(of, text)).transpose()?,
        constbyval: form.typbyval,
        ..Const::default()
    })))
}

/// Reads a value of the few types that the first functions give a default to: their input functions are not there yet.
fn value(of: Oid, text: &str) -> SqlResult<Datum> {
    let bad = || SqlError::internal(format!("no default value of type {of} is read from {text:?}"));
    Ok(match of {
        t::BOOLOID => match text {
            "true" => true.into(),
            "false" => false.into(),
            _ => return Err(bad()),
        },
        t::INT4OID => text.parse::<i32>().map_err(|_| bad())?.into(),
        t::INT8OID => text.parse::<i64>().map_err(|_| bad())?.into(),
        t::FLOAT8OID => text.parse::<f64>().map_err(|_| bad())?.into(),
        t::TEXTOID => text.into(),
        t::JSONBOID if text == "{}" => EMPTY_OBJECT.to_vec().into(),
        t::TEXTARRAYOID if text == "{}" => {
            let layout = ElementLayout::builtin(t::TEXTOID).ok_or_else(bad)?;
            Array::vector(t::TEXTOID, Vec::new()).to_datum(layout)?
        }
        _ => return Err(bad()),
    })
}
