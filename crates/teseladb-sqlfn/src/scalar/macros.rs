// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

/// macro that exports a list of function names as:
/// 1. individual functions in an `expr_fn` module
/// 2. a single function that returns a list of all functions
///
/// Equivalent to
/// ```text
/// pub mod expr_fn {
///     use super::*;
///     /// Return encode(arg)
///     pub fn encode(args: Vec<Expr>) -> Expr {
///         super::encode().call(args)
///     }
///  ...
/// /// Return a list of all functions in this package
/// pub(crate) fn functions() -> Vec<Rc<ScalarUDF>> {
///     vec![
///       encode(),
///       decode()
///    ]
/// }
/// ```
///
/// Exported functions accept:
/// - `Vec<Expr>` argument (single argument followed by a comma)
/// - Variable number of `Expr` arguments (zero or more arguments, must be without commas)
/// - Functions that require config (marked with `@config` prefix)
#[macro_export]
macro_rules! export_functions {
    ($(($FUNC:ident, $DOC:expr, $($arg:tt)*)),*) => {
        $(
            // switch to single-function cases below
            $crate::export_functions!(single $FUNC, $DOC, $($arg)*);
        )*
    };

    // function that requires config (marked with @config)
    (single $FUNC:ident, $DOC:expr, @config) => {
        #[doc = $DOC]
        pub fn $FUNC() -> teseladb_sqlplan::expr::Expr {
            use teseladb_sqlplan::common::config::ConfigOptions;
            super::$FUNC(&ConfigOptions::default()).call(vec![])
        }
    };

    // function that requires config and takes a vector argument
    (single $FUNC:ident, $DOC:expr, @config $arg:ident,) => {
        #[doc = $DOC]
        pub fn $FUNC($arg: Vec<teseladb_sqlplan::expr::Expr>) -> teseladb_sqlplan::expr::Expr {
            use teseladb_sqlplan::common::config::ConfigOptions;
            super::$FUNC(&ConfigOptions::default()).call($arg)
        }
    };

    // function that requires config and variadic arguments
    (single $FUNC:ident, $DOC:expr, @config $($arg:ident)*) => {
        #[doc = $DOC]
        pub fn $FUNC($($arg: teseladb_sqlplan::expr::Expr),*) -> teseladb_sqlplan::expr::Expr {
            use teseladb_sqlplan::common::config::ConfigOptions;
            super::$FUNC(&ConfigOptions::default()).call(vec![$($arg),*])
        }
    };

    // single vector argument (a single argument followed by a comma)
    (single $FUNC:ident, $DOC:expr, $arg:ident,) => {
        #[doc = $DOC]
        pub fn $FUNC($arg: Vec<teseladb_sqlplan::expr::Expr>) -> teseladb_sqlplan::expr::Expr {
            super::$FUNC().call($arg)
        }
    };

    // variadic arguments (zero or more arguments, without commas)
    (single $FUNC:ident, $DOC:expr, $($arg:ident)*) => {
        #[doc = $DOC]
        pub fn $FUNC($($arg: teseladb_sqlplan::expr::Expr),*) -> teseladb_sqlplan::expr::Expr {
            super::$FUNC().call(vec![$($arg),*])
        }
    };
}

/// Creates a singleton `ScalarUDF` of the `$UDF` function and a function
/// named `$NAME` which returns that singleton. Optionally use a custom constructor
/// `$CTOR` which defaults to `$UDF::new()` if not specified.
///
/// This is used to ensure creating the list of `ScalarUDF` only happens once.
#[macro_export]
macro_rules! make_udf_function {
    ($UDF:ty, $NAME:ident, $CTOR:expr) => {
        #[doc = concat!("Return a [`ScalarUDF`](teseladb_sqlplan::expr::ScalarUDF) implementation of ", stringify!($NAME))]
        pub fn $NAME() -> std::rc::Rc<teseladb_sqlplan::expr::ScalarUDF> {
            // Singleton instance of the function
            thread_local! {
                static INSTANCE: std::rc::Rc<teseladb_sqlplan::expr::ScalarUDF> = std::rc::Rc::new(teseladb_sqlplan::expr::ScalarUDF::new_from_impl(
                    ($CTOR)(),
                ));
            }
            INSTANCE.with(std::rc::Rc::clone)
        }
    };
    ($UDF:ty, $NAME:ident) => {
        make_udf_function!($UDF, $NAME, <$UDF>::new);
    };
}

