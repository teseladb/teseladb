//! A text cast to a vector (026 FR-050): `'[v1, v2, …]'` to a fixed-size list of `n` Float32, `VECTOR(n)`, or to a
//! list of Float32, `VECTOR`.
//!
//! A text that does not start with `[` keeps the cast of the original to a list: a list of the one number it holds.
//! A component is a finite number; a text of another number of values than `n` fails, or is NULL when the cast is
//! safe (`TRY_CAST`).

use std::rc::Rc;

use crate::array::{Array, ArrayRef, AsArray, FixedSizeListArray, Float32Array, ListArray};
use crate::buffer::{NullBuffer, OffsetBuffer, ScalarBuffer};
use crate::datatypes::{DataType, FieldRef};
use crate::error::ArrowError;

use super::CastOptions;

/// The element of the vector type `to` when it is one a text casts to: a list or a fixed-size list of Float32.
pub(crate) fn vector_target(to: &DataType) -> Option<(&FieldRef, Option<i32>)> {
    match to {
        DataType::FixedSizeList(element, n) if element.data_type() == &DataType::Float32 => {
            Some((element, Some(*n)))
        }
        DataType::List(element) if element.data_type() == &DataType::Float32 => {
            Some((element, None))
        }
        _ => None,
    }
}

/// Whether `from` is a text type.
pub(crate) fn is_text(from: &DataType) -> bool {
    matches!(from, DataType::Utf8 | DataType::LargeUtf8 | DataType::Utf8View)
}

/// The components of a text: `[v1, v2, …]`, or one number without brackets.
fn components(text: &str) -> Result<Vec<f32>, String> {
    let number = |part: &str| {
        let part = part.trim();
        part.parse::<f32>()
            .ok()
            .filter(|v| v.is_finite())
            .ok_or_else(|| format!("{part:?} in {text:?} is not a finite number"))
    };
    let trimmed = text.trim();
    let Some(inner) = trimmed.strip_prefix('[') else { return number(trimmed).map(|v| vec![v]) };
    let inner = inner
        .strip_suffix(']')
        .ok_or_else(|| format!("the vector {text:?} does not end with ]"))?
        .trim();
    if inner.is_empty() {
        return Ok(Vec::new());
    }
    inner.split(',').map(number).collect()
}

/// The texts of `array`, a text array, row by row.
fn texts(array: &dyn Array) -> Vec<Option<&str>> {
    match array.data_type() {
        DataType::LargeUtf8 => array.as_string::<i64>().iter().collect(),
        DataType::Utf8View => array.as_string_view().iter().collect(),
        _ => array.as_string::<i32>().iter().collect(),
    }
}

