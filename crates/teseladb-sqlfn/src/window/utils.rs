// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

use crate::physical::expressions::Literal;
use std::rc::Rc;
use teseladb_columns::datatypes::DataType;
use teseladb_sqlplan::common::{Result, ScalarValue, SqlError};
use teseladb_sqlplan::exec_err;
use teseladb_sqlplan::physical_common::physical_expr::PhysicalExpr;

pub(crate) fn get_signed_integer(value: &ScalarValue) -> Result<i64> {
    if value.is_null() {
        return Ok(0);
    }

    if !value.data_type().is_integer() {
        return exec_err!("Expected an integer value");
    }

    value.cast_to(&DataType::Int64)?.try_into()
}

pub(crate) fn get_scalar_value_from_args(
    args: &[Rc<dyn PhysicalExpr>],
    index: usize,
) -> Result<Option<ScalarValue>> {
    Ok(if let Some(field) = args.get(index) {
        let tmp = field
            .downcast_ref::<Literal>()
            .ok_or_else(|| SqlError::NotImplemented(
                format!("There is only support Literal types for field at idx: {index} in Window Function"),
            ))?
            .value()
            .clone();
        Some(tmp)
    } else {
        None
    })
}

/// The value of a non-null integer literal as an unsigned integer; its one caller, `ntile`, refuses a null first.
pub(crate) fn get_unsigned_integer(value: &ScalarValue) -> Result<u64> {
    if !value.data_type().is_integer() {
        return exec_err!("Expected an integer value");
    }

    value.cast_to(&DataType::UInt64)?.try_into()
}
