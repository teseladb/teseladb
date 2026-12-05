//! The values of the BI tools' protocol: the type of each column ([`bi_type`]), each BSON value of a row as the
//! protocol carries it ([`bi_value`], [`bi_value_of`]), and a bound parameter back to BSON ([`bson_param`]).

use super::*;

/// The type the BI protocol announces for a column of type `ty` (`contracts/bi-wire.md`, "Tipos").
#[must_use]
pub fn bi_type(ty: &DataType) -> ColumnType {
    // A vector is announced as text, its value `[v1,v2,…]` (026 FR-059).
    if teseladb_sql::types::vector_dimensions(ty).is_some() {
        return ColumnType::Utf8;
    }
    match ty {
        DataType::Boolean => ColumnType::Boolean,
        DataType::Int8
        | DataType::Int16
        | DataType::Int32
        | DataType::Int64
        | DataType::UInt8
        | DataType::UInt16
        | DataType::UInt32
        | DataType::UInt64 => ColumnType::Int64,
        DataType::Float32 | DataType::Float64 => ColumnType::Float64,
        DataType::Decimal32(_, s)
        | DataType::Decimal64(_, s)
        | DataType::Decimal128(_, s)
        | DataType::Decimal256(_, s) => {
            ColumnType::Decimal { scale: u8::try_from(*s).unwrap_or(0) }
        }
        DataType::Timestamp(..) => ColumnType::Timestamp,
        DataType::Date32 | DataType::Date64 => ColumnType::Date,
        DataType::FixedSizeBinary(12) => ColumnType::ObjectId,
        DataType::Binary
        | DataType::LargeBinary
        | DataType::BinaryView
        | DataType::FixedSizeBinary(_) => ColumnType::Binary,
        DataType::List(f) | DataType::LargeList(f) | DataType::FixedSizeList(f, _) => {
            ColumnType::List(Box::new(bi_type(f.data_type())))
        }
        DataType::Interval(_) | DataType::Duration(_) => ColumnType::Interval,
        DataType::Time32(_) | DataType::Time64(_) => ColumnType::Time,
        DataType::Struct(_) | DataType::Map(..) => ColumnType::Struct,
        _ => ColumnType::Utf8,
    }
}

/// `value` as relaxed Extended JSON.
pub(super) fn json(value: &Value) -> String {
    let doc = Document::new().with("v", value.clone());
    let Ok(bytes) = doc.to_bytes() else { return String::new() };
    let Ok(raw) = RawDoc::from_bytes(&bytes) else { return String::new() };
    let text = teseladb_bson::extjson::to_relaxed(raw);
    // `{"v":<value>}` → `<value>`; the writer may put a blank after the colon.
    text.strip_prefix("{\"v\":")
        .and_then(|t| t.strip_suffix('}'))
        .map_or_else(String::new, |t| t.trim().to_owned())
}

/// The digits of decimal `d` at `scale` digits after the point; `None` for NaN, an infinity or more digits than an
/// `i128` holds.
pub(super) fn unscaled(d: Decimal128, scale: u8) -> Option<i128> {
    let Decimal::Finite { negative, coefficient, exponent } = d.classify() else { return None };
    let shift = exponent + i32::from(scale);
    let c = i128::try_from(coefficient).ok()?;
    let magnitude = if shift >= 0 {
        c.checked_mul(10i128.checked_pow(u32::try_from(shift).ok()?)?)?
    } else {
        c / 10i128.checked_pow(u32::try_from(-shift).ok()?)?
    };
    Some(if negative { -magnitude } else { magnitude })
}

