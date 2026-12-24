//! How the values of a type go in a document.

use std::rc::Rc;

use teseladb_rel_core::ids::{pg_cast, pg_type as t};
use teseladb_rel_core::{
    CacheId, Datum, Oid, Session, SqlError, SqlResult, functions as f, states,
};

use crate::support::call::IoKind;
use crate::support::typcache::base_type;
use crate::support::{Func, Io};

/// The kinds of values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Category {
    /// Any null.
    Null,
    /// `boolean`.
    Bool,
    /// A number: goes as it is unless it is not finite.
    Numeric,
    /// `date`, `timestamp` and `timestamptz`: go in the format of the standard of dates of XML Schema.
    Datetime,
    /// `json`, and `jsonb` in a text.
    Json,
    /// `jsonb` in another.
    Jsonb,
    /// An array.
    Array,
    /// A row.
    Composite,
    /// A type with a cast to `json`.
    Cast,
    /// Any other: goes as a string.
    Other,
}

/// How to write the values of a type.
#[derive(Clone, Debug)]
pub struct Categorized {
    /// Their kind.
    pub category: Category,
    /// The type, or the one under it if it is a domain.
    pub type_oid: Oid,
    /// The function of the cast to `json`.
    pub cast: Oid,
}

impl Categorized {
    /// That of the nulls.
    pub const NULL: Categorized =
        Categorized { category: Category::Null, type_oid: Oid::INVALID, cast: Oid::INVALID };

    /// Finds how to write a type, in a `jsonb` or in a text.
    pub fn new(s: &mut Session, type_oid: Oid, binary: bool) -> SqlResult<Categorized> {
        let type_oid = base_type(s, type_oid)?;
        let mut cast = Oid::INVALID;
        let category = match type_oid {
            t::BOOLOID => Category::Bool,
            t::INT2OID | t::INT4OID | t::INT8OID | t::FLOAT4OID | t::FLOAT8OID | t::NUMERICOID => {
                Category::Numeric
            }
            t::DATEOID | t::TIMESTAMPOID | t::TIMESTAMPTZOID => Category::Datetime,
            t::JSONOID => Category::Json,
            t::JSONBOID if binary => Category::Jsonb,
            t::JSONBOID => Category::Json,
            t::ANYARRAYOID | t::ANYCOMPATIBLEARRAYOID | t::RECORDARRAYOID => Category::Array,
            _ => {
                let info = s.type_info(type_oid)?;
                let array = info.element.is_valid()
                    && info.row.oid(t::TYPSUBSCRIPT)? == f::F_ARRAY_SUBSCRIPT_HANDLER;
                if array {
                    Category::Array
                } else if info.kind == t::TYPTYPE_COMPOSITE || type_oid == t::RECORDOID {
                    Category::Composite
                } else {
                    cast = json_cast(s, type_oid)?;
                    if cast.is_valid() { Category::Cast } else { Category::Other }
                }
            }
        };
        Ok(Categorized { category, type_oid, cast })
    }

    /// The type of an argument, which has to be known.
    pub fn of_argument(s: &mut Session, type_oid: Oid, binary: bool) -> SqlResult<Categorized> {
        if !type_oid.is_valid() {
            return Err(SqlError::new(
                states::INVALID_PARAMETER_VALUE,
                "could not determine input data type",
            ));
        }
        Categorized::new(s, type_oid, binary)
    }

    /// Whether its values cannot be keys.
    pub fn not_a_key(&self) -> bool {
        matches!(
            self.category,
            Category::Array
                | Category::Composite
                | Category::Json
                | Category::Jsonb
                | Category::Cast
        )
    }

    /// The text its output function gives.
    pub fn output(&self, s: &mut Session, value: &Datum) -> SqlResult<Rc<[u8]>> {
        match (self.type_oid, value) {
            // The function of these gives the value.
            (t::TEXTOID | t::VARCHAROID | t::BPCHAROID, Datum::Bytes(b)) => Ok(b.clone()),
            _ => Io::new(s, self.type_oid, IoKind::Output)?.write(s, value),
        }
    }

    /// The document its cast gives.
    pub fn cast(&self, s: &mut Session, value: &Datum) -> SqlResult<Datum> {
        let allowed = s.call(
            f::F_HAS_FUNCTION_PRIVILEGE_OID_TEXT,
            Oid::INVALID,
            &[Some(self.cast.into()), Some("EXECUTE".into())],
        )?;
        if !allowed.is_some_and(|v| v.as_bool().unwrap_or(false)) {
            let name = s.function(self.cast)?.name.clone();
            return Err(SqlError::new(
                states::INSUFFICIENT_PRIVILEGE,
                format!("permission denied for function {name}"),
            ));
        }
        Func::new(s, self.cast)?.value(s, Oid::INVALID, &[Some(value.clone())])
    }
}

/// The first identifier of what a user makes. The types that come with the server do not have casts to `json`.
const FIRST_NORMAL: u32 = 16_384;

fn json_cast(s: &mut Session, type_oid: Oid) -> SqlResult<Oid> {
    if type_oid.0 < FIRST_NORMAL {
        return Ok(Oid::INVALID);
    }
    let keys = [type_oid.into(), t::JSONOID.into()];
    match s.lookup(CacheId::Castsourcetarget, &keys)? {
        Some(row) if row.char(pg_cast::CASTMETHOD)? == b'f' => row.oid(pg_cast::CASTFUNC),
        _ => Ok(Oid::INVALID),
    }
}

/// A date or an instant in the format of XML Schema: the one of ISO 8601 with a `T`, and the minutes of the zone.
pub fn datetime_text(s: &mut Session, value: &Datum, type_oid: Oid) -> SqlResult<Vec<u8>> {
    const STYLE: &str = "datestyle";
    let style = s.guc.get(STYLE).map(str::to_owned);
    if style.as_deref() != Some("ISO, MDY") {
        s.guc.set(STYLE, "ISO, MDY");
    }
    let text = Io::new(s, type_oid, IoKind::Output).and_then(|mut io| io.write(s, value));
    match style {
        Some(style) if style != "ISO, MDY" => s.guc.set(STYLE, &style),
        Some(_) => {}
        None => s.guc.clear(STYLE),
    }
    Ok(from_iso(&text?, type_oid))
}

/// Changes the text of ISO 8601 for that of XML Schema.
pub fn from_iso(text: &[u8], type_oid: Oid) -> Vec<u8> {
    let mut out = text.to_vec();
    if matches!(type_oid, t::TIMESTAMPOID | t::TIMESTAMPTZOID)
        && out.contains(&b':')
        && let Some(space) = out.iter().position(|b| *b == b' ')
    {
        out[space] = b'T';
    }
    if matches!(type_oid, t::TIMETZOID | t::TIMESTAMPTZOID) {
        let start = out.iter().position(|b| *b == b':').unwrap_or(out.len());
        let sign = out[start..].iter().position(|b| matches!(b, b'+' | b'-')).map(|n| n + start);
        if let Some(sign) = sign {
            let hours = out[sign + 1..].iter().take_while(|b| b.is_ascii_digit()).count();
            let end = sign + 1 + hours;
            if out.get(end) != Some(&b':') {
                out.splice(end..end, *b":00");
            }
        }
    }
    out
}
