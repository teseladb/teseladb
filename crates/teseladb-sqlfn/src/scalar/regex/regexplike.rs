// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! Regex expressions

use crate::scalar::kernels::regexp;
use teseladb_columns::array::{
    Array, ArrayRef, AsArray, BooleanArray, GenericStringArray, StringArray,
};
use teseladb_columns::datatypes::DataType;
use teseladb_columns::datatypes::DataType::{LargeUtf8, Utf8, Utf8View};
use teseladb_sqlplan::common::types::logical_string;
use teseladb_sqlplan::common::{Result, ScalarValue};
use teseladb_sqlplan::expr::{
    Coercion, ColumnarValue, Documentation, Expr, ScalarFunctionArgs, ScalarUDFImpl, Signature,
    TypeSignature, TypeSignatureClass, Volatility, binary_expr, cast,
};
use teseladb_sqlplan::{exec_err, internal_err, plan_err};

use std::rc::Rc;
use teseladb_sqlplan::expr::simplify::{
    ExprSimplifyResult, REGEX_PLANNING_SIZE_LIMIT_BYTES, SimplifyContext,
};
use teseladb_sqlplan::expr_common::operator::Operator;
use teseladb_sqlplan::expr_common::type_coercion::binary::BinaryTypeCoercer;

/// The SQL function `regexp_like`.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct RegexpLikeFunc {
    signature: Signature,
}

