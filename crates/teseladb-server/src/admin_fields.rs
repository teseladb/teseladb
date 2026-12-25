//! The fields of the requests of the administration port: each reader says which field is wrong and what it takes.

use crate::error::{BAD_VALUE, CommandError};
use teseladb_bson::{Document, Value};

/// A request that cannot be done as it came.
pub fn bad(msg: impl Into<String>) -> CommandError {
    CommandError::new(BAD_VALUE, msg)
}

/// A field that has to be there and is not.
#[must_use]
pub fn missing(request: &str, field: &str) -> CommandError {
    bad(format!("{request} needs {field}"))
}

/// A field that holds something else than `expected`.
#[must_use]
pub fn wrong(path: &str, expected: &str) -> CommandError {
    bad(format!("{path} must be {expected}"))
}

/// A string.
///
/// # Errors
///
/// It is of another type.
pub fn string<'a>(d: &'a Document, of: &str, field: &str) -> Result<Option<&'a str>, CommandError> {
    match d.get(field) {
        None => Ok(None),
        Some(Value::String(s)) => Ok(Some(s)),
        Some(_) => Err(wrong(&format!("{of}.{field}"), "a string")),
    }
}

/// A list.
///
/// # Errors
///
/// It is of another type.
pub fn array<'a>(
    d: &'a Document,
    of: &str,
    field: &str,
) -> Result<Option<&'a [Value]>, CommandError> {
    match d.get(field) {
        None => Ok(None),
        Some(Value::Array(a)) => Ok(Some(a)),
        Some(_) => Err(wrong(&format!("{of}.{field}"), "a list")),
    }
}

/// `true` or `false`; `null` as if it were not there.
///
/// # Errors
///
/// It is of another type.
pub fn boolean(d: &Document, of: &str, field: &str) -> Result<Option<bool>, CommandError> {
    match d.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Boolean(b)) => Ok(Some(*b)),
        Some(_) => Err(wrong(&format!("{of}.{field}"), "true or false")),
    }
}

/// A whole number, of any numeric type.
///
/// # Errors
///
/// It is of another type, or has a fraction.
pub fn int(d: &Document, of: &str, field: &str) -> Result<Option<i64>, CommandError> {
    let path = || format!("{of}.{field}");
    d.get(field).map(|v| whole(v).ok_or_else(|| wrong(&path(), "a whole number"))).transpose()
}

/// The whole number that a value is, if it is one.
#[must_use]
pub fn whole(v: &Value) -> Option<i64> {
    /// The whole numbers that a double has without a gap.
    const EXACT: f64 = 9_007_199_254_740_992.0;
    match v {
        Value::Int32(n) => Some(i64::from(*n)),
        Value::Int64(n) => Some(*n),
        // Whole and within what an i64 holds.
        Value::Double(x) if x.fract() == 0.0 && x.abs() <= EXACT => Some(*x as i64),
        _ => None,
    }
}

/// `v` as the commands of the administration write it: a text between quotes and a list between brackets.
pub(crate) fn show(v: &Value) -> String {
    match v {
        Value::String(s) => format!("{s:?}"),
        Value::Double(n) => n.to_string(),
        Value::Int32(n) => n.to_string(),
        Value::Int64(n) => n.to_string(),
        Value::Boolean(b) => b.to_string(),
        Value::Array(all) => {
            let all: Vec<String> = all.iter().map(show).collect();
            format!("[{}]", all.join(", "))
        }
        Value::Document(d) => {
            let all: Vec<String> = d.iter().map(|(k, v)| format!("{k}: {}", show(v))).collect();
            format!("{{{}}}", all.join(", "))
        }
        _ => String::new(),
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    fn says<T: std::fmt::Debug>(r: Result<T, CommandError>, text: &str) {
        assert_eq!(r.unwrap_err().errmsg, text);
    }

    #[test]
    fn a_field_is_read_by_its_type_and_refused_by_its_name() {
        let d = Document::new()
            .with("s", "x")
            .with("n", 7)
            .with("half", 1.5)
            .with("two", 2.0)
            .with("far", 1e300)
            .with("b", true)
            .with("none", Value::Null)
            .with("a", Value::Array(vec![Value::Int32(1)]));
        assert_eq!(string(&d, "r", "s").unwrap(), Some("x"));
        assert_eq!(string(&d, "r", "gone").unwrap(), None);
        says(string(&d, "r", "n"), "r.n must be a string");
        assert_eq!(array(&d, "r", "a").unwrap().map(<[Value]>::len), Some(1));
        assert!(array(&d, "r", "gone").unwrap().is_none());
        says(array(&d, "r", "s"), "r.s must be a list");
        assert_eq!(boolean(&d, "r", "b").unwrap(), Some(true));
        assert_eq!(boolean(&d, "r", "none").unwrap(), None);
        says(boolean(&d, "r", "n"), "r.n must be true or false");
        assert_eq!(int(&d, "r", "n").unwrap(), Some(7));
        assert_eq!(int(&d, "r", "two").unwrap(), Some(2));
        assert_eq!(int(&d, "r", "gone").unwrap(), None);
        says(int(&d, "r", "half"), "r.half must be a whole number");
        says(int(&d, "r", "far"), "r.far must be a whole number");
        assert_eq!(missing("r", "f").errmsg, "r needs f");
    }
}
