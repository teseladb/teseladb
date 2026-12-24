//! The values of a row as the document the search reads.

use teseladb_bson::{Document, Value};
use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::pg_type::{self, TYPTYPE_DOMAIN};
use teseladb_rel_core::{Datum, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_data::json::jsonb::{Container, Item};
use teseladb_rel_types::numeric::Numeric;

const DAY_MS: i64 = 86_400_000;
/// The first day of the dates, 1 January 2000, in milliseconds from 1970.
const EPOCH_MS: i64 = 10_957 * DAY_MS;
/// The dates without an end go to the ends of what a date of the search can be.
const LAST_MS: i64 = 100_000_000 * DAY_MS;
const UUID_SUBTYPE: u8 = 4;

/// A date that a date of the search can be, so that those of the database keep their order.
fn within(ms: i64) -> i64 {
    ms.clamp(-LAST_MS, LAST_MS)
}

/// What a type is for the search.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Text.
    Text,
    /// A number.
    Number,
    /// True or false.
    Boolean,
    /// A date, with or without a time.
    Date,
    /// A UUID.
    Uuid,
    /// A document.
    Json,
}

/// The type of a value and whether it goes in an array.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ValueType {
    /// The type of the value or of the elements of the array.
    pub base: Oid,
    /// What it is.
    pub kind: Kind,
    /// Whether it is an array.
    pub array: bool,
}

fn kind_of(type_oid: Oid) -> Option<Kind> {
    Some(match type_oid {
        pg_type::TEXTOID | pg_type::VARCHAROID | pg_type::BPCHAROID => Kind::Text,
        pg_type::INT2OID
        | pg_type::INT4OID
        | pg_type::INT8OID
        | pg_type::FLOAT4OID
        | pg_type::FLOAT8OID
        | pg_type::NUMERICOID => Kind::Number,
        pg_type::BOOLOID => Kind::Boolean,
        pg_type::DATEOID | pg_type::TIMESTAMPOID | pg_type::TIMESTAMPTZOID => Kind::Date,
        pg_type::UUIDOID => Kind::Uuid,
        pg_type::JSONBOID => Kind::Json,
        _ => return None,
    })
}

/// The type a domain is over, or the type itself.
fn under(s: &mut Session, mut type_oid: Oid) -> SqlResult<Oid> {
    loop {
        let info = s.type_info(type_oid)?;
        if info.kind != TYPTYPE_DOMAIN {
            return Ok(type_oid);
        }
        type_oid = info.base;
    }
}

impl ValueType {
    /// What the search does with a type; it is an error if it does nothing.
    pub fn of(s: &mut Session, type_oid: Oid) -> SqlResult<ValueType> {
        let own = under(s, type_oid)?;
        if let Some(kind) = kind_of(own) {
            return Ok(ValueType { base: own, kind, array: false });
        }
        let info = s.type_info(own)?;
        // The types with a fixed length can have elements and are not arrays.
        if info.element.is_valid() && s.type_info(info.element)?.array == own {
            let base = under(s, info.element)?;
            if let Some(kind) = kind_of(base) {
                return Ok(ValueType { base, kind, array: true });
            }
        }
        let name = info.row.str(pg_type::TYPNAME)?.to_owned();
        Err(SqlError::new(
            states::FEATURE_NOT_SUPPORTED,
            format!("the search does not index values of type {name}"),
        ))
    }

    /// A value for the search.
    pub fn value(self, s: &mut Session, value: &Datum) -> SqlResult<Value> {
        if !self.array {
            return self.one(value);
        }
        let layout = s.type_info(self.base)?.layout;
        let elements = Array::from_datum(value, layout)?.values;
        let values = elements.iter().flatten().map(|v| self.one(v));
        Ok(Value::Array(values.collect::<SqlResult<_>>()?))
    }

    /// The value of one element, or of the type when it is not an array.
    pub fn one(self, value: &Datum) -> SqlResult<Value> {
        Ok(match (self.base, value) {
            (_, Datum::Bool(v)) => Value::Boolean(*v),
            (_, Datum::Int2(v)) => Value::Int32(i32::from(*v)),
            (pg_type::DATEOID, Datum::Int4(days)) => Value::DateTime(match *days {
                i32::MIN => -LAST_MS,
                i32::MAX => LAST_MS,
                days => within(i64::from(days) * DAY_MS + EPOCH_MS),
            }),
            (_, Datum::Int4(v)) => Value::Int32(*v),
            (pg_type::INT8OID, Datum::Int8(v)) => Value::Int64(*v),
            (_, Datum::Int8(micros)) => Value::DateTime(match *micros {
                i64::MIN => -LAST_MS,
                i64::MAX => LAST_MS,
                micros => within(micros.div_euclid(1000) + EPOCH_MS),
            }),
            (_, Datum::Float4(v)) => Value::Double(f64::from(*v)),
            (_, Datum::Float8(v)) => Value::Double(*v),
            (pg_type::NUMERICOID, v) => Value::Double(Numeric::from_bytes(v.as_bytes()?)?.to_f64()),
            (pg_type::UUIDOID, v) => {
                Value::Binary { subtype: UUID_SUBTYPE, bytes: v.as_bytes()?.to_vec() }
            }
            (pg_type::JSONBOID, v) => json(Container::new(v)?.as_item())?,
            // The spaces at the end of a `char` are not of its text.
            (pg_type::BPCHAROID, v) => Value::String(v.as_str()?.trim_end_matches(' ').to_owned()),
            (_, v) => Value::String(v.as_str()?.to_owned()),
        })
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// A value of a `jsonb`.
pub fn json(item: Item<'_>) -> SqlResult<Value> {
    Ok(match item {
        Item::Null => Value::Null,
        Item::Bool(v) => Value::Boolean(v),
        Item::String(v) => Value::String(text(v)),
        Item::Numeric(_) => {
            let number = item.numeric()?;
            // A whole number keeps all its digits.
            match number.to_integer::<i64>("bigint") {
                Ok(whole) if number.to_f64().fract() == 0.0 => Value::Int64(whole),
                _ => Value::Double(number.to_f64()),
            }
        }
        Item::Container(all) if all.is_object() => {
            let mut out = Document::new();
            for (key, value) in all.pairs() {
                out.push(text(key), json(value)?);
            }
            Value::Document(out)
        }
        Item::Container(all) => {
            Value::Array(all.elements().map(json).collect::<SqlResult<Vec<_>>>()?)
        }
    })
}
