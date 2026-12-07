// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! Shared utilities for `(array, lambda)` style higher-order functions.

use std::rc::Rc;
use teseladb_columns::array::{ArrayRef, AsArray, BooleanArray, OffsetSizeTrait, new_null_array};
use teseladb_columns::buffer::{NullBuffer, OffsetBuffer};
use teseladb_columns::compute::take_arrays;
use teseladb_columns::datatypes::{DataType, FieldRef};
use teseladb_sqlplan::common::utils::list_values_row_number;
use teseladb_sqlplan::common::{
    Result, ScalarValue,
    utils::{list_values, take_function_args},
};
use teseladb_sqlplan::expr::{
    ColumnarValue, HigherOrderFunctionArgs, LambdaParametersProgress, ValueOrLambda,
};
use teseladb_sqlplan::plan_err;
use teseladb_sqlplan::{exec_err, exec_error};

/// Extracts a `(value, lambda)` pair from a [`ValueOrLambda`] slice.
pub(crate) fn value_lambda_pair<'a, V: std::fmt::Debug, L: std::fmt::Debug>(
    name: &str,
    args: &'a [ValueOrLambda<V, L>],
) -> Result<(&'a V, &'a L)> {
    let [value, lambda] = take_function_args(name, args)?;

    let (ValueOrLambda::Value(value), ValueOrLambda::Lambda(lambda)) = (value, lambda) else {
        return plan_err!(
            "{name} expects a value followed by a lambda, got {value:?} and {lambda:?}"
        );
    };

    Ok((value, lambda))
}

/// Coerces a single list argument for `(array, lambda)` style higher-order functions.
///
/// Normalises `ListView`/`FixedSizeList` → `List` and `LargeListView` → `LargeList`.
pub(crate) fn coerce_single_list_arg(name: &str, arg_types: &[DataType]) -> Result<Vec<DataType>> {
    let list = if arg_types.len() == 1 {
        &arg_types[0]
    } else {
        return plan_err!("{name} function requires 1 value arguments, got {}", arg_types.len());
    };

    let coerced = match list {
        DataType::List(_) | DataType::LargeList(_) => list.clone(),
        DataType::ListView(field) | DataType::FixedSizeList(field, _) => {
            DataType::List(Rc::clone(field))
        }
        DataType::LargeListView(field) => DataType::LargeList(Rc::clone(field)),
        DataType::Null => DataType::new_list(DataType::Null, true),
        _ => return plan_err!("{name} expected a list as first argument, got {list}"),
    };

    Ok(vec![coerced])
}

/// Returns the single lambda parameter set for `(array, v -> body)` style HOFs.
pub(crate) fn single_list_lambda_parameters(
    name: &str,
    fields: &[ValueOrLambda<FieldRef, Option<FieldRef>>],
) -> Result<LambdaParametersProgress> {
    let (list, _lambda) = value_lambda_pair(name, fields)?;

    let (DataType::List(field) | DataType::LargeList(field)) = list.data_type() else {
        return plan_err!("expected list, got {list}");
    };

    Ok(LambdaParametersProgress::Complete(vec![vec![Rc::clone(field)]]))
}

/// Result of extracting flat list values, with fast-path short-circuits handled.
pub(crate) enum ListValuesResult {
    /// Caller should return this value immediately.
    EarlyReturn(ColumnarValue),
    /// Flat values extracted from the list; continue with execution.
    Values(ArrayRef),
}

/// Extracts flat list values, handling all fast-path short-circuits.
///
/// - All-null input → `EarlyReturn(null scalar)`
/// - All sublists empty and non-null → `EarlyReturn(default empty-list scalar)`
/// - Otherwise → `Values(flat_values)`
pub(crate) fn extract_list_values(
    list_array: &ArrayRef,
    return_type: &DataType,
) -> Result<ListValuesResult> {
    if list_array.null_count() == list_array.len() {
        return Ok(ListValuesResult::EarlyReturn(ColumnarValue::Scalar(
            ScalarValue::try_new_null(return_type)?,
        )));
    }

    let values = list_values(list_array)?;

    if values.is_empty()
        && list_array.null_count() == 0
        && matches!(return_type, DataType::List(_) | DataType::LargeList(_))
    {
        return Ok(ListValuesResult::EarlyReturn(ColumnarValue::Scalar(ScalarValue::new_default(
            return_type,
        )?)));
    }

    Ok(ListValuesResult::Values(values))
}

pub(crate) enum SingleListLambdaResult {
    EarlyReturn(ColumnarValue),
    Ready(EvaluatedListLambda),
}

pub(crate) struct EvaluatedListLambda {
    pub original_list: ArrayRef,
    pub flattened_values: ArrayRef,
    pub evaluated_result: ColumnarValue,
}

impl EvaluatedListLambda {
    pub(crate) fn len(&self) -> usize {
        self.original_list.len()
    }

    pub(crate) fn nulls(&self) -> Option<&NullBuffer> {
        self.original_list.nulls()
    }

