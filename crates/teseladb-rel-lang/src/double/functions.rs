//! The few functions of the types that the tests use, with the errors of the real ones.

use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::{
    Datum, FnCall, Oid, PgFn, Session, SqlError, SqlResult, array::Array, record, states,
};

type Value = SqlResult<Option<Datum>>;

fn invalid(of: &str, text: &str) -> SqlError {
    let message = format!("invalid input syntax for type {of}: \"{text}\"");
    SqlError::new(states::INVALID_TEXT_REPRESENTATION, message)
}

macro_rules! read {
    ($($name:ident: $type:ty = $of:literal),*) => {
        $(fn $name(_: &mut Session, call: &mut FnCall<'_>) -> Value {
            let text = call.arg_str(0)?;
            let value: $type = text.trim().parse().map_err(|_| invalid($of, text))?;
            Ok(Some(value.into()))
        })*
    };
}

read!(int2in: i16 = "smallint", int4in: i32 = "integer", int8in: i64 = "bigint");

fn boolin(_: &mut Session, call: &mut FnCall<'_>) -> Value {
    match call.arg_str(0)? {
        "t" | "true" => Ok(Some(true.into())),
        "f" | "false" => Ok(Some(false.into())),
        text => Err(invalid("boolean", text)),
    }
}

fn same(_: &mut Session, call: &mut FnCall<'_>) -> Value {
    Ok(Some(call.arg(0)?.clone()))
}

macro_rules! write {
    ($($name:ident = $as:ident),*) => {
        $(fn $name(_: &mut Session, call: &mut FnCall<'_>) -> Value {
            Ok(Some(Datum::text(call.$as(0)?.to_string())))
        })*
    };
}

write!(int2out = arg_i16, int4out = arg_i32, int8out = arg_i64, oidout = arg_oid);

fn tidout(_: &mut Session, call: &mut FnCall<'_>) -> Value {
    let halves = call.arg_bytes(0)?.chunks(2).map(|h| u32::from(h[0]) | u32::from(h[1]) << 8);
    let halves: Vec<u32> = halves.collect();
    Ok(Some(Datum::text(format!("({},{})", halves[0] << 16 | halves[1], halves[2]))))
}

fn boolout(_: &mut Session, call: &mut FnCall<'_>) -> Value {
    Ok(Some(Datum::text(if call.arg_bool(0)? { "t" } else { "f" })))
}

macro_rules! arithmetic {
    ($($name:ident = $method:ident),*) => {
        $(fn $name(_: &mut Session, call: &mut FnCall<'_>) -> Value {
            let value = call.arg_i32(0)?.$method(call.arg_i32(1)?);
            let code = states::NUMERIC_VALUE_OUT_OF_RANGE;
            value.map(|v| Some(v.into())).ok_or_else(|| SqlError::new(code, "integer out of range"))
        })*
    };
}

arithmetic!(int4pl = checked_add, int4mi = checked_sub, int4mul = checked_mul);

fn divisor(call: &FnCall<'_>) -> SqlResult<i32> {
    match call.arg_i32(1)? {
        0 => Err(SqlError::new(states::DIVISION_BY_ZERO, "division by zero")),
        n => Ok(n),
    }
}

fn int4div(_: &mut Session, call: &mut FnCall<'_>) -> Value {
    Ok(Some((call.arg_i32(0)? / divisor(call)?).into()))
}

fn int4mod(_: &mut Session, call: &mut FnCall<'_>) -> Value {
    Ok(Some((call.arg_i32(0)? % divisor(call)?).into()))
}

macro_rules! compare {
    ($($name:ident: $as:ident $op:tt),*) => {
        $(fn $name(_: &mut Session, call: &mut FnCall<'_>) -> Value {
            Ok(Some((call.$as(0)? $op call.$as(1)?).into()))
        })*
    };
}

compare!(int4eq: arg_i32 ==, int4ne: arg_i32 !=, int4lt: arg_i32 <, int4le: arg_i32 <=, int4gt: arg_i32 >,
    int4ge: arg_i32 >=, texteq: arg_str ==, textne: arg_str !=, booleq: arg_bool ==);

