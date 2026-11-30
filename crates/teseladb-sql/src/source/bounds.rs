//! The least and the greatest value of a SQL column from the bounds the column blocks keep of its
//! field (025, the original's `AggregateStatistics` for `min` and `max`), by the rules the decoder
//! reads values with ([`super::BatchDecoder`]): a column takes the values of the types it converts
//! and leaves the others NULL, which `min` and `max` pass over.
//!
//! | column      | takes                                  | from the bounds                        |
//! |-------------|----------------------------------------|----------------------------------------|
//! | `Int64`     | 32- and 64-bit integers                | the integers'                          |
//! | `Float64`   | doubles and integers (as doubles)      | both, unless a NaN or a zero decides   |
//! | `Timestamp` (milliseconds) | dates                   | the dates'                             |
//! | `Boolean`   | booleans                               | the booleans'                          |
//! | `Utf8`      | strings, and numbers as their text     | the strings', when no number is there  |
//!
//! Every conversion it uses keeps the order (an integer as a double never goes past a greater
//! one), so the least value of a column is the least of the converted least values. Any other
//! type of column, a NaN among the doubles (its place in the order is the kernel's), a least or
//! greatest double that is a zero (two zeros differ only by sign, which the order of the kernel may
//! not see) and a text column over numbers give no answer: the caller reads the rows.

use std::rc::Rc;

use teseladb_columns::array::{
    ArrayRef, BooleanArray, Float64Array, Int64Array, StringArray, TimestampMillisecondArray,
};
use teseladb_columns::datatypes::{DataType, TimeUnit};
use teseladb_keys::columns::Bounds;

/// The least and the greatest value a column of type `data_type` takes from values whose bounds
/// are `bounds`, each as an array of one row (NULL when it takes no value); `None` when the
/// bounds cannot say them.
#[must_use]
pub fn min_max(data_type: &DataType, bounds: &Bounds) -> Option<(ArrayRef, ArrayRef)> {
    match data_type {
        DataType::Int64 => {
            let (lo, hi) = split(bounds.ints);
            Some((Rc::new(Int64Array::from(vec![lo])), Rc::new(Int64Array::from(vec![hi]))))
        }
        DataType::Float64 => {
            if bounds.nan {
                return None;
            }
            // Integers as the decoder converts them.
            #[expect(
                clippy::cast_precision_loss,
                reason = "the decoder converts a 64-bit integer to a double the same way"
            )]
            let ints = bounds.ints.map(|(lo, hi)| (lo as f64, hi as f64));
            let both = match (bounds.doubles, ints) {
                (Some((a, b)), Some((c, d))) => Some((
                    if c.total_cmp(&a).is_lt() { c } else { a },
                    if b.total_cmp(&d).is_lt() { d } else { b },
                )),
                (one, other) => one.or(other),
            };
            if both.is_some_and(|(lo, hi)| lo == 0.0 || hi == 0.0) {
                return None;
            }
            let (lo, hi) = split(both);
            Some((Rc::new(Float64Array::from(vec![lo])), Rc::new(Float64Array::from(vec![hi]))))
        }
        DataType::Timestamp(TimeUnit::Millisecond, zone) => {
            let (lo, hi) = split(bounds.dates);
            let array = |v: Option<i64>| -> ArrayRef {
                let a = TimestampMillisecondArray::from(vec![v]);
                Rc::new(match zone {
                    Some(zone) => a.with_timezone(zone.clone()),
                    None => a,
                })
            };
            Some((array(lo), array(hi)))
        }
        DataType::Boolean => {
            let (lo, hi) = split(bounds.booleans);
            Some((Rc::new(BooleanArray::from(vec![lo])), Rc::new(BooleanArray::from(vec![hi]))))
        }
        DataType::Utf8 => {
            if bounds.ints.is_some() || bounds.doubles.is_some() || bounds.nan || bounds.decimals {
                return None;
            }
            let (lo, hi) = match &bounds.strings {
                Some((lo, hi)) => (Some(lo.as_str()), Some(hi.as_str())),
                None => (None, None),
            };
            Some((Rc::new(StringArray::from(vec![lo])), Rc::new(StringArray::from(vec![hi]))))
        }
        _ => None,
    }
}