    /// Row boundaries within `flattened_values`, including the elements that
    /// NULL rows store. Functions that walk elements row by row compute this once.
    pub(crate) fn row_offsets(&self) -> Result<Vec<usize>> {
        adjusted_row_offsets(&self.original_list)
    }

    pub(crate) fn boolean_predicate(&self, name: &str) -> Result<BooleanArray> {
        let arr = self.evaluated_result.clone().into_array(self.flattened_values.len())?;

        let predicate = arr
            .as_any()
            .downcast_ref::<BooleanArray>()
            .ok_or_else(|| exec_error!("{} predicate must return boolean array", name))?;

        Ok(predicate.clone())
    }
}

fn adjusted_row_offsets(list: &ArrayRef) -> Result<Vec<usize>> {
    Ok(match list.data_type() {
        DataType::List(_) => offsets_from_zero(list.as_list::<i32>().offsets()),
        DataType::LargeList(_) => offsets_from_zero(list.as_list::<i64>().offsets()),
        other => return exec_err!("expected list, got {other}"),
    })
}

/// Shift `offsets` so the first one is zero.
fn offsets_from_zero<O: OffsetSizeTrait>(offsets: &OffsetBuffer<O>) -> Vec<usize> {
    let first = offsets[0].as_usize();
    offsets.iter().map(|o| o.as_usize() - first).collect()
}

fn evaluate_single_list_lambda(
    name: &str,
    args: &HigherOrderFunctionArgs,
) -> Result<SingleListLambdaResult> {
    let (original_list, lambda) = value_lambda_pair(name, &args.args)?;
    let original_list = original_list.to_array(args.number_rows)?;

    if original_list.null_count() == original_list.len() {
        return Ok(SingleListLambdaResult::EarlyReturn(ColumnarValue::Array(new_null_array(
            args.return_type(),
            original_list.len(),
        ))));
    }

    let flattened_values = list_values(&original_list)?;
    let values_param = || Ok(Rc::clone(&flattened_values));

    let evaluated_result = lambda.evaluate(&[&values_param], |arrays| {
        let indices = list_values_row_number(&original_list)?;
        Ok(take_arrays(arrays, &indices, None)?)
    })?;

    Ok(SingleListLambdaResult::Ready(EvaluatedListLambda {
        original_list,
        flattened_values,
        evaluated_result,
    }))
}