/// Creates a singleton `ScalarUDF` of the `$UDF` function and a function
/// named `$NAME` which returns that singleton. The function takes a
/// configuration argument of type `$CONFIG_TYPE` to create the UDF.
#[macro_export]
macro_rules! make_udf_function_with_config {
    ($UDF:ty, $NAME:ident) => {
        #[doc = concat!("Return a [`ScalarUDF`](teseladb_sqlplan::expr::ScalarUDF) implementation of ", stringify!($NAME))]
        pub fn $NAME(config: &teseladb_sqlplan::common::config::ConfigOptions) -> std::rc::Rc<teseladb_sqlplan::expr::ScalarUDF> {
            std::rc::Rc::new(teseladb_sqlplan::expr::ScalarUDF::new_from_impl(
                <$UDF>::new_with_config(&config),
            ))
        }
    };
}

/// Downcast a named argument to a specific array type, returning an internal error
/// if the cast fails
///
/// $ARG: ArrayRef
/// $NAME: name of the argument (for error messages)
/// $ARRAY_TYPE: the type of array to cast the argument to
#[macro_export]
macro_rules! downcast_named_arg {
    ($ARG:expr, $NAME:expr, $ARRAY_TYPE:ident) => {{
        $ARG.as_any().downcast_ref::<$ARRAY_TYPE>().ok_or_else(|| {
            teseladb_sqlplan::internal_error!(
                "could not cast {} to {}",
                $NAME,
                std::any::type_name::<$ARRAY_TYPE>()
            )
        })?
    }};
}

/// Downcast an argument to a specific array type, returning an internal error
/// if the cast fails
///
/// $ARG: ArrayRef
/// $ARRAY_TYPE: the type of array to cast the argument to
#[macro_export]
macro_rules! downcast_arg {
    ($ARG:expr, $ARRAY_TYPE:ident) => {{ $crate::downcast_named_arg!($ARG, "", $ARRAY_TYPE) }};
}

