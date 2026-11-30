// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

// Make sure fast / cheap clones on Rc are explicit:
#![deny(clippy::clone_on_ref_ptr)]
#![cfg_attr(test, allow(clippy::needless_pass_by_value))]
// The functions the tests write to stand for one of a user leave what no test calls unwritten.
#![cfg_attr(test, allow(clippy::unimplemented))]

//! The types of the logical query plans ([LogicalPlan]) and of the logical expressions ([Expr]), and
//! utilities for working with these types.
//!
//! The [expr_fn] module contains functions for creating expressions.

extern crate core;

mod higher_order_function;
mod literal;
mod operation;
mod partition_evaluator;
mod table_source;
mod udaf;
mod udf;
mod udwf;

pub mod arguments;
pub mod conditional_expressions;
/// What a statement is run with: its start time, its generator of aliases and its options.
pub mod execution_props;
#[expect(
    clippy::module_inception,
    reason = "the file of the expressions keeps the name it has in the original, inside the module of the same name"
)]
pub mod expr;
pub mod expr_fn;
pub mod expr_rewriter;
/// The type, the nullability and the field of an expression against a schema.
pub mod expr_schema;
/// Extension types: logical types carried in the metadata of a field.
pub mod extension_types;
pub mod function;
/// What the making of a physical expression is told about the subtree it is in: its scalar subqueries and the lambdas around it.
pub mod physical_planning_context;
/// An item of a select list before its wildcards are expanded.
pub mod select_expr;
/// Accumulators that keep the state of every group at once.
pub mod groups_accumulator {
    pub use crate::expr_common::groups_accumulator::*;
}
/// Arithmetic of intervals of values.
pub mod interval_arithmetic {
    pub use crate::expr_common::interval_arithmetic::*;
}
/// The logical plan: its operators, its builder and how it is shown.
pub mod logical_plan;
pub mod dml {
    //! DML (Data Manipulation Language) types for DELETE, UPDATE operations.
    pub use crate::expr::logical_plan::dml::*;
}
pub mod planner;
pub mod registry;
pub mod simplify;
/// How the order of the arguments of an expression carries to its result.
pub mod sort_properties {
    pub use crate::expr_common::sort_properties::*;
}
/// Distributions of the values of an expression.
pub mod statistics {
    pub use crate::expr_common::statistics::*;
}
mod predicate_bounds;
/// The inputs for which a function gives a value.
pub mod preimage;
/// Equality and hashing of what is behind a shared pointer, by its value or by its address.
pub mod ptr_eq;
/// # Public Only for Internal Use:
///
/// This is not a public API and is for internal use only; see [API policy] for details.
#[doc(hidden)]
pub mod test;
pub mod tree_node;
pub mod type_coercion;
/// Equality and hashing of the functions held behind a pointer.
pub mod udf_eq;
pub mod utils;
pub mod var_provider;
pub mod window_frame;
pub mod window_state;

pub use crate::doc::{
    DocSection, Documentation, DocumentationBuilder, aggregate_doc_sections, scalar_doc_sections,
    window_doc_sections,
};
pub use crate::expr_common::accumulator::{
    Accumulator, AggregateMetric, AggregateMetricRecorder, AggregateMetrics,
};
pub use crate::expr_common::columnar_value::ColumnarValue;
pub use crate::expr_common::groups_accumulator::{EmitTo, GroupSelection, GroupsAccumulator};
pub use crate::expr_common::operator::Operator;
pub use crate::expr_common::placement::ExpressionPlacement;
pub use crate::expr_common::signature::{
    ArrayFunctionArgument, ArrayFunctionSignature, Coercion, EncodingPreservation, Signature,
    TIMEZONE_WILDCARD, TypeSignature, TypeSignatureClass, Volatility,
};
pub use crate::expr_common::type_coercion::binary;
pub use expr::{
    Between, BinaryExpr, Case, Cast, Expr, GetFieldAccess, GroupingSet, Like, Sort as SortExpr,
    TryCast, WindowFunctionDefinition,
};
pub use expr_fn::*;
pub use expr_schema::ExprSchemable;
pub use function::{
    AccumulatorFactoryFunction, PartitionEvaluatorFactory, ReturnTypeFunction,
    ScalarFunctionImplementation, StateTypeFunction,
};
pub use higher_order_function::{
    HigherOrderFunctionArgs, HigherOrderReturnFieldArgs, HigherOrderSignature,
    HigherOrderTypeSignature, HigherOrderUDF, HigherOrderUDFImpl, LambdaArgument,
    LambdaParametersProgress, ValueOrLambda,
};
pub use literal::{Literal, TimestampLiteral, lit, lit_timestamp_nano, lit_with_metadata};
pub use logical_plan::*;
pub use partition_evaluator::PartitionEvaluator;
pub use table_source::{TableProviderFilterPushDown, TableSource, TableType};
pub use udaf::{
    AggregateUDF, AggregateUDFImpl, DistinctHandling, ReversedUDAF, SetMonotonicity,
    StatisticsArgs, UdafDisplayNameBuilder, UdafHumanDisplayBuilder, UdafSchemaNameBuilder,
    UdafWindowFunctionDisplayNameBuilder, UdafWindowFunctionSchemaNameBuilder,
    udaf_default_return_field,
};
#[expect(deprecated)]
pub use udaf::{
    udaf_default_display_name, udaf_default_human_display, udaf_default_schema_name,
    udaf_default_window_function_display_name, udaf_default_window_function_schema_name,
};
pub use udf::{ReturnFieldArgs, ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl, StructFieldMapping};
pub use udwf::{LimitEffect, ReversedUDWF, WindowUDF, WindowUDFImpl};
pub use window_frame::{WindowFrame, WindowFrameBound, WindowFrameUnits};
