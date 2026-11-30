// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

use std::fmt::Display;
use teseladb_columns::array::{ArrayRef, RecordBatch};
use teseladb_columns::error::ArrowError;
use teseladb_columns::util::pretty::pretty_format_batches_with_options;

/// Converts a vector or array into an ArrayRef.
pub trait IntoArrayRef {
    /// The values as an array.
    fn into_array_ref(self) -> ArrayRef;
}

/// Batches drawn as a table of text.
pub fn format_batches(results: &[RecordBatch]) -> Result<impl Display, ArrowError> {
    let options = teseladb_columns::util::display::FormatOptions::new()
        .with_display_error(true)
        .with_null("")
        .with_date_format(Some("%Y-%m-%d"))
        .with_datetime_format(Some("%Y-%m-%dT%H:%M:%S%.f"))
        .with_timestamp_format(Some("%Y-%m-%dT%H:%M:%S%.f"))
        .with_timestamp_tz_format(None)
        .with_time_format(Some("%H:%M:%S%.f"))
        .with_duration_format(teseladb_columns::util::display::DurationFormat::Pretty)
        .with_types_info(false);

    pretty_format_batches_with_options(results, &options)
}

/// Compares formatted output of a record batch with an expected
/// vector of strings, with the result of pretty formatting record
/// batches. This is a macro so errors appear on the correct line
///
/// Designed so that failure output can be directly copy/pasted
/// into the test code as expected results.
///
/// Expects to be called about like this:
///
/// `assert_batches_eq!(expected_lines: &[&str], batches: &[RecordBatch])`
///
/// # Example
/// ```
/// # use std::rc::Rc;
/// # use teseladb_columns::record_batch::RecordBatch;
/// # use teseladb_columns::array::{ArrayRef, Int32Array};
/// # use teseladb_sqlplan::assert_batches_eq;
/// let col: ArrayRef = Rc::new(Int32Array::from(vec![1, 2]));
/// let batch = RecordBatch::try_from_iter([("column", col)]).unwrap();
/// // Expected output is a vec of strings
/// let expected = vec![
///     "+--------+",
///     "| column |",
///     "+--------+",
///     "| 1      |",
///     "| 2      |",
///     "+--------+",
/// ];
/// // compare the formatted output of the record batch with the expected output
/// assert_batches_eq!(expected, &[batch]);
/// ```
#[macro_export]
macro_rules! assert_batches_eq {
    ($EXPECTED_LINES: expr, $CHUNKS: expr) => {
        let expected_lines: Vec<String> = $EXPECTED_LINES.iter().map(|&s| s.into()).collect();

        let formatted = $crate::common::test_util::format_batches($CHUNKS).unwrap().to_string();

        let actual_lines: Vec<&str> = formatted.trim().lines().collect();

        assert_eq!(
            expected_lines, actual_lines,
            "\n\nexpected:\n\n{:#?}\nactual:\n\n{:#?}\n\n",
            expected_lines, actual_lines
        );
    };
}

/// Batches drawn as a table of text, in a string.
pub fn batches_to_string(batches: &[RecordBatch]) -> String {
    let actual = format_batches(batches).unwrap().to_string();

    actual.trim().to_string()
}

/// Batches drawn as a table of text whose rows are sorted, in a string.
pub fn batches_to_sort_string(batches: &[RecordBatch]) -> String {
    let actual_lines = format_batches(batches).unwrap().to_string();

    let mut actual_lines: Vec<&str> = actual_lines.trim().lines().collect();

    // sort except for header + footer
    let num_lines = actual_lines.len();
    if num_lines > 3 {
        actual_lines.as_mut_slice()[2..num_lines - 1].sort_unstable()
    }

    actual_lines.join("\n")
}