/// Macro to create a unary math UDF.
///
/// A unary math function takes an argument of type Float32 or Float64,
/// applies a unary floating function to the argument, and returns a value of the same type.
///
/// $UDF: the name of the UDF struct that implements `ScalarUDFImpl`
/// $NAME: the name of the function
/// $UNARY_FUNC: the unary function to apply to the argument
/// $OUTPUT_ORDERING: the output ordering calculation method of the function
/// $STRICT: whether the function returns NULL when any argument is NULL
/// $GET_DOC: the function to get the documentation of the UDF
/// $INPUT_ERROR (optional): a function that returns an error message for an
///   argument value outside the function's domain, or `None` for a valid value
macro_rules! make_math_unary_udf {
    ($UDF:ident, $NAME:ident, $UNARY_FUNC:ident, $OUTPUT_ORDERING:expr, $EVALUATE_BOUNDS:expr, $STRICT:expr, $GET_DOC:expr) => {
        make_math_unary_udf!(
            $UDF,
            $NAME,
            $UNARY_FUNC,
            $OUTPUT_ORDERING,
            $EVALUATE_BOUNDS,
            $STRICT,
            $GET_DOC,
            None::<fn(f64) -> Option<&'static str>>
        );
    };
    ($UDF:ident, $NAME:ident, $UNARY_FUNC:ident, $OUTPUT_ORDERING:expr, $EVALUATE_BOUNDS:expr, $STRICT:expr, $GET_DOC:expr, $INPUT_ERROR:expr) => {
        $crate::make_udf_function!($NAME::$UDF, $NAME);

        mod $NAME {

            use std::rc::Rc;

            use teseladb_columns::array::{ArrayRef, AsArray};
            use teseladb_columns::datatypes::{DataType, Float32Type, Float64Type};
            use teseladb_sqlplan::common::Result;
            use teseladb_sqlplan::exec_err;
            use teseladb_sqlplan::expr::interval_arithmetic::Interval;
            use teseladb_sqlplan::expr::sort_properties::{ExprProperties, SortProperties};
            use teseladb_sqlplan::expr::{
                ColumnarValue, Documentation, ScalarFunctionArgs, ScalarUDFImpl, Signature,
                Volatility,
            };

            #[derive(Debug, PartialEq, Eq, Hash)]
            pub struct $UDF {
                signature: Signature,
            }

            impl $UDF {
                pub fn new() -> Self {
                    Self {
                        signature: Signature::uniform(
                            1,
                            vec![DataType::Float64, DataType::Float32],
                            Volatility::Immutable,
                        ),
                    }
                }
            }

            impl ScalarUDFImpl for $UDF {
                fn name(&self) -> &str {
                    stringify!($NAME)
                }

                fn signature(&self) -> &Signature {
                    &self.signature
                }

                fn return_type(&self, arg_types: &[DataType]) -> Result<DataType> {
                    let arg_type = &arg_types[0];

                    match arg_type {
                        DataType::Float32 => Ok(DataType::Float32),
                        _ => Ok(DataType::Float64),
                    }
                }

                fn is_strict(&self) -> bool {
                    $STRICT
                }

                fn output_ordering(&self, input: &[ExprProperties]) -> Result<SortProperties> {
                    $OUTPUT_ORDERING(input)
                }

                fn evaluate_bounds(&self, inputs: &[&Interval]) -> Result<Interval> {
                    $EVALUATE_BOUNDS(inputs)
                }

                fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
                    let args = ColumnarValue::values_to_arrays(&args.args)?;
                    let arr: ArrayRef = match args[0].data_type() {
                        DataType::Float64 => {
                            let array = args[0].as_primitive::<Float64Type>();
                            let result = match $INPUT_ERROR {
                                Some(input_error) => {
                                    $crate::scalar::math::common::unary_with_input_check(
                                        array,
                                        f64::$UNARY_FUNC,
                                        input_error,
                                    )?
                                }
                                None => array.unary::<_, Float64Type>(f64::$UNARY_FUNC),
                            };
                            Rc::new(result) as ArrayRef
                        }
                        DataType::Float32 => {
                            let array = args[0].as_primitive::<Float32Type>();
                            let result = match $INPUT_ERROR {
                                Some(input_error) => {
                                    $crate::scalar::math::common::unary_with_input_check(
                                        array,
                                        f32::$UNARY_FUNC,
                                        |x: f32| input_error(x as f64),
                                    )?
                                }
                                None => array.unary::<_, Float32Type>(f32::$UNARY_FUNC),
                            };
                            Rc::new(result) as ArrayRef
                        }
                        other => {
                            return exec_err!(
                                "Unsupported data type {other:?} for function {}",
                                self.name()
                            );
                        }
                    };

                    Ok(ColumnarValue::Array(arr))
                }

                fn documentation(&self) -> Option<&Documentation> {
                    Some($GET_DOC())
                }
            }
        }
    };
}

