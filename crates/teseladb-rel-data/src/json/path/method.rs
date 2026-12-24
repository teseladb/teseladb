//! The methods of a path that give one value from another.

use teseladb_rel_core::ids::pg_collation::DEFAULT_COLLATION_OID;
use teseladb_rel_core::{Datum, Session, SqlError, SqlResult, functions as f, states};
use teseladb_rel_types::float::parse_f64;
use teseladb_rel_types::ids::parse_bool;
use teseladb_rel_types::numeric::{self, Numeric, make_typmod};
use teseladb_rel_types::numutils::{parse_i32, parse_i64};

use super::datetime;
use super::exec::{Exec, Outcome, Run, Sink, error};
use super::flat::Node;
use super::kind::Kind;
use super::value::Value;

/// What a method gives, or the error of its argument.
type Given = SqlResult<Result<Value, SqlError>>;

fn wrong(message: String) -> Given {
    Ok(Err(error(states::NON_NUMERIC_SQL_JSON_ITEM, message)))
}

/// The error of a value a method does not take.
fn only(kind: Kind, what: &str) -> Given {
    wrong(format!("jsonpath item method .{}() can only be applied to {what}", kind.name()))
}

fn invalid(text: &str, kind: Kind, type_name: &str) -> Given {
    let name = kind.name();
    wrong(format!(
        "argument \"{text}\" of jsonpath item method .{name}() is invalid for type {type_name}"
    ))
}

fn not_finite(kind: Kind) -> Given {
    wrong(format!("NaN or Infinity is not allowed for jsonpath item method .{}()", kind.name()))
}

/// The text of a number or of a string.
fn plain(value: &Value) -> SqlResult<Option<String>> {
    Ok(match value {
        Value::Number(bytes) => Some(Numeric::from_bytes(bytes)?.to_text()),
        Value::String(text) => Some(String::from_utf8_lossy(text).into_owned()),
        _ => None,
    })
}

impl Exec<'_> {
    /// Runs a method that gives one value.
    pub fn method(
        &mut self,
        s: &mut Session,
        node: &Node<'_>,
        value: &Value,
        found: Sink<'_>,
    ) -> Run {
        let given = match node.kind {
            Kind::Abs | Kind::Floor | Kind::Ceiling => round(node.kind, value),
            Kind::Double => double(node.kind, value),
            Kind::Bigint | Kind::Integer => integer(node.kind, value),
            Kind::Boolean => boolean(node.kind, value),
            Kind::Decimal | Kind::Number => decimal(node, value),
            Kind::StringFunc => string(s, node.kind, value),
            Kind::Datetime
            | Kind::Date
            | Kind::Time
            | Kind::TimeTz
            | Kind::Timestamp
            | Kind::TimestampTz => datetime::method(s, node, value, self.zoned),
            Kind::Replace
            | Kind::Lower
            | Kind::Upper
            | Kind::Ltrim
            | Kind::Rtrim
            | Kind::Btrim
            | Kind::Initcap
            | Kind::SplitPart => change(s, node, value),
            other => {
                Err(SqlError::internal(format!("unrecognized jsonpath item type: {}", other as u8)))
            }
        };
        match given? {
            Err(e) => self.fail(|| e),
            Ok(_) if !node.has_next() && found.is_none() => Ok(Outcome::Found),
            Ok(value) => self.next(s, node, &value, found),
        }
    }
}

/// `.abs()`, `.floor()` and `.ceiling()`.
fn round(kind: Kind, value: &Value) -> Given {
    let Some(number) = value.number()? else { return only(kind, "a numeric value") };
    if kind == Kind::Abs {
        return Ok(Ok(number.abs().into()));
    }
    let whole = numeric::trunc(number.clone(), 0)?;
    // What the decimals leave out goes one further away from zero.
    let further = match (kind, numeric::compare(&number, &whole)) {
        (Kind::Floor, std::cmp::Ordering::Less) => -1_i64,
        (Kind::Ceiling, std::cmp::Ordering::Greater) => 1,
        _ => return Ok(Ok(whole.into())),
    };
    Ok(Ok(numeric::add(&whole, &Numeric::from(further))?.into()))
}

fn double(kind: Kind, value: &Value) -> Given {
    const DIGITS: usize = 15;
    let Some(text) = plain(value)? else { return only(kind, "a string or numeric value") };
    let Ok(number) = parse_f64(&text) else { return invalid(&text, kind, "double precision") };
    if !number.is_finite() {
        return not_finite(kind);
    }
    Ok(Ok(match value {
        // A number stays as it was.
        Value::Number(_) => value.clone(),
        _ => Numeric::from_f64(number, DIGITS)?.into(),
    }))
}

/// `.bigint()` and `.integer()`. A number is rounded, and a string cannot have decimals.
fn integer(kind: Kind, value: &Value) -> Given {
    let Some(text) = plain(value)? else { return only(kind, "a string or numeric value") };
    let big = kind == Kind::Bigint;
    let type_name = if big { "bigint" } else { "integer" };
    let read = match value.number()? {
        Some(n) if big => n.to_integer::<i64>(type_name),
        Some(n) => n.to_integer::<i32>(type_name).map(i64::from),
        None if big => parse_i64(&text),
        None => parse_i32(&text).map(i64::from),
    };
    match read {
        Ok(n) => Ok(Ok(Numeric::from(n).into())),
        Err(_) => invalid(&text, kind, type_name),
    }
}