/// Compares formatted output of a record batch with an expected
/// vector of strings in a way that order does not matter.
/// This is a macro so errors appear on the correct line
///
/// See [`assert_batches_eq`] for more details and example.
///
/// Expects to be called about like this:
///
/// `assert_batch_sorted_eq!(expected_lines: &[&str], batches: &[RecordBatch])`
#[macro_export]
macro_rules! assert_batches_sorted_eq {
    ($EXPECTED_LINES: expr, $CHUNKS: expr) => {
        let mut expected_lines: Vec<String> = $EXPECTED_LINES.iter().map(|&s| s.into()).collect();

        // sort except for header + footer
        let num_lines = expected_lines.len();
        if num_lines > 3 {
            expected_lines.as_mut_slice()[2..num_lines - 1].sort_unstable()
        }

        let formatted = $crate::common::test_util::format_batches($CHUNKS).unwrap().to_string();
        // fix for windows: \r\n -->

        let mut actual_lines: Vec<&str> = formatted.trim().lines().collect();

        // sort except for header + footer
        let num_lines = actual_lines.len();
        if num_lines > 3 {
            actual_lines.as_mut_slice()[2..num_lines - 1].sort_unstable()
        }

        assert_eq!(
            expected_lines, actual_lines,
            "\n\nexpected:\n\n{:#?}\nactual:\n\n{:#?}\n\n",
            expected_lines, actual_lines
        );
    };
}

/// A macro to assert that one string is contained within another with
/// a nice error message if they are not.
///
/// Usage: `assert_contains!(actual, expected)`
///
/// Is a macro so test error
/// messages are on the same line as the failure;
///
/// Both arguments must be convertible into Strings ([`Into`]<[`String`]>)
#[macro_export]
macro_rules! assert_contains {
    ($ACTUAL: expr, $EXPECTED: expr) => {
        let actual_value: String = $ACTUAL.into();
        let expected_value: String = $EXPECTED.into();
        assert!(
            actual_value.contains(&expected_value),
            "Can not find expected in actual.\n\nExpected:\n{}\n\nActual:\n{}",
            expected_value,
            actual_value
        );
    };
}

/// A macro to assert that one string is NOT contained within another with
/// a nice error message if they are.
///
/// Usage: `assert_not_contains!(actual, unexpected)`
///
/// Is a macro so test error
/// messages are on the same line as the failure;
///
/// Both arguments must be convertible into Strings ([`Into`]<[`String`]>)
#[macro_export]
macro_rules! assert_not_contains {
    ($ACTUAL: expr, $UNEXPECTED: expr) => {
        let actual_value: String = $ACTUAL.into();
        let unexpected_value: String = $UNEXPECTED.into();
        assert!(
            !actual_value.contains(&unexpected_value),
            "Found unexpected in actual.\n\nUnexpected:\n{}\n\nActual:\n{}",
            unexpected_value,
            actual_value
        );
    };
}

/// An array of a type from the values of an expression.
#[macro_export]
macro_rules! create_array {
    (Boolean, $values: expr) => {
        std::rc::Rc::new(teseladb_columns::array::BooleanArray::from($values))
    };
    (Int8, $values: expr) => {
        std::rc::Rc::new(teseladb_columns::array::Int8Array::from($values))
    };
    (Int16, $values: expr) => {
        std::rc::Rc::new(teseladb_columns::array::Int16Array::from($values))
    };
    (Int32, $values: expr) => {
        std::rc::Rc::new(teseladb_columns::array::Int32Array::from($values))
    };
    (Int64, $values: expr) => {
        std::rc::Rc::new(teseladb_columns::array::Int64Array::from($values))
    };
    (UInt8, $values: expr) => {
        std::rc::Rc::new(teseladb_columns::array::UInt8Array::from($values))
    };
    (UInt16, $values: expr) => {
        std::rc::Rc::new(teseladb_columns::array::UInt16Array::from($values))
    };
    (UInt32, $values: expr) => {
        std::rc::Rc::new(teseladb_columns::array::UInt32Array::from($values))
    };
    (UInt64, $values: expr) => {
        std::rc::Rc::new(teseladb_columns::array::UInt64Array::from($values))
    };
    (Float32, $values: expr) => {
        std::rc::Rc::new(teseladb_columns::array::Float32Array::from($values))
    };
    (Float64, $values: expr) => {
        std::rc::Rc::new(teseladb_columns::array::Float64Array::from($values))
    };
    (Utf8, $values: expr) => {
        std::rc::Rc::new(teseladb_columns::array::StringArray::from($values))
    };
}