fn split<T>(bounds: Option<(T, T)>) -> (Option<T>, Option<T>) {
    match bounds {
        Some((lo, hi)) => (Some(lo), Some(hi)),
        None => (None, None),
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_bson::{Document, RawDoc, Value};
    use teseladb_columns::array::{Array, RecordBatch};
    use teseladb_columns::compute::{max, max_boolean, max_string, min, min_boolean, min_string};
    use teseladb_columns::datatypes::{Field, Schema};

    use super::*;
    use crate::source::BatchDecoder;

    /// Documents with field `v` of each value of `values`, decoded into a column of `data_type`
    /// (the oracle), and the bounds of those values.
    fn decoded(values: &[Value], data_type: &DataType) -> (RecordBatch, Bounds) {
        let schema = Rc::new(Schema::new(vec![Field::new("v", data_type.clone(), true)]));
        let mut decoder = BatchDecoder::new(schema, None);
        let mut bounds = Bounds::default();
        for v in values {
            let bytes = Document::new().with("v", v.clone()).to_bytes().unwrap();
            decoder.push_row(&bytes).unwrap();
            if let Some(raw) = RawDoc::from_bytes(&bytes).unwrap().get("v") {
                bounds.add(&raw);
            }
        }
        (decoder.finish().unwrap(), bounds)
    }

    fn one<T: Array + 'static>(a: &ArrayRef) -> &T {
        a.as_any().downcast_ref::<T>().expect("the column's type")
    }

    #[test]
    fn the_bounds_give_the_least_and_greatest_value_the_column_takes() {
        let mixed = vec![
            Value::Int32(-4),
            Value::Int64(90),
            Value::Double(2.5),
            Value::Double(-7.25),
            Value::String("b".into()),
            Value::String("a".into()),
            Value::Boolean(true),
            Value::DateTime(1_700_000_000_000),
            Value::DateTime(1_600_000_000_000),
            Value::Null,
        ];
        // Int64: the integers only, the rest NULL.
        let (batch, b) = decoded(&mixed, &DataType::Int64);
        let (lo, hi) = min_max(&DataType::Int64, &b).unwrap();
        let col = one::<Int64Array>(batch.column(0));
        assert_eq!(
            (one::<Int64Array>(&lo).value(0), one::<Int64Array>(&hi).value(0)),
            (min(col).unwrap(), max(col).unwrap())
        );
        // Float64: the doubles and the integers.
        let (batch, b) = decoded(&mixed, &DataType::Float64);
        let (lo, hi) = min_max(&DataType::Float64, &b).unwrap();
        let col = one::<Float64Array>(batch.column(0));
        assert_eq!(one::<Float64Array>(&lo).value(0), min(col).unwrap());
        assert_eq!(one::<Float64Array>(&hi).value(0), max(col).unwrap());
        // Timestamps.
        let ts = DataType::Timestamp(TimeUnit::Millisecond, None);
        let (batch, b) = decoded(&mixed, &ts);
        let (lo, hi) = min_max(&ts, &b).unwrap();
        let col = one::<TimestampMillisecondArray>(batch.column(0));
        assert_eq!(one::<TimestampMillisecondArray>(&lo).value(0), min(col).unwrap());
        assert_eq!(one::<TimestampMillisecondArray>(&hi).value(0), max(col).unwrap());
        // Booleans.
        let (batch, b) =
            decoded(&[Value::Boolean(true), Value::Boolean(false)], &DataType::Boolean);
        let (lo, hi) = min_max(&DataType::Boolean, &b).unwrap();
        let col = one::<BooleanArray>(batch.column(0));
        assert_eq!(one::<BooleanArray>(&lo).value(0), min_boolean(col).unwrap());
        assert_eq!(one::<BooleanArray>(&hi).value(0), max_boolean(col).unwrap());
        // Text over strings only (a date is NULL there).
        let texts =
            [Value::String("pear".into()), Value::String("apple".into()), Value::DateTime(5)];
        let (batch, b) = decoded(&texts, &DataType::Utf8);
        let (lo, hi) = min_max(&DataType::Utf8, &b).unwrap();
        let col = one::<StringArray>(batch.column(0));
        assert_eq!(one::<StringArray>(&lo).value(0), min_string(col).unwrap());
        assert_eq!(one::<StringArray>(&hi).value(0), max_string(col).unwrap());
    }

    #[test]
    fn a_column_without_values_has_null_bounds_and_what_the_bounds_cannot_say_gives_none() {
        let (_, b) = decoded(&[Value::String("x".into()), Value::Null], &DataType::Int64);
        let (lo, hi) = min_max(&DataType::Int64, &b).unwrap();
        assert!(lo.is_null(0) && hi.is_null(0), "no integer: NULL, as `min` over NULLs");
        // Numbers in a text column become their text: their order is not the text's.
        let (_, b) = decoded(&[Value::Int32(10), Value::Int32(9)], &DataType::Utf8);
        assert!(min_max(&DataType::Utf8, &b).is_none());
        // A NaN, or a zero at a bound, among the doubles.
        let (_, b) = decoded(&[Value::Double(f64::NAN), Value::Double(1.0)], &DataType::Float64);
        assert!(min_max(&DataType::Float64, &b).is_none());
        let (_, b) = decoded(&[Value::Double(-0.0), Value::Double(1.0)], &DataType::Float64);
        assert!(min_max(&DataType::Float64, &b).is_none());
        // A type of column the bounds keep nothing for.
        assert!(min_max(&DataType::Binary, &Bounds::default()).is_none());
        let micros = DataType::Timestamp(TimeUnit::Microsecond, None);
        assert!(min_max(&micros, &Bounds::default()).is_none());
    }
}
