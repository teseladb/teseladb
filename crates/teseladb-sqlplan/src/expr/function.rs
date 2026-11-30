// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! Function module contains typing and signature for built-in and user defined functions.

use crate::common::Result;
use crate::expr::ColumnarValue;
use crate::expr::{Expr, PartitionEvaluator};
use std::rc::Rc;
use teseladb_columns::datatypes::DataType;

pub use crate::function_args::aggregate::accumulator::{
    AccumulatorArgs, AccumulatorFactoryFunction, StateFieldsArgs,
};

use crate::expr::expr::{AggregateFunction, WindowFunction};
use crate::expr::simplify::SimplifyContext;
pub use crate::function_args::window::expr::ExpressionArgs;
pub use crate::function_args::window::field::WindowUDFFieldArgs;
pub use crate::function_args::window::partition::PartitionEvaluatorArgs;

/// Whether an argument that is one value is padded to the number of rows or may stay as an array of one.
#[derive(Debug, Clone, Copy)]
pub enum Hint {
    /// Indicates the argument needs to be padded if it is scalar
    Pad,
    /// Indicates the argument can be converted to an array of length 1
    AcceptsSingular,
}

/// Scalar function
///
/// The Fn param is the wrapped function but be aware that the function will
/// be passed with the slice / vec of columnar values (either scalar or array)
/// with the exception of zero param function, where a singular element vec
/// will be passed. In that case the single element is a null array to indicate
/// the batch's row count (so that the generative zero-argument function can know
/// the result array size).
pub type ScalarFunctionImplementation = Rc<dyn Fn(&[ColumnarValue]) -> Result<ColumnarValue>>;

/// Factory that returns the functions's return type given the input argument types
pub type ReturnTypeFunction = Rc<dyn Fn(&[DataType]) -> Result<Rc<DataType>>>;

/// Factory that creates a PartitionEvaluator for the given window
/// function
pub type PartitionEvaluatorFactory = Rc<dyn Fn() -> Result<Box<dyn PartitionEvaluator>>>;

/// Factory that returns the types used by an aggregator to serialize
/// its state, given its return datatype.
pub type StateTypeFunction = Rc<dyn Fn(&DataType) -> Result<Rc<Vec<DataType>>>>;

/// Type alias for [crate::expr::udaf::AggregateUDFImpl::simplify].
///
/// This closure is invoked with:
/// * `aggregate_function`: [AggregateFunction] with already simplified arguments
/// * `info`: [SimplifyContext]
///
/// It returns a simplified [Expr] or an error.
pub type AggregateFunctionSimplification =
    Box<dyn Fn(AggregateFunction, &SimplifyContext) -> Result<Expr>>;

/// Type alias for [crate::expr::udwf::WindowUDFImpl::simplify].
///
/// This closure is invoked with:
/// * `window_function`: [WindowFunction] with already simplified arguments
/// * `info`: [SimplifyContext]
///
/// It returns a simplified [Expr] or an error.
pub type WindowFunctionSimplification =
    Box<dyn Fn(WindowFunction, &SimplifyContext) -> Result<Expr>>;