/// Macro to create a binary math UDF.
///
/// A binary math function takes two numeric arguments. When both arguments are
/// Float32 the function is evaluated in single precision and returns Float32.
/// Any other combination of numeric (or null) argument types is coerced to
/// Float64 and returns Float64; in particular integers are widened to Float64
/// rather than Float32 so that values needing more than 24 bits of mantissa are
/// not silently rounded.
///
/// $UDF: the name of the UDF struct that implements `ScalarUDFImpl`
/// $NAME: the name of the function
/// $BINARY_FUNC: the binary function to apply to the argument
/// $OUTPUT_ORDERING: the output ordering calculation method of the function
/// $STRICT: whether the function returns NULL when any argument is NULL
/// $GET_DOC: the function to get the documentation of the UDF
macro_rules! make_math_binary_udf {
    ($UDF:ident, $NAME:ident, $BINARY_FUNC:ident, $OUTPUT_ORDERING:expr, $STRICT:expr, $GET_DOC:expr) => {
        $crate::make_udf_function!($NAME::$UDF, $NAME);

        mod $NAME {

            use std::rc::Rc;

            use teseladb_columns::array::{ArrayRef, AsArray};
            use teseladb_columns::datatypes::{DataType, Float32Type, Float64Type};
            use teseladb_sqlplan::common::utils::take_function_args;
            use teseladb_sqlplan::common::{Result, ScalarValue};
            use teseladb_sqlplan::expr::sort_properties::{ExprProperties, SortProperties};
            use teseladb_sqlplan::expr::{
                ColumnarValue, Documentation, ScalarFunctionArgs, ScalarUDFImpl, Signature,
                Volatility,
            };
            use teseladb_sqlplan::internal_err;

            #[derive(Debug, PartialEq, Eq, Hash)]
            pub struct $UDF {
                signature: Signature,
            }

            impl $UDF {
                pub fn new() -> Self {
                    Self {
                        // Float64 is listed first so that integer (and other
                        // non-float) arguments coerce to Float64 rather than
                        // Float32; genuine Float32 arguments still match
                        // exactly and stay in single precision. Coercing
                        // integers to Float64 matters for correctness: Float32
                        // has only a 24-bit mantissa, so widening a large
                        // integer to Float32 would round it before the function
                        // is ever applied.
                        signature: Signature::uniform(
                            2,
                            vec![DataType::Float64, DataType::Float32],
                            Volatility::Immutable,
                        ),
                    }
                }
            }

            impl ScalarUDFImpl for $UDF {
                fn name(&self) -> &str {
                    stringify!($NAME)
                }

                fn signature(&self) -> &Signature {
                    &self.signature
                }

                fn return_type(&self, arg_types: &[DataType]) -> Result<DataType> {
                    match (&arg_types[0], &arg_types[1]) {
                        (DataType::Float32, DataType::Float32) => Ok(DataType::Float32),
                        _ => Ok(DataType::Float64),
                    }
                }

                fn is_strict(&self) -> bool {
                    $STRICT
                }

                fn output_ordering(&self, input: &[ExprProperties]) -> Result<SortProperties> {
                    $OUTPUT_ORDERING(input)
                }

                fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
                    let ScalarFunctionArgs { args, return_field, .. } = args;
                    let return_type = return_field.data_type();
                    let [y, x] = take_function_args(self.name(), args)?;

                    match (y, x) {
                        (ColumnarValue::Scalar(y_scalar), ColumnarValue::Scalar(x_scalar)) => {
                            match (&y_scalar, &x_scalar) {
                                (y, x) if y.is_null() || x.is_null() => {
                                    ColumnarValue::Scalar(ScalarValue::Null)
                                        .cast_to(return_type, None)
                                }
                                (
                                    ScalarValue::Float64(Some(yv)),
                                    ScalarValue::Float64(Some(xv)),
                                ) => Ok(ColumnarValue::Scalar(ScalarValue::Float64(Some(
                                    f64::$BINARY_FUNC(*yv, *xv),
                                )))),
                                (
                                    ScalarValue::Float32(Some(yv)),
                                    ScalarValue::Float32(Some(xv)),
                                ) => Ok(ColumnarValue::Scalar(ScalarValue::Float32(Some(
                                    f32::$BINARY_FUNC(*yv, *xv),
                                )))),
                                _ => internal_err!(
                                    "Unexpected scalar types for function {}: {:?}, {:?}",
                                    self.name(),
                                    y_scalar.data_type(),
                                    x_scalar.data_type()
                                ),
                            }
                        }
                        (y, x) => {
                            let args = ColumnarValue::values_to_arrays(&[y, x])?;
                            let arr: ArrayRef = match args[0].data_type() {
                                DataType::Float64 => {
                                    let y = args[0].as_primitive::<Float64Type>();
                                    let x = args[1].as_primitive::<Float64Type>();
                                    let result =
                                        teseladb_columns::compute::binary::<_, _, _, Float64Type>(
                                            y,
                                            x,
                                            |y, x| f64::$BINARY_FUNC(y, x),
                                        )?;
                                    Rc::new(result) as _
                                }
                                DataType::Float32 => {
                                    let y = args[0].as_primitive::<Float32Type>();
                                    let x = args[1].as_primitive::<Float32Type>();
                                    let result =
                                        teseladb_columns::compute::binary::<_, _, _, Float32Type>(
                                            y,
                                            x,
                                            |y, x| f32::$BINARY_FUNC(y, x),
                                        )?;
                                    Rc::new(result) as _
                                }
                                other => {
                                    return internal_err!(
                                        "Unsupported data type {other:?} for function {}",
                                        self.name()
                                    );
                                }
                            };

                            Ok(ColumnarValue::Array(arr))
                        }
                    }
                }

                fn documentation(&self) -> Option<&Documentation> {
                    Some($GET_DOC())
                }
            }
        }
    };
}
