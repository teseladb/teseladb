// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! The window expression of a window function: an aggregate over a frame, or a window function of its own.

use std::any::Any;
use std::rc::Rc;

use teseladb_columns::datatypes::{FieldRef, Schema, SchemaRef};
use teseladb_sqlplan::common::Result;
use teseladb_sqlplan::expr::{
    LimitEffect, PartitionEvaluator, ReversedUDWF, WindowFrame, WindowFunctionDefinition, WindowUDF,
};
use teseladb_sqlplan::function_args::window::expr::ExpressionArgs;
use teseladb_sqlplan::function_args::window::field::WindowUDFFieldArgs;
use teseladb_sqlplan::function_args::window::partition::PartitionEvaluatorArgs;

use crate::physical_expr::aggregate::{AggregateExprBuilder, AggregateFunctionExpr};
use crate::physical_expr::expressions::Column;
use crate::physical_expr::window::{
    PlainAggregateWindowExpr, SlidingAggregateWindowExpr, StandardWindowExpr,
    StandardWindowFunctionExpr, WindowExpr,
};
use crate::physical_expr::{PhysicalExpr, PhysicalSortExpr};

/// The window expression of `fun` named `name` over `args`, by `partition_by` and `order_by`, in `window_frame`.
#[expect(clippy::too_many_arguments, reason = "the parts of a window function, as SQL writes them")]
pub fn create_window_expr(
    fun: &WindowFunctionDefinition,
    name: String,
    args: &[Rc<dyn PhysicalExpr>],
    partition_by: &[Rc<dyn PhysicalExpr>],
    order_by: &[PhysicalSortExpr],
    window_frame: Rc<WindowFrame>,
    input_schema: SchemaRef,
    ignore_nulls: bool,
    distinct: bool,
    filter: Option<Rc<dyn PhysicalExpr>>,
) -> Result<Rc<dyn WindowExpr>> {
    Ok(match fun {
        WindowFunctionDefinition::AggregateUDF(fun) => {
            let aggregate = AggregateExprBuilder::new(Rc::clone(fun), args.to_vec())
                .schema(input_schema)
                .alias(name)
                .with_ignore_nulls(ignore_nulls)
                .with_distinct(distinct)
                .build()
                .map(Rc::new)?;
            window_expr_from_aggregate_expr(partition_by, order_by, window_frame, aggregate, filter)
        }
        WindowFunctionDefinition::WindowUDF(fun) => Rc::new(StandardWindowExpr::new(
            create_udwf_window_expr(fun, args, &input_schema, name, ignore_nulls)?,
            partition_by,
            order_by,
            window_frame,
        )),
    })
}

/// An aggregate over a frame: sliding when the frame has a start that moves, plain when it only grows.
fn window_expr_from_aggregate_expr(
    partition_by: &[Rc<dyn PhysicalExpr>],
    order_by: &[PhysicalSortExpr],
    window_frame: Rc<WindowFrame>,
    aggregate: Rc<AggregateFunctionExpr>,
    filter: Option<Rc<dyn PhysicalExpr>>,
) -> Rc<dyn WindowExpr> {
    if window_frame.is_ever_expanding() {
        Rc::new(PlainAggregateWindowExpr::new(
            aggregate,
            partition_by,
            order_by,
            window_frame,
            filter,
        ))
    } else {
        Rc::new(SlidingAggregateWindowExpr::new(
            aggregate,
            partition_by,
            order_by,
            window_frame,
            filter,
        ))
    }
}

/// The expression of a window function of its own, as `rank` or `lag`; its evaluator is made once here so a wrong
/// argument fails when the statement is planned.
pub fn create_udwf_window_expr(
    fun: &Rc<WindowUDF>,
    args: &[Rc<dyn PhysicalExpr>],
    input_schema: &Schema,
    name: String,
    ignore_nulls: bool,
) -> Result<Rc<dyn StandardWindowFunctionExpr>> {
    let input_fields: Vec<_> =
        args.iter().map(|arg| arg.return_field(input_schema)).collect::<Result<_>>()?;
    let udwf_expr = Rc::new(WindowUDFExpr {
        fun: Rc::clone(fun),
        args: args.to_vec(),
        input_fields,
        name,
        is_reversed: false,
        ignore_nulls,
    });
    let _ = udwf_expr.create_evaluator()?;
    Ok(udwf_expr)
}

/// A window function of its own over its arguments.
#[derive(Clone, Debug)]
pub struct WindowUDFExpr {
    fun: Rc<WindowUDF>,
    args: Vec<Rc<dyn PhysicalExpr>>,
    name: String,
    input_fields: Vec<FieldRef>,
    is_reversed: bool,
    ignore_nulls: bool,
}

impl WindowUDFExpr {
    /// The function.
    pub fn fun(&self) -> &Rc<WindowUDF> {
        &self.fun
    }

    /// Every argument, also the literal offsets and defaults that `expressions` leaves out.
    pub fn args(&self) -> &[Rc<dyn PhysicalExpr>] {
        &self.args
    }

    /// Whether the function skips the nulls of its argument (`IGNORE NULLS`).
    pub fn ignore_nulls(&self) -> bool {
        self.ignore_nulls
    }

    /// Whether the function was reversed to read its partition in the opposite order.
    pub fn is_reversed(&self) -> bool {
        self.is_reversed
    }
}

impl StandardWindowFunctionExpr for WindowUDFExpr {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn field(&self) -> Result<FieldRef> {
        self.fun.field(WindowUDFFieldArgs::new(&self.input_fields, &self.name))
    }

    fn expressions(&self) -> Vec<Rc<dyn PhysicalExpr>> {
        self.fun.expressions(ExpressionArgs::new(&self.args, &self.input_fields))
    }

    fn create_evaluator(&self) -> Result<Box<dyn PartitionEvaluator>> {
        self.fun.partition_evaluator_factory(PartitionEvaluatorArgs::new(
            &self.args,
            &self.input_fields,
            self.is_reversed,
            self.ignore_nulls,
        ))
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn reverse_expr(&self) -> Option<Rc<dyn StandardWindowFunctionExpr>> {
        match self.fun.reverse_expr() {
            ReversedUDWF::Identical => Some(Rc::new(self.clone())),
            ReversedUDWF::NotSupported => None,
            ReversedUDWF::Reversed(fun) => Some(Rc::new(WindowUDFExpr {
                fun,
                args: self.args.clone(),
                name: self.name.clone(),
                input_fields: self.input_fields.clone(),
                is_reversed: !self.is_reversed,
                ignore_nulls: self.ignore_nulls,
            })),
        }
    }

    fn get_result_ordering(&self, schema: &SchemaRef) -> Option<PhysicalSortExpr> {
        self.fun.sort_options().zip(schema.column_with_name(self.name())).map(
            |(options, (idx, field))| {
                let expr: Rc<dyn PhysicalExpr> = Rc::new(Column::new(field.name(), idx));
                PhysicalSortExpr { expr, options }
            },
        )
    }

    fn limit_effect(&self) -> LimitEffect {
        match self.fun.inner().limit_effect(self.args.as_slice()) {
            // The offset of the function counts values that are not null, so it bounds nothing when nulls are skipped.
            LimitEffect::Relative(_) | LimitEffect::Absolute(_) if self.ignore_nulls => {
                LimitEffect::Unknown
            }
            effect => effect,
        }
    }
}
