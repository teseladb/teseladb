//! The checker `sql_equivalence` (025 FR-088, T082): the rows of a statement must be those of its equivalent
//! aggregation at the same mark, value by value, where the two semantics agree. Integers compare as integers
//! whatever their width, a null and a missing field are both null, and floats are equal within a relative tolerance
//! of [`FLOAT_TOLERANCE`]: a sum of doubles over another cut into fragments and pieces, or with its partial states
//! arriving in another order, may differ in its rounding (025 FR-007, FR-088). Everything else compares exactly.
//! The nearest rows of a statement of the vector family compare with those of its `$vectorSearch` place by place by
//! their distance ([`compare_nearest`], 026 FR-060).

use teseladb_bson::{Document, Value};
use teseladb_columns::record_batch::RecordBatch;
use teseladb_sqlplan::common::ScalarValue;

/// The checker's name.
pub const CHECKER: &str = "sql_equivalence";

/// How far apart, relative to the larger of the two, two floats may be and still be the same value (025 FR-088).
pub const FLOAT_TOLERANCE: f64 = 1e-12;

/// A value of a row, as both sides compare it.
#[derive(Debug, Clone, PartialEq)]
pub enum Cell {
    /// A null, or a missing field.
    Null,
    /// An integer of any width.
    Int(i64),
    /// A float, compared with [`same_float`].
    Float(f64),
    /// A text.
    Text(String),
    /// A value of another type, as its text.
    Other(String),
}

fn float(value: f64) -> Cell {
    Cell::Float(value)
}

/// Whether two floats are the same value: equal (infinities of one sign included), both not a number, or within
/// [`FLOAT_TOLERANCE`] of the larger magnitude.
pub fn same_float(a: f64, b: f64) -> bool {
    if a == b || (a.is_nan() && b.is_nan()) {
        return true;
    }
    if !a.is_finite() || !b.is_finite() {
        return false;
    }
    (a - b).abs() <= FLOAT_TOLERANCE * a.abs().max(b.abs())
}

/// Whether two cells are the same value: floats with [`same_float`], the rest exactly.
pub fn same_cell(a: &Cell, b: &Cell) -> bool {
    match (a, b) {
        (Cell::Float(a), Cell::Float(b)) => same_float(*a, *b),
        _ => a == b,
    }
}

fn same_row(a: &[Cell], b: &[Cell]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same_cell(a, b))
}

/// A value of the rows of a statement.
pub fn from_scalar(value: &ScalarValue) -> Cell {
    match value {
        _ if value.is_null() => Cell::Null,
        ScalarValue::Int8(Some(v)) => Cell::Int(i64::from(*v)),
        ScalarValue::Int16(Some(v)) => Cell::Int(i64::from(*v)),
        ScalarValue::Int32(Some(v)) => Cell::Int(i64::from(*v)),
        ScalarValue::Int64(Some(v)) => Cell::Int(*v),
        ScalarValue::UInt32(Some(v)) => Cell::Int(i64::from(*v)),
        ScalarValue::UInt64(Some(v)) => {
            i64::try_from(*v).map_or(Cell::Other(v.to_string()), Cell::Int)
        }
        ScalarValue::Float64(Some(v)) => float(*v),
        ScalarValue::Float32(Some(v)) => float(f64::from(*v)),
        ScalarValue::Utf8(Some(v))
        | ScalarValue::LargeUtf8(Some(v))
        | ScalarValue::Utf8View(Some(v)) => Cell::Text(v.clone()),
        other => Cell::Other(other.to_string()),
    }
}

/// A value of the documents of an aggregation.
pub fn from_value(value: Option<&Value>) -> Cell {
    match value {
        None | Some(Value::Null) => Cell::Null,
        Some(Value::Int32(v)) => Cell::Int(i64::from(*v)),
        Some(Value::Int64(v)) => Cell::Int(*v),
        Some(Value::Double(v)) => float(*v),
        Some(Value::String(v)) => Cell::Text(v.clone()),
        Some(other) => Cell::Other(format!("{other:?}")),
    }
}

/// The rows of `batches`.
pub fn sql_rows(batches: &[RecordBatch]) -> Result<Vec<Vec<Cell>>, String> {
    let mut rows = Vec::new();
    for batch in batches {
        for row in 0..batch.num_rows() {
            let cells = batch
                .columns()
                .iter()
                .map(|column| {
                    ScalarValue::try_from_array(column.as_ref(), row)
                        .map(|value| from_scalar(&value))
                        .map_err(|error| format!("a value of the statement: {error}"))
                })
                .collect::<Result<Vec<_>, _>>()?;
            rows.push(cells);
        }
    }
    Ok(rows)
}