impl RegexpLikeFunc {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(crate::doc::section("Regular Expression Functions"), "Returns true if a [regular expression](https://docs.rs/regex/latest/regex/#syntax) has at least one match in a string, false otherwise.".to_string(), "regexp_like(str, regexp[, flags])".to_string())
                .with_sql_example(r#"```sql
select regexp_like('Köln', '[a-zA-Z]ö[a-zA-Z]{2}');
+--------------------------------------------------------+
| regexp_like(Utf8("Köln"),Utf8("[a-zA-Z]ö[a-zA-Z]{2}")) |
+--------------------------------------------------------+
| true                                                   |
+--------------------------------------------------------+
SELECT regexp_like('aBc', '(b|d)', 'i');
+--------------------------------------------------+
| regexp_like(Utf8("aBc"),Utf8("(b|d)"),Utf8("i")) |
+--------------------------------------------------+
| true                                             |
+--------------------------------------------------+
```
Additional examples can be found [here](https://github.com/apache/tessellate/blob/main/tessellate-examples/examples/builtin_functions/regexp.rs)
"#)
                .with_standard_argument("str", Some("String"))
                .with_standard_argument("regexp", Some("Regular"))
                .with_argument("flags", r#"Optional regular expression flags that control the behavior of the regular expression. Refer to the flags reference above for supported flags."#)
                .build()
        })
    }
}

impl Default for RegexpLikeFunc {
    fn default() -> Self {
        Self::new()
    }
}

impl RegexpLikeFunc {
    /// Makes it with its signature.
    pub fn new() -> Self {
        Self {
            signature: Signature::one_of(
                vec![
                    TypeSignature::Coercible(vec![
                        Coercion::new_exact(TypeSignatureClass::Native(logical_string())),
                        Coercion::new_exact(TypeSignatureClass::Native(logical_string())),
                    ]),
                    TypeSignature::Coercible(vec![
                        Coercion::new_exact(TypeSignatureClass::Native(logical_string())),
                        Coercion::new_exact(TypeSignatureClass::Native(logical_string())),
                        Coercion::new_exact(TypeSignatureClass::Native(logical_string())),
                    ]),
                ],
                Volatility::Immutable,
            ),
        }
    }
}

impl ScalarUDFImpl for RegexpLikeFunc {
    fn name(&self) -> &str {
        "regexp_like"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, arg_types: &[DataType]) -> Result<DataType> {
        use DataType::*;

        Ok(match &arg_types[0] {
            Null => Null,
            // Type coercion is done based on signature, so if we get here, the first argument is
            // always a string
            _ => Boolean,
        })
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let args = &args.args;
        match args.as_slice() {
            [ColumnarValue::Scalar(value), ColumnarValue::Scalar(pattern)] => {
                let value = scalar_string(value)?;
                let pattern = scalar_string(pattern)?;
                regexp_like_scalar(value, pattern, None)
            }
            [
                ColumnarValue::Scalar(value),
                ColumnarValue::Scalar(pattern),
                ColumnarValue::Scalar(flags),
            ] => {
                let value = scalar_string(value)?;
                let pattern = scalar_string(pattern)?;
                let flags = scalar_string(flags)?;
                regexp_like_scalar(value, pattern, flags)
            }
            [ColumnarValue::Array(values), ColumnarValue::Scalar(pattern)] => {
                let pattern = scalar_string(pattern)?;
                let array = regexp_like_array_scalar(values, pattern, None)?;
                Ok(ColumnarValue::Array(array))
            }
            [
                ColumnarValue::Array(values),
                ColumnarValue::Scalar(pattern),
                ColumnarValue::Scalar(flags),
            ] => {
                let flags = scalar_string(flags)?;
                if flags.is_some_and(|flagz| flagz.contains('g')) {
                    plan_err!("regexp_like() does not support the \"global\" option")
                } else {
                    let pattern = scalar_string(pattern)?;
                    let array = regexp_like_array_scalar(values, pattern, flags)?;
                    Ok(ColumnarValue::Array(array))
                }
            }
            _ => {
                let args = ColumnarValue::values_to_arrays(args)?;
                regexp_like(&args).map(ColumnarValue::Array)
            }
        }
    }

    fn should_evaluate_const(&self, args: &[&ScalarValue]) -> bool {
        let Some(pattern) = args.get(1).and_then(|arg| arg.try_as_str()).flatten() else {
            return true;
        };
        let flags = args.get(2).and_then(|arg| arg.try_as_str()).flatten();

        // Preserve normal error handling for unsupported and malformed flags.
        if flags.is_some_and(|flags| flags.contains('g')) {
            return true;
        }

        // regexp_like returns NULL without compiling the pattern when the
        // value is NULL. Preserve that fast path during constant folding.
        if args.first().is_some_and(|arg| arg.is_null()) {
            return true;
        }

        // A pattern the engine refuses for its size is left for the execution, which reports it.
        pattern.len() <= teseladb_mql::regex::MAX_PATTERN_LEN.min(REGEX_PLANNING_SIZE_LIMIT_BYTES)
    }

    fn simplify(&self, mut args: Vec<Expr>, info: &SimplifyContext) -> Result<ExprSimplifyResult> {
        // Try to simplify regexp_like usage to one of the builtin operators since those have
        // optimized code paths for the case where the regular expression pattern is a scalar.
        // Additionally, the expression simplification optimization pass will attempt to further
        // simplify regular expression patterns used in operator expressions.
        let Some(op) = derive_operator(&args) else {
            return Ok(ExprSimplifyResult::Original(args));
        };

        let string_type = info.get_data_type(&args[0])?;
        let regexp_type = info.get_data_type(&args[1])?;
        let binary_type_coercer = BinaryTypeCoercer::new(&string_type, &op, &regexp_type);
        let Ok((coerced_string_type, coerced_regexp_type)) = binary_type_coercer.get_input_types()
        else {
            return Ok(ExprSimplifyResult::Original(args));
        };

        // regexp_like(str, regexp [, flags])
        let regexp = args.swap_remove(1);
        let string = args.swap_remove(0);

        Ok(ExprSimplifyResult::Simplified(binary_expr(
            if string_type != coerced_string_type {
                cast(string, coerced_string_type)
            } else {
                string
            },
            op,
            if regexp_type != coerced_regexp_type {
                cast(regexp, coerced_regexp_type)
            } else {
                regexp
            },
        )))
    }

    fn documentation(&self) -> Option<&Documentation> {
        self.doc()
    }
}

fn derive_operator(args: &[Expr]) -> Option<Operator> {
    match args.len() {
        // regexp_like(str, regexp, flags)
        3 => {
            match &args[2] {
                Expr::Literal(ScalarValue::Utf8(Some(flags)), _) => {
                    match flags.as_str() {
                        "i" => Some(Operator::RegexIMatch),
                        "" => Some(Operator::RegexMatch),
                        // Any flags besides 'i' have no operator equivalent
                        _ => None,
                    }
                }
                // `flags` is not a literal, so we can't derive the correct operator statically
                _ => None,
            }
        }
        // regexp_like(str, regexp)
        2 => Some(Operator::RegexMatch),
        // Should never happen, but just in case
        _ => None,
    }
}

/// Tests a string using a regular expression returning true if at
/// least one match, false otherwise.
///
/// The full list of supported features and syntax can be found at
/// <https://docs.rs/regex/latest/regex/#syntax>
///
/// Supported flags can be found at
/// <https://docs.rs/regex/latest/regex/#grouping-and-flags>
///
pub fn regexp_like(args: &[ArrayRef]) -> Result<ArrayRef> {
    match args.len() {
        2 => handle_regexp_like(&args[0], &args[1], None),
        3 => {
            let flags = super::normalize_empty_flags(&args[2])?;
            let flags = match flags.data_type() {
                Utf8 => flags.as_string::<i32>(),
                LargeUtf8 => {
                    let large_string_array = flags.as_string::<i64>();
                    let string_vec: Vec<Option<&str>> = (0..large_string_array.len())
                        .map(|i| {
                            if large_string_array.is_null(i) {
                                None
                            } else {
                                Some(large_string_array.value(i))
                            }
                        })
                        .collect();

                    &GenericStringArray::<i32>::from(string_vec)
                }
                _ => {
                    let string_view_array = flags.as_string_view();
                    let string_vec: Vec<Option<&str>> = (0..string_view_array.len())
                        .map(|i| {
                            if string_view_array.is_null(i) {
                                None
                            } else {
                                Some(string_view_array.value(i))
                            }
                        })
                        .collect();
                    &GenericStringArray::<i32>::from(string_vec)
                }
            };

            if flags.iter().any(|s| s.is_some_and(|flagz| flagz.contains('g'))) {
                return plan_err!("regexp_like() does not support the \"global\" option");
            }

            handle_regexp_like(&args[0], &args[1], Some(flags))
        }
        other => exec_err!(
            "`regexp_like` was called with {other} arguments. It requires at least 2 and at most 3."
        ),
    }
}

fn scalar_string(value: &ScalarValue) -> Result<Option<&str>> {
    match value.try_as_str() {
        Some(v) => Ok(v),
        None => internal_err!(
            "Unsupported data type {:?} for function `regexp_like`",
            value.data_type()
        ),
    }
}

fn regexp_like_array_scalar(
    values: &ArrayRef,
    pattern: Option<&str>,
    flags: Option<&str>,
) -> Result<ArrayRef> {
    use DataType::*;

    let Some(pattern) = pattern else {
        return Ok(Rc::new(BooleanArray::new_null(values.len())));
    };
    let flags = flags.filter(|flags| !flags.is_empty());
    let array = match values.data_type() {
        Utf8 => regexp::regexp_is_match_scalar(values.as_string::<i32>(), pattern, flags),
        Utf8View => regexp::regexp_is_match_scalar(values.as_string_view(), pattern, flags),
        LargeUtf8 => regexp::regexp_is_match_scalar(values.as_string::<i64>(), pattern, flags),
        other => {
            return internal_err!("Unsupported data type {other:?} for function `regexp_like`");
        }
    }
    // The kernel compiles the pattern itself. Describe the scalar pattern and
    // flags as arrays of one value, so that a failure is explained the same
    // way as on the paths that pass arrays.
    .map_err(|error| {
        let patterns = StringArray::from(vec![pattern]);
        let flags = flags.map(|flags| StringArray::from(vec![flags]));
        super::explain_regexp_kernel_error(
            "regexp_like",
            error,
            // The kernel compiles the one pattern up front, whatever the
            // values are.
            None,
            &patterns,
            flags.as_ref().map(|flags| flags as &dyn Array),
        )
    })?;

    Ok(Rc::new(array))
}

fn regexp_like_scalar(
    value: Option<&str>,
    pattern: Option<&str>,
    flags: Option<&str>,
) -> Result<ColumnarValue> {
    if flags.is_some_and(|flagz| flagz.contains('g')) {
        return plan_err!("regexp_like() does not support the \"global\" option");
    }

    if value.is_none() || pattern.is_none() {
        return Ok(ColumnarValue::Scalar(ScalarValue::Boolean(None)));
    }

    let value = value.unwrap();
    let pattern = pattern.unwrap();
    let flags = flags.filter(|flags| !flags.is_empty());

    // An empty pattern matches every value and needs no compilation. Every
    // other pattern is compiled exactly once, as on the paths that call a
    // kernel.
    let result = if pattern.is_empty() && flags.is_none() {
        true
    } else {
        super::compile_regex("regexp_like", pattern, flags)?.is_match(value)?
    };

    Ok(ColumnarValue::Scalar(ScalarValue::Boolean(Some(result))))
}

fn handle_regexp_like(
    values: &ArrayRef,
    patterns: &ArrayRef,
    flags: Option<&GenericStringArray<i32>>,
) -> Result<ArrayRef> {
    let array = match (values.data_type(), patterns.data_type()) {
        (Utf8View, Utf8) => {
            let value = values.as_string_view();
            let pattern = patterns.as_string::<i32>();

            regexp::regexp_is_match(value, pattern, flags)
        }
        (Utf8View, Utf8View) => {
            let value = values.as_string_view();
            let pattern = patterns.as_string_view();

            regexp::regexp_is_match(value, pattern, flags)
        }
        (Utf8View, LargeUtf8) => {
            let value = values.as_string_view();
            let pattern = patterns.as_string::<i64>();

            regexp::regexp_is_match(value, pattern, flags)
        }
        (Utf8, Utf8) => {
            let value = values.as_string::<i32>();
            let pattern = patterns.as_string::<i32>();

            regexp::regexp_is_match(value, pattern, flags)
        }
        (Utf8, Utf8View) => {
            let value = values.as_string::<i32>();
            let pattern = patterns.as_string_view();

            regexp::regexp_is_match(value, pattern, flags)
        }
        (Utf8, LargeUtf8) => {
            let value = values.as_string::<i32>();
            let pattern = patterns.as_string::<i64>();

            regexp::regexp_is_match(value, pattern, flags)
        }
        (LargeUtf8, Utf8) => {
            let value = values.as_string::<i64>();
            let pattern = patterns.as_string::<i32>();

            regexp::regexp_is_match(value, pattern, flags)
        }
        (LargeUtf8, Utf8View) => {
            let value = values.as_string::<i64>();
            let pattern = patterns.as_string_view();

            regexp::regexp_is_match(value, pattern, flags)
        }
        (LargeUtf8, LargeUtf8) => {
            let value = values.as_string::<i64>();
            let pattern = patterns.as_string::<i64>();

            regexp::regexp_is_match(value, pattern, flags)
        }
        other => {
            return internal_err!("Unsupported data type {other:?} for function `regexp_like`");
        }
    }
    // Every arm hands its pattern to the kernel, which compiles it. Explain a
    // failure in one place, for every arm.
    .map_err(|error| {
        super::explain_regexp_kernel_error(
            "regexp_like",
            error,
            // The kernel compiles the pattern of a row only if that row has a
            // value.
            Some(values.as_ref()),
            patterns.as_ref(),
            flags.map(|flags| flags as &dyn Array),
        )
    })?;

    Ok(Rc::new(array) as ArrayRef)
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use std::rc::Rc;

    use teseladb_columns::array::StringArray;
    use teseladb_columns::array::{BooleanBuilder, StringViewArray};
    use teseladb_columns::datatypes::{DataType, Field};
    use teseladb_sqlplan::common::config::ConfigOptions;
    use teseladb_sqlplan::common::{Result, ScalarValue};
    use teseladb_sqlplan::expr::{ColumnarValue, ScalarFunctionArgs, ScalarUDFImpl};

    use crate::scalar::regex::regexplike::{RegexpLikeFunc, regexp_like};

    fn invoke_regexp_like(args: Vec<ColumnarValue>) -> Result<ColumnarValue> {
        let number_rows = args
            .iter()
            .find_map(|arg| match arg {
                ColumnarValue::Array(array) => Some(array.len()),
                _ => None,
            })
            .unwrap_or(1);
        let arg_fields = args
            .iter()
            .enumerate()
            .map(|(idx, arg)| Rc::new(Field::new(format!("arg_{idx}"), arg.data_type(), true)))
            .collect::<Vec<_>>();

        RegexpLikeFunc::new().invoke_with_args(ScalarFunctionArgs {
            args,
            arg_fields,
            number_rows,
            return_field: Rc::new(Field::new("f", DataType::Boolean, true)),
            config_options: Rc::new(ConfigOptions::default()),
        })
    }

    #[test]
    fn test_case_sensitive_regexp_like_utf8() {
        let values = StringArray::from(vec!["abc"; 5]);

        let patterns = StringArray::from(vec!["^(a)", "^(A)", "(b|d)", "(B|D)", "^(b|c)"]);

        let mut expected_builder: BooleanBuilder = BooleanBuilder::new();
        expected_builder.append_value(true);
        expected_builder.append_value(false);
        expected_builder.append_value(true);
        expected_builder.append_value(false);
        expected_builder.append_value(false);
        let expected = expected_builder.finish();

        let re = regexp_like(&[Rc::new(values), Rc::new(patterns)]).unwrap();

        assert_eq!(re.as_ref(), &expected);
    }

    #[test]
    fn test_case_sensitive_regexp_like_utf8view() {
        let values = StringViewArray::from(vec!["abc"; 5]);

        let patterns = StringArray::from(vec!["^(a)", "^(A)", "(b|d)", "(B|D)", "^(b|c)"]);

        let mut expected_builder: BooleanBuilder = BooleanBuilder::new();
        expected_builder.append_value(true);
        expected_builder.append_value(false);
        expected_builder.append_value(true);
        expected_builder.append_value(false);
        expected_builder.append_value(false);
        let expected = expected_builder.finish();

        let re = regexp_like(&[Rc::new(values), Rc::new(patterns)]).unwrap();

        assert_eq!(re.as_ref(), &expected);
    }

    #[test]
    fn test_case_insensitive_regexp_like_utf8() {
        let values = StringArray::from(vec!["abc"; 5]);
        let patterns = StringArray::from(vec!["^(a)", "^(A)", "(b|d)", "(B|D)", "^(b|c)"]);
        let flags = StringArray::from(vec!["i"; 5]);

        let mut expected_builder: BooleanBuilder = BooleanBuilder::new();
        expected_builder.append_value(true);
        expected_builder.append_value(true);
        expected_builder.append_value(true);
        expected_builder.append_value(true);
        expected_builder.append_value(false);
        let expected = expected_builder.finish();

        let re = regexp_like(&[Rc::new(values), Rc::new(patterns), Rc::new(flags)]).unwrap();

        assert_eq!(re.as_ref(), &expected);
    }

    #[test]
    fn test_case_insensitive_regexp_like_utf8view() {
        let values = StringViewArray::from(vec!["abc"; 5]);
        let patterns = StringViewArray::from(vec!["^(a)", "^(A)", "(b|d)", "(B|D)", "^(b|c)"]);
        let flags = StringArray::from(vec!["i"; 5]);

        let mut expected_builder: BooleanBuilder = BooleanBuilder::new();
        expected_builder.append_value(true);
        expected_builder.append_value(true);
        expected_builder.append_value(true);
        expected_builder.append_value(true);
        expected_builder.append_value(false);
        let expected = expected_builder.finish();

        let re = regexp_like(&[Rc::new(values), Rc::new(patterns), Rc::new(flags)]).unwrap();

        assert_eq!(re.as_ref(), &expected);
    }

    #[test]
    fn test_unsupported_global_flag_regexp_like() {
        let values = StringArray::from(vec!["abc"]);
        let patterns = StringArray::from(vec!["^(a)"]);
        let flags = StringArray::from(vec!["g"]);

        let re_err = regexp_like(&[Rc::new(values), Rc::new(patterns), Rc::new(flags)])
            .expect_err("unsupported flag should have failed");

        assert_eq!(
            re_err.strip_backtrace(),
            "Error during planning: regexp_like() does not support the \"global\" option"
        );
    }

    #[test]
    fn test_regexp_like_scalar_invoke() {
        let args = vec![
            ColumnarValue::Scalar(ScalarValue::Utf8(Some("foobarbequebaz".to_string()))),
            ColumnarValue::Scalar(ScalarValue::Utf8(Some("(bar)(beque)".to_string()))),
        ];
        let result = invoke_regexp_like(args).unwrap();
        match result {
            ColumnarValue::Scalar(ScalarValue::Boolean(Some(true))) => {}
            other => panic!("Unexpected result {other:?}"),
        }
    }

    #[test]
    fn test_const_evaluation_budget() {
        let function = RegexpLikeFunc::new();
        let args = |pattern: &str, flags: Option<&str>| {
            let mut args = vec![
                ScalarValue::Utf8(Some("aaaaa".to_string())),
                ScalarValue::Utf8(Some(pattern.to_string())),
            ];
            if let Some(flags) = flags {
                args.push(ScalarValue::Utf8(Some(flags.to_string())));
            }
            args
        };
        let should_evaluate = |args: Vec<ScalarValue>| {
            let args = args.iter().collect::<Vec<_>>();
            function.should_evaluate_const(&args)
        };

        assert!(should_evaluate(args("^a+$", None)));
        // The node's engine does not unroll repetitions: a nested count compiles small and is folded.
        assert!(should_evaluate(args("a{5}{5}{5}{5}{5}{5}", None)));
        // A pattern longer than the engine takes is left for the execution, with or without flags.
        let long = "a".repeat(teseladb_mql::regex::MAX_PATTERN_LEN + 1);
        assert!(!should_evaluate(args(&long, None)));
        assert!(!should_evaluate(args(&long, Some(""))));
        assert!(!should_evaluate(args(&long, Some("m"))));

        let null_value = vec![
            ScalarValue::Utf8(None),
            ScalarValue::Utf8(Some("a{5}{5}{5}{5}{5}{5}{5}{5}".to_string())),
        ];
        assert!(should_evaluate(null_value));

        // Unsupported flags and syntax errors retain their existing error paths.
        assert!(should_evaluate(args("^a+$", Some("g"))));
        assert!(should_evaluate(args("[", None)));
    }

    #[test]
    fn test_regexp_like_array_scalar_invoke() {
        let values = Rc::new(StringArray::from(vec!["abc", "xyz"]));
        let args = vec![
            ColumnarValue::Array(values),
            ColumnarValue::Scalar(ScalarValue::Utf8(Some("^(a)".to_string()))),
        ];
        let result = invoke_regexp_like(args).unwrap();
        let mut expected_builder = BooleanBuilder::new();
        expected_builder.append_value(true);
        expected_builder.append_value(false);
        let expected = expected_builder.finish();
        match result {
            ColumnarValue::Array(array) => {
                assert_eq!(array.as_ref(), &expected);
            }
            other => panic!("Unexpected result {other:?}"),
        }
    }

    #[test]
    fn test_regexp_like_scalar_flags_with_global() {
        let args = vec![
            ColumnarValue::Scalar(ScalarValue::Utf8(Some("abc".to_string()))),
            ColumnarValue::Scalar(ScalarValue::Utf8(Some("^(a)".to_string()))),
            ColumnarValue::Scalar(ScalarValue::Utf8(Some("ig".to_string()))),
        ];
        let err = invoke_regexp_like(args).expect_err("global flag should be rejected");
        assert_eq!(
            err.strip_backtrace(),
            "Error during planning: regexp_like() does not support the \"global\" option"
        );
    }

    #[test]
    fn test_regexp_like_array_scalar_flags_with_global() {
        let values = Rc::new(StringArray::from(vec!["abc", "xyz"]));
        let args = vec![
            ColumnarValue::Array(values),
            ColumnarValue::Scalar(ScalarValue::Utf8(Some("^(a)".to_string()))),
            ColumnarValue::Scalar(ScalarValue::Utf8(Some("ig".to_string()))),
        ];
        let err = invoke_regexp_like(args).expect_err("global flag should be rejected");
        assert_eq!(
            err.strip_backtrace(),
            "Error during planning: regexp_like() does not support the \"global\" option"
        );
    }
}