/// The BSON value of a column of type `ty` as a value of the BI protocol, made to fit the type the column is announced
/// as, so that its text and binary forms are those of that type. A value that does not fit it (a text in a column of
/// integers of a collection without a declared schema, a decimal past the precision of its column) is NULL (DV-111):
/// written as text under a type of fixed size it would break the client's reader in binary, and in text its parser.
/// Text, documents and lists of documents take any value, as their text.
#[must_use]
pub fn bi_value(value: &Value, ty: &ColumnType) -> BiValue {
    if matches!(value, Value::Null | Value::Undefined) {
        return BiValue::Null;
    }
    match ty {
        ColumnType::Boolean => match value {
            Value::Boolean(b) => BiValue::Bool(*b),
            _ => BiValue::Null,
        },
        ColumnType::Int64 => match value {
            Value::Int32(n) => BiValue::Int64(i64::from(*n)),
            Value::Int64(n) => BiValue::Int64(*n),
            Value::Double(x) => BiValue::Int64(*x as i64),
            _ => BiValue::Null,
        },
        ColumnType::Float64 => match value {
            Value::Int32(n) => BiValue::Float64(f64::from(*n)),
            Value::Int64(n) => BiValue::Float64(*n as f64),
            Value::Double(x) => BiValue::Float64(*x),
            _ => BiValue::Null,
        },
        ColumnType::Decimal { scale } => {
            let digits = match value {
                Value::Decimal128(d) => unscaled(*d, *scale),
                Value::Int32(n) => i128::from(*n).checked_mul(10i128.pow(u32::from(*scale))),
                Value::Int64(n) => i128::from(*n).checked_mul(10i128.pow(u32::from(*scale))),
                _ => None,
            };
            digits.map_or(BiValue::Null, |unscaled| BiValue::Decimal { unscaled, scale: *scale })
        }
        ColumnType::Timestamp => match value {
            Value::DateTime(ms) => BiValue::Timestamp(ms.saturating_mul(1_000)),
            _ => BiValue::Null,
        },
        ColumnType::Date => match value {
            Value::DateTime(ms) => {
                BiValue::Date(i32::try_from(ms.div_euclid(MS_PER_DAY)).unwrap_or(i32::MAX))
            }
            _ => BiValue::Null,
        },
        ColumnType::ObjectId => match value {
            Value::ObjectId(id) => BiValue::ObjectId(*id),
            _ => BiValue::Null,
        },
        ColumnType::Binary => match value {
            Value::Binary { bytes, .. } => BiValue::Binary(bytes.clone()),
            _ => BiValue::Null,
        },
        ColumnType::List(item) if !matches!(**item, ColumnType::Struct | ColumnType::List(_)) => {
            match value {
                Value::Array(items) => {
                    BiValue::List(items.iter().map(|v| bi_value(v, item)).collect())
                }
                _ => BiValue::Null,
            }
        }
        ColumnType::Interval => interval_of(value).unwrap_or(BiValue::Null),
        // Microseconds since midnight; [`bi_value_of`] brings the other units to them.
        ColumnType::Time => integer_of(value).map_or(BiValue::Null, BiValue::Time),
        ColumnType::Struct | ColumnType::List(_) => BiValue::Json(json(value)),
        ColumnType::Utf8 => match value {
            Value::String(s) => BiValue::Utf8(s.clone()),
            other => BiValue::Utf8(json(other)),
        },
    }
}