fn textcat(_: &mut Session, call: &mut FnCall<'_>) -> Value {
    Ok(Some(Datum::text(format!("{}{}", call.arg_str(0)?, call.arg_str(1)?))))
}

fn written(s: &mut Session, value: Option<&Datum>, of: Oid, null: &str) -> SqlResult<String> {
    let Some(value) = value else { return Ok(null.to_owned()) };
    let output = s.type_info(of)?.io[1];
    let text = s.call(output, Oid::INVALID, &[Some(value.clone())])?.expect("a text");
    let text = text.as_str()?;
    let quote = text.is_empty() || text.contains([' ', ',', '(', ')', '"', '{', '}']);
    Ok(if quote { format!("\"{text}\"") } else { text.to_owned() })
}

fn record_out(s: &mut Session, call: &mut FnCall<'_>) -> Value {
    let (desc, row) = record::deform(s, call.arg(0)?)?;
    let mut parts = Vec::new();
    for (column, value) in desc.attributes.iter().zip(&row.0).filter(|(c, _)| !c.dropped) {
        parts.push(written(s, value.as_ref(), column.type_oid, "")?);
    }
    Ok(Some(Datum::text(format!("({})", parts.join(",")))))
}

/// Only an array of one dimension of a type of this file.
fn array_out(s: &mut Session, call: &mut FnCall<'_>) -> Value {
    let value = call.arg(0)?;
    let head = Array::from_datum(value, s.type_info(pg_type::TEXTOID)?.layout);
    let element = match head {
        Ok(array) => array.element,
        Err(_) => pg_type::INT4OID,
    };
    let array = Array::from_datum(value, s.type_info(element)?.layout)?;
    let mut parts = Vec::new();
    for value in &array.values {
        parts.push(written(s, value.as_ref(), element, "NULL")?);
    }
    let start = array.lower.first().copied().unwrap_or(1);
    let bounds = match start {
        1 => String::new(),
        _ => format!("[{start}:{}]=", start + array.values.len() as i32 - 1),
    };
    Ok(Some(Datum::text(format!("{bounds}{{{}}}", parts.join(",")))))
}

fn record_in(_: &mut Session, call: &mut FnCall<'_>) -> Value {
    let text = call.arg_str(0)?;
    if call.arg_oid(1)? != pg_type::RECORDOID && !text.trim_start().starts_with('(') {
        let message = format!("malformed record literal: \"{text}\"");
        let error = SqlError::new(states::INVALID_TEXT_REPRESENTATION, message);
        return Err(error.detail("Missing left parenthesis."));
    }
    Err(SqlError::unsupported("input of anonymous composite types is not implemented"))
}

/// All of them, by `prosrc`.
pub const FUNCTIONS: [(&str, PgFn); 40] = [
    ("tidout", tidout),
    ("xidout", oidout),
    ("cidout", oidout),
    // One that needs a snapshot to read at.
    ("reads", |s, _| s.txn().active_snapshot(s).map(|_| Some(1.into()))),
    ("int2in", int2in),
    ("int2out", int2out),
    ("int4in", int4in),
    ("int4out", int4out),
    ("int8in", int8in),
    ("int8out", int8out),
    ("oidout", oidout),
    ("boolin", boolin),
    ("boolout", boolout),
    ("textin", same),
    ("textout", same),
    ("varcharin", same),
    ("varcharout", same),
    ("unknownin", same),
    ("unknownout", same),
    ("namein", same),
    ("nameout", same),
    ("record_out", record_out),
    ("array_out", array_out),
    ("void_out", |_, _| Ok(Some(Datum::text("")))),
    ("int4pl", int4pl),
    ("int4mi", int4mi),
    ("int4mul", int4mul),
    ("int4div", int4div),
    ("int4mod", int4mod),
    ("int4eq", int4eq),
    ("int4ne", int4ne),
    ("int4lt", int4lt),
    ("int4le", int4le),
    ("int4gt", int4gt),
    ("int4ge", int4ge),
    ("texteq", texteq),
    ("textne", textne),
    ("booleq", booleq),
    ("textcat", textcat),
    ("record_in", record_in),
];
