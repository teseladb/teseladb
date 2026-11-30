// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! Defines physical expressions that can evaluated at runtime during query execution

#[macro_use]
mod binary;
mod case;
mod in_list;
mod is_not_null;
mod is_null;
mod lambda;
mod lambda_variable;
mod like;
mod negative;
mod no_op;
mod not;
mod similar_to_pattern;
mod try_cast;
mod unknown_column;

pub use crate::physical_expr::PhysicalSortExpr;
pub use crate::physical_expr::aggregate::stats::StatsType;

pub use binary::{BinaryExpr, binary, similar_to};
pub use case::{CaseExpr, case};
pub use in_list::{InListExpr, in_list};
pub use is_not_null::{IsNotNullExpr, is_not_null};
pub use is_null::{IsNullExpr, is_null};
pub use lambda::{LambdaExpr, lambda};
pub use lambda_variable::{LambdaVariable, lambda_variable};
pub use like::{LikeExpr, like};
pub use negative::{NegativeExpr, negative};
pub use no_op::NoOp;
pub use not::{NotExpr, not};
pub(crate) use similar_to_pattern::translate_scalar;
pub use similar_to_pattern::{SqlSimilarToPattern, sql_similar_to_regex};
// The expressions the functions look into live once, with the functions (teseladb-sqlfn): a second `Column` would
// break every downcast of the aggregates.
pub use teseladb_sqlfn::physical::expressions::{CastExpr, cast};
pub use teseladb_sqlfn::physical::expressions::{Column, col, with_new_schema};
pub use teseladb_sqlfn::physical::expressions::{Literal, lit};
pub use teseladb_sqlplan::expr::utils::format_state_name;
pub use try_cast::{TryCastExpr, try_cast, try_cast_with_target_field};
pub use unknown_column::UnKnownColumn;

pub(crate) use teseladb_sqlfn::physical::expressions::cast_with_target_field;