/// Creates a record batch from literal slice of values, suitable for rapid
/// testing and development.
///
/// **Deprecated**: prefer the upstream macro from `arrow`,
/// [`teseladb_columns::array::record_batch`], which now supports both the literal slice
/// form shown below and a variable/expression form.
///
/// Example:
/// ```
/// use teseladb_columns::array::record_batch;
/// let batch = record_batch!(
///     ("a", Int32, vec![1, 2, 3]),
///     ("b", Float64, vec![Some(4.0), None, Some(5.0)]),
///     ("c", Utf8, vec!["alpha", "beta", "gamma"])
/// );
/// ```
#[deprecated(since = "55.0.0", note = "Use `teseladb_columns::array::record_batch` instead")]
#[macro_export]
macro_rules! record_batch {
    ($(($name: expr, $type: ident, $values: expr)),*) => {
        {
            let schema = std::rc::Rc::new(teseladb_columns::datatypes::Schema::new(vec![
                $(
                    teseladb_columns::datatypes::Field::new($name, teseladb_columns::datatypes::DataType::$type, true),
                )*
            ]));

            let batch = teseladb_columns::array::RecordBatch::try_new(
                schema,
                vec![$(
                    $crate::create_array!($type, $values),
                )*]
            );

            batch
        }
    }
}

/// Arrays from vectors, slices and arrays of native values.
pub mod array_conversion {
    use teseladb_columns::array::ArrayRef;

    use super::IntoArrayRef;

    impl IntoArrayRef for Vec<bool> {
        fn into_array_ref(self) -> ArrayRef {
            create_array!(Boolean, self)
        }
    }

    impl IntoArrayRef for Vec<Option<bool>> {
        fn into_array_ref(self) -> ArrayRef {
            create_array!(Boolean, self)
        }
    }

    impl IntoArrayRef for &[bool] {
        fn into_array_ref(self) -> ArrayRef {
            create_array!(Boolean, self.to_vec())
        }
    }

    impl IntoArrayRef for &[Option<bool>] {
        fn into_array_ref(self) -> ArrayRef {
            create_array!(Boolean, self.to_vec())
        }
    }

    impl IntoArrayRef for Vec<i8> {
        fn into_array_ref(self) -> ArrayRef {
            create_array!(Int8, self)
        }
    }

    impl IntoArrayRef for Vec<Option<i8>> {
        fn into_array_ref(self) -> ArrayRef {
            create_array!(Int8, self)
        }
    }

    impl IntoArrayRef for &[i8] {
        fn into_array_ref(self) -> ArrayRef {
            create_array!(Int8, self.to_vec())
        }
    }

    impl IntoArrayRef for &[Option<i8>] {
        fn into_array_ref(self) -> ArrayRef {
            create_array!(Int8, self.to_vec())
        }
    }

    impl IntoArrayRef for Vec<i16> {
        fn into_array_ref(self) -> ArrayRef {
            create_array!(Int16, self)
        }
    }

    impl IntoArrayRef for Vec<Option<i16>> {
        fn into_array_ref(self) -> ArrayRef {
            create_array!(Int16, self)
        }
    }

    impl IntoArrayRef for &[i16] {
        fn into_array_ref(self) -> ArrayRef {
            create_array!(Int16, self.to_vec())
        }
    }

    impl IntoArrayRef for &[Option<i16>] {
        fn into_array_ref(self) -> ArrayRef {
            create_array!(Int16, self.to_vec())
        }
    }

    impl IntoArrayRef for Vec<i32> {
        fn into_array_ref(self) -> ArrayRef {
            create_array!(Int32, self)
        }
    }

