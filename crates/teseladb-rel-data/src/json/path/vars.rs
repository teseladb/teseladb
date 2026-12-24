//! The variables of a path: an object with them, or the values that `PASSING` gives.

use teseladb_rel_core::ids::pg_type::{self, self as t};
use teseladb_rel_core::{Datum, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_types::numeric::Numeric;

use super::value::{Moment, Value};
use crate::json::jsonb::{Container, from_text};
use crate::support::call::IoKind;
use crate::support::{Io, format_type};

/// A value of `PASSING`.
#[derive(Clone, Debug)]
pub(in crate::json) struct Variable {
    pub name: Vec<u8>,
    pub type_oid: Oid,
    pub value: Option<Datum>,
}

/// Where the variables are.
#[derive(Clone, Debug)]
pub(in crate::json) enum Vars {
    None,
    /// A `jsonb` with an object.
    Document(Datum),
    List(Vec<Variable>),
}

impl Vars {
    /// How many documents they are in.
    pub fn count(&self) -> SqlResult<usize> {
        match self {
            Vars::None => Ok(0),
            Vars::Document(document) if Container::new(document)?.is_object() => Ok(1),
            Vars::Document(_) => Err(SqlError::new(
                states::INVALID_PARAMETER_VALUE,
                "\"vars\" argument is not an object",
            )
            .detail(
                "Jsonpath parameters should be encoded as key-value pairs of \"vars\" object.",
            )),
            Vars::List(list) => Ok(list.len()),
        }
    }

    /// The value of a variable, where its document starts and the number of that document, which is 0 for a null.
    pub fn get(&self, s: &mut Session, name: &[u8]) -> SqlResult<Option<(Value, usize, i64)>> {
        match self {
            Vars::None => Ok(None),
            Vars::Document(document) => {
                let Datum::Bytes(bytes) = document else { return Ok(None) };
                let item = Container::new(document)?.find(name);
                Ok(item.map(|item| (Value::of(bytes, &item), 0, 1)))
            }
            Vars::List(list) => {
                let Some(n) = list.iter().position(|v| v.name == name) else { return Ok(None) };
                let variable = &list[n];
                let Some(value) = &variable.value else { return Ok(Some((Value::Null, 0, 0))) };
                Ok(Some((of_type(s, value, variable.type_oid)?, 0, n as i64 + 1)))
            }
        }
    }
}

/// What a value of a type is in a path.
fn of_type(s: &mut Session, value: &Datum, type_oid: Oid) -> SqlResult<Value> {
    const FLOAT4_DIGITS: usize = 6;
    const FLOAT8_DIGITS: usize = 15;
    Ok(match type_oid {
        t::BOOLOID => Value::Bool(value.as_bool()?),
        t::NUMERICOID => Numeric::from_bytes(value.as_bytes()?)?.into(),
        t::INT2OID => Numeric::from(i64::from(value.as_i16()?)).into(),
        t::INT4OID => Numeric::from(i64::from(value.as_i32()?)).into(),
        t::INT8OID => Numeric::from(value.as_i64()?).into(),
        t::FLOAT4OID => Numeric::from_f64(f64::from(value.as_f32()?), FLOAT4_DIGITS)?.into(),
        t::FLOAT8OID => Numeric::from_f64(value.as_f64()?, FLOAT8_DIGITS)?.into(),
        t::TEXTOID | t::VARCHAROID | t::BPCHAROID => Value::text(value.as_bytes()?),
        t::DATEOID | t::TIMEOID | t::TIMETZOID | t::TIMESTAMPOID | t::TIMESTAMPTZOID => {
            Value::Moment(Moment { value: value.clone(), type_oid, offset: 0 })
        }
        t::JSONBOID => Value::document(value)?,
        t::JSONOID => {
            let tree = from_text(s, value.as_bytes()?, false).map_err(SqlError::from)?;
            Value::document(&tree.to_datum()?)?
        }
        _ => {
            let category = s.type_info(type_oid)?.row.char(pg_type::TYPCATEGORY)?;
            if category != pg_type::TYPCATEGORY_STRING {
                let name = format_type(s, type_oid)?;
                return Err(SqlError::new(
                    states::INVALID_PARAMETER_VALUE,
                    format!("could not convert value of type {name} to jsonpath"),
                ));
            }
            Value::text(Io::new(s, type_oid, IoKind::Output)?.write(s, value)?)
        }
    })
}