/// The text array `array` cast to the vector type `element`, of `dimensions` when it has them.
pub(crate) fn cast_text_to_vector(
    array: &dyn Array,
    element: &FieldRef,
    dimensions: Option<i32>,
    options: &CastOptions,
) -> Result<ArrayRef, ArrowError> {
    let mut values: Vec<f32> = Vec::new();
    let mut valid: Vec<bool> = Vec::with_capacity(array.len());
    let mut offsets: Vec<i32> = Vec::with_capacity(array.len() + 1);
    offsets.push(0);
    let width = dimensions.and_then(|n| usize::try_from(n).ok());
    for text in texts(array) {
        let parsed = text.map(|text| {
            let row = components(text)?;
            match width {
                Some(n) if row.len() != n => Err(format!(
                    "the text {text:?} holds {} values and VECTOR({n}) takes {n}",
                    row.len()
                )),
                _ => Ok(row),
            }
        });
        let row = match parsed {
            Some(Ok(row)) => Some(row),
            Some(Err(why)) if !options.safe => return Err(ArrowError::CastError(why)),
            _ => None,
        };
        valid.push(row.is_some());
        match (row, width) {
            (Some(row), _) => values.extend_from_slice(&row),
            (None, Some(n)) => values.resize(values.len() + n, 0.0),
            (None, None) => {}
        }
        let end = i32::try_from(values.len())
            .map_err(|_| ArrowError::CastError("the vectors pass 2^31 values".into()))?;
        offsets.push(end);
    }
    let nulls = Some(NullBuffer::from(valid));
    let values = Rc::new(Float32Array::new(ScalarBuffer::from(values), None));
    Ok(match dimensions {
        Some(n) => Rc::new(FixedSizeListArray::try_new(Rc::clone(element), n, values, nulls)?),
        None => {
            let offsets = OffsetBuffer::new(ScalarBuffer::from(offsets));
            Rc::new(ListArray::try_new(Rc::clone(element), offsets, values, nulls)?)
        }
    })
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use std::rc::Rc;

    use crate::array::{Array, AsArray, StringArray};
    use crate::compute::cast::kernels::{CastOptions, can_cast_types, cast_with_options};
    use crate::datatypes::{DataType, Field, Float32Type};

    fn fixed(n: i32) -> DataType {
        DataType::FixedSizeList(Rc::new(Field::new_list_field(DataType::Float32, true)), n)
    }

    fn variable() -> DataType {
        DataType::List(Rc::new(Field::new_list_field(DataType::Float32, true)))
    }

    fn strict() -> CastOptions<'static> {
        CastOptions { safe: false, ..CastOptions::default() }
    }

    fn rows(array: &dyn Array) -> Vec<Option<Vec<f32>>> {
        (0..array.len())
            .map(|row| {
                let value = match array.data_type() {
                    DataType::FixedSizeList(..) => array
                        .as_fixed_size_list()
                        .is_valid(row)
                        .then(|| array.as_fixed_size_list().value(row)),
                    _ => array
                        .as_list::<i32>()
                        .is_valid(row)
                        .then(|| array.as_list::<i32>().value(row)),
                };
                value.map(|v| v.as_primitive::<Float32Type>().values().to_vec())
            })
            .collect()
    }

    #[test]
    fn a_text_of_n_numbers_is_a_vector_of_n_dimensions() {
        let texts = StringArray::from(vec![Some("[1, 2.5]"), None, Some("  [ -1 ,0e1 ] ")]);
        assert!(can_cast_types(texts.data_type(), &fixed(2)));
        let vectors = cast_with_options(&texts, &fixed(2), &strict()).expect("vectors");
        assert_eq!(vectors.data_type(), &fixed(2));
        assert_eq!(rows(vectors.as_ref()), vec![Some(vec![1.0, 2.5]), None, Some(vec![-1.0, 0.0])]);
    }

    #[test]
    fn a_text_of_another_number_of_values_fails_or_is_null_when_safe() {
        let texts = StringArray::from(vec!["[1, 2, 3]"]);
        let error = cast_with_options(&texts, &fixed(2), &strict()).expect_err("three values");
        assert!(error.to_string().contains("3 values"), "{error}");
        let safe = cast_with_options(&texts, &fixed(2), &CastOptions::default()).expect("safe");
        assert_eq!(rows(safe.as_ref()), vec![None]);
    }

    #[test]
    fn a_text_that_is_not_a_list_of_finite_numbers_fails() {
        for text in ["1, 2", "[1, x]", "[1,, 2]", "[1, 2", "[NaN, 1]", "[inf, 1]", "[1e40, 1]", ""]
        {
            let texts = StringArray::from(vec![text]);
            assert!(cast_with_options(&texts, &fixed(2), &strict()).is_err(), "{text:?}");
        }
    }

    #[test]
    fn a_text_is_a_vector_of_its_own_length_without_dimensions() {
        let texts = StringArray::from(vec![Some("[1, 2, 3]"), Some("[]"), None, Some("[4]")]);
        let vectors = cast_with_options(&texts, &variable(), &strict()).expect("vectors");
        assert_eq!(
            rows(vectors.as_ref()),
            vec![Some(vec![1.0, 2.0, 3.0]), Some(vec![]), None, Some(vec![4.0])]
        );
    }

    #[test]
    fn a_text_without_brackets_is_still_a_list_of_its_one_number() {
        let texts = StringArray::from(vec!["1.5"]);
        let one = cast_with_options(&texts, &variable(), &strict()).expect("a list of one");
        assert_eq!(rows(one.as_ref()), vec![Some(vec![1.5])]);
        let one = cast_with_options(&texts, &fixed(1), &strict()).expect("a vector of one");
        assert_eq!(rows(one.as_ref()), vec![Some(vec![1.5])]);
    }
}
