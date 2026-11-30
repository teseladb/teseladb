// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! Logical Expr types and traits
//!
//! This crate contains types and traits that are used by both Logical and Physical expressions.
//! They are kept in their own crate to avoid physical expressions depending on logical expressions.
//!

// Make sure fast / cheap clones on Rc are explicit:
#![deny(clippy::clone_on_ref_ptr)]
#![cfg_attr(test, allow(clippy::needless_pass_by_value))]

pub mod accumulator;
pub mod casts;
pub mod columnar_value;
/// Equality and hashing for values whose type is only known when the statement runs.
pub mod dyn_eq;
pub mod groups_accumulator;
pub mod interval_arithmetic;
/// The operators between two expressions.
pub mod operator;
pub mod placement;
pub mod signature;
/// Whether the values of an expression come in order, and in which.
pub mod sort_properties;
pub mod statistics;
/// The types the arguments of an operator or of a function are brought to.
pub mod type_coercion;

pub use placement::ExpressionPlacement;
