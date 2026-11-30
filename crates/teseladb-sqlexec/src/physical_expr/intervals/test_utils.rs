// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! Test utilities for the interval arithmetic library

use std::rc::Rc;

use crate::physical_expr::PhysicalExpr;
use crate::physical_expr::expressions::{BinaryExpr, Literal, binary};
use teseladb_columns::datatypes::Schema;
use teseladb_sqlplan::common::{ScalarValue, SqlError};
use teseladb_sqlplan::expr::Operator;

/// This test function generates a conjunctive statement with two numeric
/// terms with the following form:
/// left_col (op_1) a  >/>= right_col (op_2) b AND left_col (op_3) c </<= right_col (op_4) d
pub fn gen_conjunctive_numerical_expr(
    left_col: Rc<dyn PhysicalExpr>,
    right_col: Rc<dyn PhysicalExpr>,
    op: (Operator, Operator, Operator, Operator),
    a: ScalarValue,
    b: ScalarValue,
    c: ScalarValue,
    d: ScalarValue,
    bounds: (Operator, Operator),
) -> Rc<dyn PhysicalExpr> {
    let (op_1, op_2, op_3, op_4) = op;
    let left_and_1 = Rc::new(BinaryExpr::new(Rc::clone(&left_col), op_1, Rc::new(Literal::new(a))));
    let left_and_2 =
        Rc::new(BinaryExpr::new(Rc::clone(&right_col), op_2, Rc::new(Literal::new(b))));
    let right_and_1 = Rc::new(BinaryExpr::new(left_col, op_3, Rc::new(Literal::new(c))));
    let right_and_2 = Rc::new(BinaryExpr::new(right_col, op_4, Rc::new(Literal::new(d))));
    let (greater_op, less_op) = bounds;

    let left_expr = Rc::new(BinaryExpr::new(left_and_1, greater_op, left_and_2));
    let right_expr = Rc::new(BinaryExpr::new(right_and_1, less_op, right_and_2));
    Rc::new(BinaryExpr::new(left_expr, Operator::And, right_expr))
}

#[expect(clippy::too_many_arguments)]
/// This test function generates a conjunctive statement with
/// two scalar values with the following form:
/// left_col (op_1) a  > right_col (op_2) b AND left_col (op_3) c < right_col (op_4) d
pub fn gen_conjunctive_temporal_expr(
    left_col: Rc<dyn PhysicalExpr>,
    right_col: Rc<dyn PhysicalExpr>,
    op_1: Operator,
    op_2: Operator,
    op_3: Operator,
    op_4: Operator,
    a: ScalarValue,
    b: ScalarValue,
    c: ScalarValue,
    d: ScalarValue,
    schema: &Schema,
) -> Result<Rc<dyn PhysicalExpr>, SqlError> {
    let left_and_1 = binary(Rc::clone(&left_col), op_1, Rc::new(Literal::new(a)), schema)?;
    let left_and_2 = binary(Rc::clone(&right_col), op_2, Rc::new(Literal::new(b)), schema)?;
    let right_and_1 = binary(left_col, op_3, Rc::new(Literal::new(c)), schema)?;
    let right_and_2 = binary(right_col, op_4, Rc::new(Literal::new(d)), schema)?;
    let left_expr = Rc::new(BinaryExpr::new(left_and_1, Operator::Gt, left_and_2));
    let right_expr = Rc::new(BinaryExpr::new(right_and_1, Operator::Lt, right_and_2));
    Ok(Rc::new(BinaryExpr::new(left_expr, Operator::And, right_expr)))
}