    impl IntoArrayRef for Vec<Option<i32>> {
        fn into_array_ref(self) -> ArrayRef {
            create_array!(Int32, self)
        }
    }

    impl IntoArrayRef for &[i32] {
        fn into_array_ref(self) -> ArrayRef {
            create_array!(Int32, self.to_vec())
        }
    }

    impl IntoArrayRef for &[Option<i32>] {
        fn into_array_ref(self) -> ArrayRef {
            create_array!(Int32, self.to_vec())
        }
    }

    impl IntoArrayRef for Vec<i64> {
        fn into_array_ref(self) -> ArrayRef {
            create_array!(Int64, self)
        }
    }

    impl IntoArrayRef for Vec<Option<i64>> {
        fn into_array_ref(self) -> ArrayRef {
            create_array!(Int64, self)
        }
    }

    impl IntoArrayRef for &[i64] {
        fn into_array_ref(self) -> ArrayRef {
            create_array!(Int64, self.to_vec())
        }
    }

    impl IntoArrayRef for &[Option<i64>] {
        fn into_array_ref(self) -> ArrayRef {
            create_array!(Int64, self.to_vec())
        }
    }

    impl IntoArrayRef for Vec<u8> {
        fn into_array_ref(self) -> ArrayRef {
            create_array!(UInt8, self)
        }
    }

    impl IntoArrayRef for Vec<Option<u8>> {
        fn into_array_ref(self) -> ArrayRef {
            create_array!(UInt8, self)
        }
    }

    impl IntoArrayRef for &[u8] {
        fn into_array_ref(self) -> ArrayRef {
            create_array!(UInt8, self.to_vec())
        }
    }

    impl IntoArrayRef for &[Option<u8>] {
        fn into_array_ref(self) -> ArrayRef {
            create_array!(UInt8, self.to_vec())
        }
    }

    impl IntoArrayRef for Vec<u16> {
        fn into_array_ref(self) -> ArrayRef {
            create_array!(UInt16, self)
        }
    }

    impl IntoArrayRef for Vec<Option<u16>> {
        fn into_array_ref(self) -> ArrayRef {
            create_array!(UInt16, self)
        }
    }

    impl IntoArrayRef for &[u16] {
        fn into_array_ref(self) -> ArrayRef {
            create_array!(UInt16, self.to_vec())
        }
    }

    impl IntoArrayRef for &[Option<u16>] {
        fn into_array_ref(self) -> ArrayRef {
            create_array!(UInt16, self.to_vec())
        }
    }

    impl IntoArrayRef for Vec<u32> {
        fn into_array_ref(self) -> ArrayRef {
            create_array!(UInt32, self)
        }
    }

    impl IntoArrayRef for Vec<Option<u32>> {
        fn into_array_ref(self) -> ArrayRef {
            create_array!(UInt32, self)
        }
    }

    impl IntoArrayRef for &[u32] {
        fn into_array_ref(self) -> ArrayRef {
            create_array!(UInt32, self.to_vec())
        }
    }

    impl IntoArrayRef for &[Option<u32>] {
        fn into_array_ref(self) -> ArrayRef {
            create_array!(UInt32, self.to_vec())
        }
    }

    impl IntoArrayRef for Vec<u64> {
        fn into_array_ref(self) -> ArrayRef {
            create_array!(UInt64, self)
        }
    }

    impl IntoArrayRef for Vec<Option<u64>> {
        fn into_array_ref(self) -> ArrayRef {
            create_array!(UInt64, self)
        }
    }

    impl IntoArrayRef for &[u64] {
        fn into_array_ref(self) -> ArrayRef {
            create_array!(UInt64, self.to_vec())
        }
    }

    impl IntoArrayRef for &[Option<u64>] {
        fn into_array_ref(self) -> ArrayRef {
            create_array!(UInt64, self.to_vec())
        }
    }

    impl IntoArrayRef for Vec<f32> {
        fn into_array_ref(self) -> ArrayRef {
            create_array!(Float32, self)
        }
    }

