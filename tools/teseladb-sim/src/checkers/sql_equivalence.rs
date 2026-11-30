//! The checker `sql_equivalence` (025 FR-088, T082): the rows of a statement must be those of its equivalent
//! aggregation at the same mark, value by value, where the two semantics agree. Integers compare as integers
//! whatever their width, floats to the sixth decimal, a null and a missing field are both null.

use teseladb_bson::{Document, Value};
use teseladb_columns::record_batch::RecordBatch;
use teseladb_sqlplan::common::ScalarValue;

/// The checker's name.
pub const CHECKER: &str = "sql_equivalence";

/// A value of a row, as both sides compare it.
#[derive(Debug, Clone, PartialEq)]
pub enum Cell {
    /// A null, or a missing field.
    Null,
    /// An integer of any width.
    Int(i64),
    /// A float, rounded to the sixth decimal.
    Float(i64),
    /// A text.
    Text(String),
    /// A value of another type, as its text.
    Other(String),
}

/// A float as its millionths, so equal sums computed in another order compare equal.
fn float(value: f64) -> Cell {
    Cell::Float((value * 1e6).round() as i64)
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
    match sql.iter().zip(mql).position(|(a, b)| a != b) {
        None => Ok(()),
        Some(at) => Err(format!(
            "{statement}: row {at} is {:?}, the aggregation gives {:?}",
            sql[at], mql[at]
        )),
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn integers_of_any_width_floats_by_their_millionths_and_null_or_missing_compare_equal() {
        assert_eq!(from_scalar(&ScalarValue::Int32(Some(3))), from_value(Some(&Value::Int64(3))));
        assert_eq!(
            from_scalar(&ScalarValue::Float64(Some(0.1 + 0.2))),
            from_value(Some(&Value::Double(0.3)))
        );
        assert_eq!(from_scalar(&ScalarValue::Int64(None)), from_value(None));
        assert_eq!(from_value(Some(&Value::Null)), Cell::Null);
        let doc = Document::new().with("_id", "a").with("s", 4i64);
        assert_eq!(
            mql_rows(&[doc], &["_id", "s", "x"]),
            vec![vec![Cell::Text("a".into()), Cell::Int(4), Cell::Null]]
        );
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