fn boolean(kind: Kind, value: &Value) -> Given {
    if let Value::Bool(v) = value {
        return Ok(Ok(Value::Bool(*v)));
    }
    let Some(text) = plain(value)? else {
        return only(kind, "a boolean, string, or numeric value");
    };
    let read = match value {
        Value::Number(_) => parse_i32(&text).ok().map(|n| n != 0),
        _ => parse_bool(&text),
    };
    match read {
        Some(v) => Ok(Ok(Value::Bool(v))),
        None => invalid(&text, kind, "boolean"),
    }
}

/// `.decimal()` and `.number()`.
fn decimal(node: &Node<'_>, value: &Value) -> Given {
    let kind = node.kind;
    let Some(text) = plain(value)? else { return only(kind, "a string or numeric value") };
    let number = match value.number()? {
        Some(number) => number,
        None => match numeric::parse(&text, -1) {
            Ok(number) => number,
            Err(_) => return invalid(&text, kind, "numeric"),
        },
    };
    if number.is_special() {
        return not_finite(kind);
    }
    let precision = if kind == Kind::Decimal { node.left()? } else { None };
    let Some(precision) = precision else { return Ok(Ok(number.into())) };
    let mut limits = [0, 0];
    let parts = [("precision", Some(precision)), ("scale", node.right()?)];
    for (limit, (what, arg)) in limits.iter_mut().zip(parts) {
        let Some(arg) = arg else { continue };
        *limit = match arg.number()?.to_integer::<i32>("integer") {
            Ok(n) => n,
            Err(_) => {
                return wrong(format!(
                    "{what} of jsonpath item method .{}() is out of range for type integer",
                    kind.name()
                ));
            }
        };
    }
    let type_mod = match make_typmod(limits[0], limits[1]) {
        Ok(type_mod) => type_mod,
        Err(e) => return Ok(Err(e)),
    };
    match numeric::parse(&text, type_mod) {
        Ok(number) => Ok(Ok(number.into())),
        Err(_) => invalid(&text, kind, "numeric"),
    }
}

fn string(s: &mut Session, kind: Kind, value: &Value) -> Given {
    Ok(Ok(match value {
        Value::String(_) => value.clone(),
        Value::Bool(v) => Value::text(if *v { b"true".as_slice() } else { b"false" }),
        Value::Moment(moment) => Value::text(datetime::to_text(s, moment)?),
        Value::Number(bytes) => Value::text(Numeric::from_bytes(bytes)?.to_text().into_bytes()),
        Value::Null | Value::Container(_) => {
            return only(kind, "a boolean, string, numeric, or datetime value");
        }
    }))
}

/// The methods that are functions of `text`.
fn change(s: &mut Session, node: &Node<'_>, value: &Value) -> Given {
    let kind = node.kind;
    let parameter = |what: String| Ok(Err(error(states::INVALID_PARAMETER_VALUE, what)));
    let Value::String(text) = value else {
        let name = kind.name();
        return parameter(format!(
            "jsonpath item method .{name}() can only be applied to a string"
        ));
    };
    let text_of = |node: Node<'_>| Ok::<_, SqlError>(Some(Datum::bytes(node.text()?)));
    let mut args = vec![Some(Datum::bytes(text))];
    let function = match kind {
        Kind::Lower => f::F_LOWER_TEXT,
        Kind::Upper => f::F_UPPER_TEXT,
        Kind::Initcap => f::F_INITCAP,
        Kind::Replace => {
            let (from, to) = node.args()?;
            args.extend([text_of(from)?, text_of(to)?]);
            f::F_REPLACE
        }
        Kind::SplitPart => {
            let (separator, field) = node.args()?;
            let Ok(field) = field.number()?.to_integer::<i32>("integer") else {
                return parameter(format!(
                    "field position of jsonpath item method .{}() is out of range for type integer",
                    kind.name()
                ));
            };
            if field == 0 {
                return parameter(format!(
                    "field position of jsonpath item method .{}() must not be zero",
                    kind.name()
                ));
            }
            args.extend([text_of(separator)?, Some(field.into())]);
            f::F_SPLIT_PART
        }
        _ => {
            let characters = node.left()?;
            let both = match kind {
                Kind::Ltrim => [f::F_LTRIM_TEXT, f::F_LTRIM_TEXT_TEXT],
                Kind::Rtrim => [f::F_RTRIM_TEXT, f::F_RTRIM_TEXT_TEXT],
                _ => [f::F_BTRIM_TEXT, f::F_BTRIM_TEXT_TEXT],
            };
            match characters {
                Some(characters) => {
                    args.push(text_of(characters)?);
                    both[1]
                }
                None => both[0],
            }
        }
    };
    let changed = s.call(function, DEFAULT_COLLATION_OID, &args)?;
    let changed = changed.ok_or_else(|| SqlError::internal("a function of text gave a null"))?;
    Ok(Ok(Value::text(changed.as_bytes()?)))
}