    impl IntoArrayRef for Vec<Option<f32>> {
        fn into_array_ref(self) -> ArrayRef {
            create_array!(Float32, self)
        }
    }

    impl IntoArrayRef for &[f32] {
        fn into_array_ref(self) -> ArrayRef {
            create_array!(Float32, self.to_vec())
        }
    }

    impl IntoArrayRef for &[Option<f32>] {
        fn into_array_ref(self) -> ArrayRef {
            create_array!(Float32, self.to_vec())
        }
    }

    impl IntoArrayRef for Vec<f64> {
        fn into_array_ref(self) -> ArrayRef {
            create_array!(Float64, self)
        }
    }

    impl IntoArrayRef for Vec<Option<f64>> {
        fn into_array_ref(self) -> ArrayRef {
            create_array!(Float64, self)
        }
    }

    impl IntoArrayRef for &[f64] {
        fn into_array_ref(self) -> ArrayRef {
            create_array!(Float64, self.to_vec())
        }
    }

    impl IntoArrayRef for &[Option<f64>] {
        fn into_array_ref(self) -> ArrayRef {
            create_array!(Float64, self.to_vec())
        }
    }

    impl IntoArrayRef for Vec<&str> {
        fn into_array_ref(self) -> ArrayRef {
            create_array!(Utf8, self)
        }
    }

    impl IntoArrayRef for Vec<Option<&str>> {
        fn into_array_ref(self) -> ArrayRef {
            create_array!(Utf8, self)
        }
    }

    impl IntoArrayRef for &[&str] {
        fn into_array_ref(self) -> ArrayRef {
            create_array!(Utf8, self.to_vec())
        }
    }

    impl IntoArrayRef for &[Option<&str>] {
        fn into_array_ref(self) -> ArrayRef {
            create_array!(Utf8, self.to_vec())
        }
    }

    impl IntoArrayRef for Vec<String> {
        fn into_array_ref(self) -> ArrayRef {
            create_array!(Utf8, self)
        }
    }

    impl IntoArrayRef for Vec<Option<String>> {
        fn into_array_ref(self) -> ArrayRef {
            create_array!(Utf8, self)
        }
    }

    impl IntoArrayRef for &[String] {
        fn into_array_ref(self) -> ArrayRef {
            create_array!(Utf8, self.to_vec())
        }
    }

    impl IntoArrayRef for &[Option<String>] {
        fn into_array_ref(self) -> ArrayRef {
            create_array!(Utf8, self.to_vec())
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::common::cast::{as_float64_array, as_int32_array, as_string_array};
    use crate::common::error::Result;

    #[test]
    #[expect(deprecated, reason = "testing the deprecated record_batch! macro itself")]
    fn test_create_record_batch() -> Result<()> {
        use teseladb_columns::array::Array;

        let batch = record_batch!(
            ("a", Int32, vec![1, 2, 3, 4]),
            ("b", Float64, vec![Some(4.0), None, Some(5.0), None]),
            ("c", Utf8, vec!["alpha", "beta", "gamma", "delta"])
        )?;

        assert_eq!(3, batch.num_columns());
        assert_eq!(4, batch.num_rows());

        let values: Vec<_> =
            as_int32_array(batch.column(0))?.values().iter().map(|v| v.to_owned()).collect();
        assert_eq!(values, vec![1, 2, 3, 4]);

        let values: Vec<_> =
            as_float64_array(batch.column(1))?.values().iter().map(|v| v.to_owned()).collect();
        assert_eq!(values, vec![4.0, 0.0, 5.0, 0.0]);

        let nulls: Vec<_> = as_float64_array(batch.column(1))?.nulls().unwrap().iter().collect();
        assert_eq!(nulls, vec![true, false, true, false]);

        let values: Vec<_> = as_string_array(batch.column(2))?.iter().flatten().collect();
        assert_eq!(values, vec!["alpha", "beta", "gamma", "delta"]);

        Ok(())
    }
}
