// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

use crate::physical_expr::PhysicalExpr;

use teseladb_columns::datatypes::FieldRef;
use teseladb_sqlplan::common::Result;
use teseladb_sqlplan::expr::{LimitEffect, PartitionEvaluator};

use std::any::Any;
use std::rc::Rc;

/// Evaluates a window function by instantiating a
/// [`PartitionEvaluator`] for calculating the function's output in
/// that partition.
///
/// Note that unlike aggregation based window functions, some window
/// functions such as `rank` ignore the values in the window frame,
/// but others such as `first_value`, `last_value`, and
/// `nth_value` need the value.
pub trait StandardWindowFunctionExpr: std::fmt::Debug {
    /// Returns the aggregate expression as [`Any`] so that it can be
    /// downcast to a specific implementation.
    fn as_any(&self) -> &dyn Any;

    /// The field of the final result of evaluating this window function.
    fn field(&self) -> Result<FieldRef>;

    /// Expressions that are passed to the [`PartitionEvaluator`].
    fn expressions(&self) -> Vec<Rc<dyn PhysicalExpr>>;

    /// Human readable name such as `"MIN(c2)"` or `"RANK()"`.
    fn name(&self) -> &str;

    /// Create a [`PartitionEvaluator`] for evaluating the function on
    /// a particular partition.
    fn create_evaluator(&self) -> Result<Box<dyn PartitionEvaluator>>;

    /// How a limit on the output of the window bounds the rows the function reads.
    fn limit_effect(&self) -> LimitEffect;
}