/// The fields `fields` of each document of `docs`, in that order.
pub fn mql_rows(docs: &[Document], fields: &[&str]) -> Vec<Vec<Cell>> {
    docs.iter().map(|doc| fields.iter().map(|field| from_value(doc.get(field))).collect()).collect()
}

/// Whether the two answers are the same rows in the same order: the detail of the first difference otherwise.
pub fn compare(statement: &str, sql: &[Vec<Cell>], mql: &[Vec<Cell>]) -> Result<(), String> {
    if sql.len() != mql.len() {
        return Err(format!(
            "{statement}: {} rows, the aggregation gives {} ({sql:?} / {mql:?})",
            sql.len(),
            mql.len()
        ));
    }
    match sql.iter().zip(mql).position(|(a, b)| !same_row(a, b)) {
        None => Ok(()),
        Some(at) => Err(format!(
            "{statement}: row {at} is {:?}, the aggregation gives {:?}",
            sql[at], mql[at]
        )),
    }
}

/// What a row of a statement of the vector family is to its `$vectorSearch`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Nearness {
    /// A row the search may give, at this distance of the query.
    At(f64),
    /// A row the statement keeps that has no vector: its distance is null, so the exact order puts it after every row
    /// with one, and the search never gives it.
    NoVector,
    /// Any other row: one the statement does not keep.
    Outside,
}