pub(crate) fn evaluate_single_list_predicate(
    name: &str,
    args: &HigherOrderFunctionArgs,
) -> Result<SingleListLambdaResult> {
    let result = evaluate_single_list_lambda(name, args)?;
    let SingleListLambdaResult::Ready(evaluated_list_lambda) = &result else {
        return Ok(result);
    };

    match &evaluated_list_lambda.evaluated_result {
        ColumnarValue::Scalar(ScalarValue::Boolean(_)) => Ok(result),
        ColumnarValue::Scalar(scalar) => {
            exec_err!("{name} lambda must return boolean, got {}", scalar.data_type())
        }
        ColumnarValue::Array(array) if array.as_any().is::<BooleanArray>() => Ok(result),
        ColumnarValue::Array(array) => {
            exec_err!("{name} lambda must return boolean, got {}", array.data_type())
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use std::rc::Rc;

    use teseladb_columns::{
        array::ArrayRef,
        buffer::{NullBuffer, OffsetBuffer},
        datatypes::{DataType, Field},
    };
    use teseladb_sqlplan::common::Result;

    use super::{adjusted_row_offsets, coerce_single_list_arg};
    use crate::scalar::nested::lambda_utils::test_utils::{create_i32_large_list, create_i32_list};

    #[test]
    fn adjusted_row_offsets_matches_list_lengths() -> Result<()> {
        let list = create_i32_list(
            vec![1, 2, 3, 4, 5],
            OffsetBuffer::<i32>::from_lengths(vec![2, 0, 3]),
            None,
        );
        let list = Rc::new(list) as ArrayRef;
        assert_eq!(adjusted_row_offsets(&list)?, vec![0, 2, 2, 5]);
        Ok(())
    }

    #[test]
    fn adjusted_row_offsets_on_sliced_list() -> Result<()> {
        let list = create_i32_list(
            vec![10, 1, 2, 3, 4],
            OffsetBuffer::<i32>::from_lengths(vec![1, 2, 2]),
            None,
        )
        .slice(1, 2);
        let list = Rc::new(list) as ArrayRef;
        assert_eq!(adjusted_row_offsets(&list)?, vec![0, 2, 4]);
        Ok(())
    }

    #[test]
    fn adjusted_row_offsets_null_rows_keep_backing_lengths() -> Result<()> {
        let list = create_i32_list(
            vec![1, 99, 100, 2],
            OffsetBuffer::<i32>::from_lengths(vec![1, 2, 1]),
            Some(NullBuffer::from(vec![true, false, true])),
        );
        let list = Rc::new(list) as ArrayRef;
        assert_eq!(adjusted_row_offsets(&list)?, vec![0, 1, 3, 4]);
        Ok(())
    }

    #[test]
    fn adjusted_row_offsets_large_list_parity() -> Result<()> {
        let list = create_i32_large_list(
            vec![1, 2, 3, 4],
            OffsetBuffer::<i64>::from_lengths(vec![1, 3]),
            None,
        );
        let list = Rc::new(list) as ArrayRef;
        assert_eq!(adjusted_row_offsets(&list)?, vec![0, 1, 4]);
        Ok(())
    }

    #[test]
    fn coerce_single_list_arg_supports_advertised_list_likes() -> Result<()> {
        let field = Rc::new(Field::new_list_field(DataType::Int32, true));
        assert_eq!(
            coerce_single_list_arg("test", &[DataType::List(Rc::clone(&field))])?,
            vec![DataType::List(Rc::clone(&field))]
        );
        assert_eq!(
            coerce_single_list_arg("test", &[DataType::LargeList(Rc::clone(&field))])?,
            vec![DataType::LargeList(Rc::clone(&field))]
        );
        assert_eq!(
            coerce_single_list_arg("test", &[DataType::FixedSizeList(Rc::clone(&field), 3)])?,
            vec![DataType::List(Rc::clone(&field))]
        );
        assert_eq!(
            coerce_single_list_arg("test", &[DataType::ListView(Rc::clone(&field))])?,
            vec![DataType::List(Rc::clone(&field))]
        );
        assert_eq!(
            coerce_single_list_arg("test", &[DataType::LargeListView(Rc::clone(&field))])?,
            vec![DataType::LargeList(field)]
        );
        Ok(())
    }

    #[test]
    fn coerce_single_list_arg_rejects_non_list() {
        let err = coerce_single_list_arg("test", &[DataType::Int32]).unwrap_err();
        assert!(err.to_string().contains("expected a list"));
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
pub(crate) mod test_utils {
    use std::rc::Rc;

    use teseladb_columns::{
        array::{Int32Array, LargeListArray, ListArray},
        buffer::{NullBuffer, OffsetBuffer},
        datatypes::{DataType, Field},
    };

    pub(crate) fn create_i32_list(
        values: impl Into<Int32Array>,
        offsets: OffsetBuffer<i32>,
        nulls: Option<NullBuffer>,
    ) -> ListArray {
        let list_field = Rc::new(Field::new_list_field(DataType::Int32, true));
        ListArray::new(list_field, offsets, Rc::new(values.into()), nulls)
    }

    pub(crate) fn create_i32_large_list(
        values: impl Into<Int32Array>,
        offsets: OffsetBuffer<i64>,
        nulls: Option<NullBuffer>,
    ) -> LargeListArray {
        let list_field = Rc::new(Field::new_list_field(DataType::Int32, true));
        LargeListArray::new(list_field, offsets, Rc::new(values.into()), nulls)
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod argument_tests {
    use super::*;
    use teseladb_columns::array::{Int32Array, ListArray};
    use teseladb_columns::datatypes::Field;

    fn message<T>(result: Result<T>) -> String {
        result.err().expect("an error").to_string()
    }

    #[test]
    fn a_lambda_function_takes_one_list_and_then_a_lambda() {
        let message_of = message(coerce_single_list_arg("f", &[DataType::Int32, DataType::Int32]));
        assert!(
            message_of.contains("f function requires 1 value arguments, got 2"),
            "{message_of}"
        );
        let swapped: [ValueOrLambda<i32, i32>; 2] =
            [ValueOrLambda::Lambda(1), ValueOrLambda::Value(2)];
        let message_of = message(value_lambda_pair("f", &swapped));
        assert!(message_of.contains("f expects a value followed by a lambda"), "{message_of}");
        let not_a_list: [ValueOrLambda<FieldRef, Option<FieldRef>>; 2] = [
            ValueOrLambda::Value(Rc::new(Field::new("v", DataType::Int32, true))),
            ValueOrLambda::Lambda(None),
        ];
        let message_of = message(single_list_lambda_parameters("f", &not_a_list));
        assert!(message_of.contains("expected list, got"), "{message_of}");
    }

    fn lists(offsets: Vec<i32>, nulls: Option<Vec<bool>>) -> ArrayRef {
        Rc::new(ListArray::new(
            Rc::new(Field::new_list_field(DataType::Int32, true)),
            OffsetBuffer::new(offsets.into()),
            Rc::new(Int32Array::from(Vec::<i32>::new())),
            nulls.map(NullBuffer::from),
        ))
    }

    #[test]
    fn empty_lists_return_at_once_unless_a_row_is_null() -> Result<()> {
        let list_type = DataType::new_list(DataType::Int32, true);
        let empty = extract_list_values(&lists(vec![0, 0, 0], None), &list_type)?;
        assert!(matches!(empty, ListValuesResult::EarlyReturn(ColumnarValue::Scalar(_))));
        let with_null =
            extract_list_values(&lists(vec![0, 0, 0], Some(vec![true, false])), &list_type)?;
        assert!(matches!(with_null, ListValuesResult::Values(values) if values.is_empty()));
        let to_numbers = extract_list_values(&lists(vec![0, 0], None), &DataType::Int32)?;
        assert!(matches!(to_numbers, ListValuesResult::Values(_)));
        Ok(())
    }
}
