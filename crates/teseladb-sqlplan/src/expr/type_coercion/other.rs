// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

use crate::common::Result;
use crate::common::error::{_plan_err as plan_err, _plan_error as plan_error};
use teseladb_columns::datatypes::{DataType, Field};

use super::binary::type_union_coercion;

/// Fold `coerce_fn` over `types`, starting from `initial_type`.
fn fold_coerce(
    initial_type: &DataType,
    types: &[DataType],
    coerce_fn: fn(&DataType, &DataType) -> Option<DataType>,
) -> Option<DataType> {
    types
        .iter()
        .try_fold(initial_type.clone(), |left_type, right_type| coerce_fn(&left_type, right_type))
}

/// Infer a common output type for one UNION column, in input order.
///
/// Field names are used only to report incompatible inputs. This does not
/// insert casts or require input expressions to have been analyzed.
pub fn coerce_union_type<'a>(fields: impl IntoIterator<Item = &'a Field>) -> Result<DataType> {
    let mut fields = fields.into_iter();
    let Some(first) = fields.next() else {
        return plan_err!("UNION requires at least one input field");
    };
    fields.try_fold(first.data_type().clone(), |data_type, field| {
        type_union_coercion(&data_type, field.data_type()).ok_or_else(|| {
            plan_error!(
                "Incompatible inputs for Union: Previous inputs were \
                 of type {}, but got incompatible type {} on column '{}'",
                data_type,
                field.data_type(),
                field.name()
            )
        })
    })
}

/// Find a common coerceable type for CASE THEN/ELSE result expressions.
/// Returns the common data type for `then_types` and `else_type`.
///
/// Uses type union coercion because the result branches must be brought to a
/// common type (like UNION), not compared.
pub fn get_coerce_type_for_case_expression(
    then_types: &[DataType],
    else_type: Option<&DataType>,
) -> Option<DataType> {
    let (initial_type, remaining) = match else_type {
        None => then_types.split_first()?,
        Some(data_type) => (data_type, then_types),
    };
    fold_coerce(initial_type, remaining, type_union_coercion)
}