/// Whether the rows of a statement of the vector family (026 FR-060), `sql`, are those of its `$vectorSearch`, `mql`:
/// none twice, nearest first, and at each place of the search's a row at the same distance of the query (`nearness`
/// of each). Rows at one distance may come in either order, and the last places may hold either of the rows tied there
/// (D-122). After them the statement gives `without` rows without a vector, in any order: those its `LIMIT` leaves room
/// for, which the exact order puts last and the search never gives. The search of the index completes its rows with
/// them as the exact order does (026 FR-053), so both plans give these rows. The detail of the first difference
/// otherwise.
pub fn compare_nearest(
    statement: &str,
    sql: &[i64],
    mql: &[i64],
    without: usize,
    nearness: impl Fn(i64) -> Nearness,
) -> Result<(), String> {
    if sql.len() != mql.len() + without {
        return Err(format!(
            "{statement}: {} rows, not {}: the {} of the search and {without} without a vector ({sql:?} / {mql:?})",
            sql.len(),
            mql.len() + without,
            mql.len()
        ));
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut last = f64::NEG_INFINITY;
    for (at, &a) in sql.iter().enumerate() {
        if !seen.insert(a) {
            return Err(format!("{statement}: row {at}, {a}, came twice ({sql:?})"));
        }
        let (got, want) = (nearness(a), mql.get(at).map(|&b| (b, nearness(b))));
        match (got, want) {
            (Nearness::At(d), Some((_, Nearness::At(w)))) if d == w && d >= last => last = d,
            (Nearness::NoVector, None) => {}
            (got, want) => {
                return Err(format!(
                    "{statement}: row {at} is {a} ({got:?}), the search gives {want:?} ({sql:?} / {mql:?})"
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn nearest_rows_agree_at_each_distance_whatever_the_order_of_ties() {
        let distance = |id: i64| match id {
            0 | 1 => Nearness::At(1.0),
            2 => Nearness::At(4.0),
            3 => Nearness::At(9.0),
            5 => Nearness::NoVector,
            _ => Nearness::Outside,
        };
        let none = |sql: &[i64], mql: &[i64]| compare_nearest("q", sql, mql, 0, distance);
        assert!(none(&[1, 0, 2], &[0, 1, 2]).is_ok());
        assert!(none(&[0], &[1]).is_ok(), "either of a tie last");
        assert!(none(&[0, 2], &[0, 3]).unwrap_err().contains("row 1"));
        assert!(none(&[2, 0], &[2, 0]).unwrap_err().contains("row 1"));
        assert!(none(&[0, 0], &[0, 1]).unwrap_err().contains("twice"));
        assert!(none(&[4], &[4]).is_err(), "a row it does not keep");
        assert!(none(&[0], &[]).unwrap_err().contains("1 rows"));
        assert!(none(&[], &[0]).unwrap_err().contains("0 rows"));
        // A row without a vector comes after the search's rows only, as many as the limit leaves room for.
        assert!(compare_nearest("q", &[2, 3, 5], &[2, 3], 1, distance).is_ok());
        assert!(compare_nearest("q", &[5, 2], &[2], 1, distance).unwrap_err().contains("row 0"));
        assert!(compare_nearest("q", &[2, 4], &[2], 1, distance).unwrap_err().contains("row 1"));
    }

    /// 026 FR-053: the plan does not change the rows, so a statement that gives fewer rows without a vector than the
    /// limit leaves room for, as the index once did, is caught.
    #[test]
    fn the_rows_without_a_vector_the_limit_leaves_room_for_are_demanded() {
        let distance = |id: i64| match id {
            2 => Nearness::At(4.0),
            5 | 6 => Nearness::NoVector,
            _ => Nearness::Outside,
        };
        assert!(compare_nearest("q", &[2, 5, 6], &[2], 2, distance).is_ok());
        assert!(
            compare_nearest("q", &[2, 6, 5], &[2], 2, distance).is_ok(),
            "either order of nulls"
        );
        let short = compare_nearest("q", &[2], &[2], 2, distance).unwrap_err();
        assert!(short.contains("1 rows") && short.contains("3"), "{short}");
        assert!(compare_nearest("q", &[2, 5], &[2], 2, distance).is_err());
        assert!(compare_nearest("q", &[2, 5, 6], &[2], 1, distance).is_err(), "past the limit");
    }

    #[test]
    fn integers_of_any_width_floats_within_the_tolerance_and_null_or_missing_compare_equal() {
        assert_eq!(from_scalar(&ScalarValue::Int32(Some(3))), from_value(Some(&Value::Int64(3))));
        assert!(same_cell(
            &from_scalar(&ScalarValue::Float64(Some(0.1 + 0.2))),
            &from_value(Some(&Value::Double(0.3)))
        ));
        assert_eq!(from_scalar(&ScalarValue::Int64(None)), from_value(None));
        assert_eq!(from_value(Some(&Value::Null)), Cell::Null);
        let doc = Document::new().with("_id", "a").with("s", 4i64);
        assert_eq!(
            mql_rows(&[doc], &["_id", "s", "x"]),
            vec![vec![Cell::Text("a".into()), Cell::Int(4), Cell::Null]]
        );
    }

    #[test]
    fn floats_are_the_same_within_a_relative_tolerance_of_one_in_a_trillion_and_nothing_else_is_loose()
     {
        // A sum of doubles added in another order differs in its last bits: it is still the same value.
        let terms: Vec<f64> = (1..=1_000).map(|i| 1.0 / f64::from(i)).collect();
        let forward = terms.iter().fold(0.0, |sum, term| sum + term);
        let backward = terms.iter().rev().fold(0.0, |sum, term| sum + term);
        assert!(same_float(forward, backward));
        let a = 123_456.789_f64;
        let near = a * (1.0 + 0.5e-12);
        let far = a * (1.0 + 2e-12);
        assert!(same_float(a, near) && same_float(near, a));
        assert!(!same_float(a, far) && !same_float(far, a));
        assert!(same_float(1e300 * (1.0 + 1e-13), 1e300), "the tolerance is relative");
        assert!(!same_float(1e-300, 2e-300), "and does not hide small values");
        assert!(same_float(0.0, -0.0) && same_float(f64::NAN, f64::NAN));
        assert!(same_float(f64::INFINITY, f64::INFINITY));
        assert!(!same_float(f64::INFINITY, f64::NEG_INFINITY) && !same_float(f64::INFINITY, 1e308));
        assert!(!same_float(f64::NAN, 1.0));
        let rows = |value: f64| vec![vec![Cell::Int(1), Cell::Float(value)]];
        assert!(compare("q", &rows(a), &rows(near)).is_ok());
        assert!(compare("q", &rows(a), &rows(far)).unwrap_err().contains("row 0"));
        assert!(compare("q", &rows(forward), &rows(backward)).is_ok());
        // Integers and texts stay exact.
        assert!(!same_cell(&Cell::Int(1_000_000_000_000), &Cell::Int(1_000_000_000_001)));
        assert!(!same_cell(&Cell::Text("a".into()), &Cell::Text("b".into())));
        assert!(!same_cell(&Cell::Float(1.0), &Cell::Int(1)));
    }

    #[test]
    fn a_missing_row_or_a_different_value_is_reported_with_the_statement() {
        let a = vec![vec![Cell::Int(1)]];
        let b = vec![vec![Cell::Int(2)]];
        assert!(compare("q", &a, &a).is_ok());
        assert!(compare("q", &a, &b).unwrap_err().contains("row 0"));
        assert!(compare("q", &a, &[]).unwrap_err().starts_with("q: 1 rows"));
    }
}
