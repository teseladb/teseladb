// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

// Make sure fast / cheap clones on Rc are explicit:
#![deny(clippy::clone_on_ref_ptr)]
#![cfg_attr(test, allow(clippy::needless_pass_by_value))]

//! Function packages.
//!
//! This crate contains a collection of various function packages, implemented using the extension
//! API. Users may wish to control which functions are available to control the binary size of their
//! application as well as use dialect specific implementations of functions
//!
//! Each package is implemented as a separate
//! module, activated by a feature flag.
//!
//! # Available Packages
//! See the list of [modules](#modules) in this crate for available packages.
//!
//! # Using A Package
//! You can register all functions in all packages using the [`register_all`] function.
//!
//! To access and use only the functions in a certain package, use the
//! `functions()` method in each module.
//!
//! ```
//! # fn main() -> teseladb_sqlplan::common::Result<()> {
//! # let mut registry = teseladb_sqlplan::expr::registry::MemoryFunctionRegistry::new();
//! # use teseladb_sqlplan::expr::registry::FunctionRegistry;
//! // get the encoding functions
//! use teseladb_sqlfn::scalar::encoding;
//! for udf in encoding::functions() {
//!   registry.register_udf(udf)?;
//! }
//! # Ok(())
//! # }
//! ```
//!
//! Each package also exports an `expr_fn` submodule to help create [`Expr`]s that invoke
//! functions using a fluent style. For example:
//!
//! ```
//! // create an Expr that will invoke the encode function
//! use teseladb_sqlplan::expr::{col, lit};
//! use teseladb_sqlfn::scalar::expr_fn;
//! // Equivalent to "encode(my_data, 'hex')" in SQL:
//! let expr = expr_fn::encode(col("my_data"), lit("hex"));
//! ```
//!
//![`Expr`]: teseladb_sqlplan::expr::Expr
//!
//! # Implementing A New Package
//!
//! To add a new package to this crate, you should follow the model of existing
//! packages. The high level steps are:
//!
//! 1. Create a new module with the appropriate [`ScalarUDF`] implementations.
//!
//! 2. Use the macros in [`macros`] to create standard entry points.
//!
//! 3. Add a new feature to `Cargo.toml`, with any optional dependencies
//!
//! 4. Use the `make_package!` macro to expose the module when the
//!    feature is enabled.
//!
//! [`ScalarUDF`]: teseladb_sqlplan::expr::ScalarUDF
use std::rc::Rc;
use teseladb_sqlplan::common::Result;
use teseladb_sqlplan::expr::ScalarUDF;
use teseladb_sqlplan::expr::registry::FunctionRegistry;

/// The functions and helpers of `macros`.
#[macro_use]
pub mod macros;

/// The functions and helpers of `string`.
pub mod string;

/// The functions and helpers of `core`.
pub mod core;

/// Date and time expressions.
/// Contains functions such as to_timestamp
/// Enabled via feature flag `datetime_expressions`
pub mod datetime;

/// Encoding expressions.
/// Contains Hex and binary `encode` and `decode` functions.
/// Enabled via feature flag `encoding_expressions`
pub mod encoding;

/// Mathematical functions.
/// Enabled via feature flag `math_expressions`
pub mod math;

/// Regular expression functions.
/// Enabled via feature flag `regex_expressions`
pub mod regex;

/// The functions and helpers of `crypto`.
pub mod crypto;

/// The functions and helpers of `unicode`.
pub mod unicode;

/// The functions and helpers of `binaries`.
pub mod binaries;
/// The functions and helpers of `strings`.
pub mod strings;

/// The functions and helpers of `utils`.
pub mod utils;

/// The kernels of regular expressions over arrays of text.
pub mod kernels;
/// The functions of arrays, maps and structs.
pub mod nested;
/// The vector type and the vector functions (026).
pub mod vector;

/// Fluent-style API for creating `Expr`s
pub mod expr_fn {
    pub use super::core::expr_fn::*;
    pub use super::crypto::expr_fn::*;
    pub use super::datetime::expr_fn::*;
    pub use super::encoding::expr_fn::*;
    pub use super::math::expr_fn::*;
    pub use super::regex::expr_fn::*;
    pub use super::string::expr_fn::*;
    pub use super::unicode::expr_fn::*;
}

/// Return all default functions
pub fn all_default_functions() -> Vec<Rc<ScalarUDF>> {
    core::functions()
        .into_iter()
        .chain(datetime::functions())
        .chain(encoding::functions())
        .chain(math::functions())
        .chain(regex::functions())
        .chain(crypto::functions())
        .chain(unicode::functions())
        .chain(string::functions())
        .chain(vector::functions())
        .collect::<Vec<_>>()
}

/// Registers all enabled packages with a [`FunctionRegistry`]
pub fn register_all(registry: &mut dyn FunctionRegistry) -> Result<()> {
    let all_functions = all_default_functions();

    all_functions.into_iter().try_for_each(|udf| {
        registry.register_udf(udf)?;
        Ok(()) as Result<()>
    })?;
    Ok(())
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use crate::scalar::all_default_functions;
    use teseladb_sqlplan::common::HashSet;
    use teseladb_sqlplan::common::Result;

    #[test]
    fn test_no_duplicate_name() -> Result<()> {
        let mut names = <HashSet<_>>::default();
        for func in all_default_functions() {
            assert!(
                names.insert(func.name().to_string().to_lowercase()),
                "duplicate function name: {}",
                func.name()
            );
            for alias in func.aliases() {
                assert!(
                    names.insert(alias.to_string().to_lowercase()),
                    "duplicate function name: {alias}"
                );
            }
        }
        Ok(())
    }
}