/// The integer of a value the command writes for a time or a duration: the number itself, or its text (the command
/// writes the scalars it has no BSON type for as their text, which for these is the count of their unit).
fn integer_of(value: &Value) -> Option<i64> {
    match value {
        Value::Int64(n) => Some(*n),
        Value::Int32(n) => Some(i64::from(*n)),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// How many microseconds one of `unit` is, as a multiplier and a divisor.
fn micros_of(unit: TimeUnit) -> (i64, i64) {
    match unit {
        TimeUnit::Second => (1_000_000, 1),
        TimeUnit::Millisecond => (1_000, 1),
        TimeUnit::Microsecond => (1, 1),
        TimeUnit::Nanosecond => (1, 1_000),
    }
}

/// The value of a column of type `data_type`, announced as `ty`, as a value of the BI protocol: [`bi_value`], with the
/// times of day and the durations brought from their column's unit to the protocol's microseconds.
#[must_use]
pub fn bi_value_of(value: &Value, data_type: &DataType, ty: &ColumnType) -> BiValue {
    let unit = match data_type {
        DataType::Time32(unit) | DataType::Time64(unit) | DataType::Duration(unit) => *unit,
        vector if teseladb_sql::types::vector_dimensions(vector).is_some() => {
            return vector_text(value).map_or(BiValue::Null, BiValue::Utf8);
        }
        _ => return bi_value(value, ty),
    };
    let Some(count) = integer_of(value) else { return BiValue::Null };
    let (times, by) = micros_of(unit);
    let micros = count.saturating_mul(times) / by;
    match data_type {
        DataType::Duration(_) => BiValue::Interval { months: 0, days: 0, micros },
        _ => BiValue::Time(micros),
    }
}

/// The text `[v1,v2,…]` of a vector as the `sql` command writes it (026 FR-059): a BSON vector of float32, or an array
/// of numbers for a row with a NULL component, which reads `NULL`. Each component is the shortest text that reads
/// back as the same Float32. `None` for NULL and for any other value.
fn vector_text(value: &Value) -> Option<String> {
    use teseladb_sql::types::{VECTOR_FLOAT32, VECTOR_SUBTYPE};
    let components: Vec<Option<f32>> = match value {
        Value::Binary { subtype: VECTOR_SUBTYPE, bytes } => match bytes.as_slice() {
            [VECTOR_FLOAT32, 0, rest @ ..] if rest.len() % 4 == 0 => {
                rest.as_chunks::<4>().0.iter().map(|c| Some(f32::from_le_bytes(*c))).collect()
            }
            _ => return None,
        },
        Value::Array(items) => items
            .iter()
            .map(|item| match item {
                Value::Double(v) => Some(Some(*v as f32)),
                Value::Int32(v) => Some(Some(*v as f32)),
                Value::Int64(v) => Some(Some(*v as f32)),
                Value::Null => Some(None),
                _ => None,
            })
            .collect::<Option<_>>()?,
        _ => return None,
    };
    let parts: Vec<String> = components
        .into_iter()
        .map(|c| c.map_or_else(|| "NULL".to_owned(), |v| v.to_string()))
        .collect();
    Some(format!("[{}]", parts.join(",")))
}

/// The interval of the document the `sql` command writes for one (`months`, `days`, `nanos`), with its time in
/// microseconds as the protocol counts it; `None` for anything else.
fn interval_of(value: &Value) -> Option<BiValue> {
    let Value::Document(doc) = value else { return None };
    let number = |key: &str| match doc.get(key) {
        Some(Value::Int64(n)) => Some(*n),
        Some(Value::Int32(n)) => Some(i64::from(*n)),
        _ => None,
    };
    Some(BiValue::Interval {
        months: i32::try_from(number("months")?).ok()?,
        days: i32::try_from(number("days")?).ok()?,
        micros: number("nanos")? / 1_000,
    })
}

/// A parameter of the BI protocol as the BSON value the `sql` command takes for `$n`.
#[must_use]
pub fn bson_param(value: &BiValue) -> Value {
    match value {
        BiValue::Null => Value::Null,
        BiValue::Bool(b) => Value::Boolean(*b),
        BiValue::Int64(n) => Value::Int64(*n),
        BiValue::Float64(x) => Value::Double(*x),
        BiValue::Decimal { unscaled, scale } => {
            let exponent = -i32::from(*scale);
            Decimal128::from_parts(*unscaled < 0, unscaled.unsigned_abs(), exponent)
                .map_or_else(|| Value::String(decimal_text(*unscaled, *scale)), Value::Decimal128)
        }
        BiValue::Utf8(s) => Value::String(s.clone()),
        BiValue::Timestamp(micros) => Value::DateTime(micros.div_euclid(1_000)),
        BiValue::Date(days) => Value::DateTime(i64::from(*days).saturating_mul(MS_PER_DAY)),
        BiValue::ObjectId(id) => Value::ObjectId(*id),
        BiValue::Binary(bytes) => Value::Binary { subtype: 0, bytes: bytes.clone() },
        BiValue::Json(text) => {
            let wrapped = format!("{{\"v\":{text}}}");
            teseladb_bson::extjson::parse(&wrapped)
                .ok()
                .and_then(|mut d| d.remove("v"))
                .unwrap_or_else(|| Value::String(text.clone()))
        }
        BiValue::List(items) => Value::Array(items.iter().map(bson_param).collect()),
        // As text the statement casts: `$1::interval`, `$1::time`.
        BiValue::Interval { months, days, micros } => {
            Value::String(format!("{months} mons {days} days {micros} microseconds"))
        }
        BiValue::Time(_) => Value::String(
            teseladb_sqlwire::types::to_text(value, &ColumnType::Time, Default::default())
                .unwrap_or_default(),
        ),
    }
}

/// The text of a decimal: its digits with the point `scale` from the right.
pub(super) fn decimal_text(unscaled: i128, scale: u8) -> String {
    let digits = unscaled.unsigned_abs().to_string();
    let scale = usize::from(scale);
    let sign = if unscaled < 0 { "-" } else { "" };
    if scale == 0 {
        return format!("{sign}{digits}");
    }
    let padded = format!("{digits:0>width$}", width = scale + 1);
    let (int, frac) = padded.split_at(padded.len() - scale);
    format!("{sign}{int}.{frac}")
}
