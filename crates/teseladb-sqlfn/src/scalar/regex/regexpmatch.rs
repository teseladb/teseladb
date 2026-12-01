// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! Regex expressions
use crate::scalar::kernels::regexp;
use std::rc::Rc;
use teseladb_columns::array::{Array, ArrayRef, AsArray, Datum};
use teseladb_columns::datatypes::DataType;
use teseladb_columns::datatypes::Field;
use teseladb_sqlplan::common::Result;
use teseladb_sqlplan::common::ScalarValue;
use teseladb_sqlplan::exec_err;
use teseladb_sqlplan::expr::{ColumnarValue, Documentation, ScalarFunctionArgs, TypeSignature};
use teseladb_sqlplan::expr::{ScalarUDFImpl, Signature, Volatility};
use teseladb_sqlplan::plan_err;

/// The SQL function `regexp_match`.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct RegexpMatchFunc {
    signature: Signature,
}

impl RegexpMatchFunc {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(crate::doc::section("Regular Expression Functions"), "Returns the first [regular expression](https://docs.rs/regex/latest/regex/#syntax) matches in a string.".to_string(), "regexp_match(str, regexp[, flags])".to_string())
                .with_sql_example(r#"```sql
            > select regexp_match('Köln', '[a-zA-Z]ö[a-zA-Z]{2}');
            +---------------------------------------------------------+
            | regexp_match(Utf8("Köln"),Utf8("[a-zA-Z]ö[a-zA-Z]{2}")) |
            +---------------------------------------------------------+
            | [Köln]                                                  |
            +---------------------------------------------------------+
            SELECT regexp_match('aBc', '(b|d)', 'i');
            +---------------------------------------------------+
            | regexp_match(Utf8("aBc"),Utf8("(b|d)"),Utf8("i")) |
            +---------------------------------------------------+
            | [B]                                               |
            +---------------------------------------------------+
```
Additional examples can be found [here](https://github.com/apache/tessellate/blob/main/tessellate-examples/examples/builtin_functions/regexp.rs)
"#)
                .with_standard_argument("str", Some("String"))
                .with_argument("regexp", "Regular expression to match against.
            Can be a constant, column, or function.")
                .with_argument("flags", r#"Optional regular expression flags that control the behavior of the regular expression. Refer to the flags reference above for supported flags."#)
                .build()
        })
    }
}

impl Default for RegexpMatchFunc {
    fn default() -> Self {
        Self::new()
    }
}

impl RegexpMatchFunc {
    /// Makes it with its signature.
    pub fn new() -> Self {
        use DataType::*;
        Self {
            signature: Signature::one_of(
                vec![
                    // Planner attempts coercion to the target type starting with the most preferred candidate.
                    // For example, given input `(Utf8View, Utf8)`, it first tries coercing to `(Utf8View, Utf8View)`.
                    // If that fails, it proceeds to `(Utf8, Utf8)`.
                    TypeSignature::Exact(vec![Utf8View, Utf8View]),
                    TypeSignature::Exact(vec![Utf8, Utf8]),
                    TypeSignature::Exact(vec![LargeUtf8, LargeUtf8]),
                    TypeSignature::Exact(vec![Utf8View, Utf8View, Utf8View]),
                    TypeSignature::Exact(vec![Utf8, Utf8, Utf8]),
                    TypeSignature::Exact(vec![LargeUtf8, LargeUtf8, LargeUtf8]),
                ],
                Volatility::Immutable,
            ),
        }
    }
}

impl ScalarUDFImpl for RegexpMatchFunc {
    fn name(&self) -> &str {
        "regexp_match"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, arg_types: &[DataType]) -> Result<DataType> {
        Ok(match &arg_types[0] {
            DataType::Null => DataType::Null,
            other => DataType::List(Rc::new(Field::new_list_field(other.clone(), true))),
        })
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let args = &args.args;

        // A literal pattern is the common case, and handing it to the kernel as
        // a scalar lets the regex be compiled once for the whole array. Any
        // other argument shape falls through to the general path below.
        if let Some(result) = regexp_match_scalar_pattern(args)? {
            return Ok(ColumnarValue::Array(result));
        }

        let len = args.iter().fold(Option::<usize>::None, |acc, arg| match arg {
            ColumnarValue::Scalar(_) => acc,
            ColumnarValue::Array(a) => Some(a.len()),
        });

        let is_scalar = len.is_none();
        let inferred_length = len.unwrap_or(1);
        let args =
            args.iter().map(|arg| arg.to_array(inferred_length)).collect::<Result<Vec<_>>>()?;

        let result = regexp_match(&args);
        if is_scalar {
            // If all inputs are scalar, keeps output as scalar
            let result = result.and_then(|arr| ScalarValue::try_from_array(&arr, 0));
            result.map(ColumnarValue::Scalar)
        } else {
            result.map(ColumnarValue::Array)
        }
    }

    fn documentation(&self) -> Option<&Documentation> {
        self.doc()
    }
}

/// Runs `regexp_match` with the pattern (and flags, if given) passed to the
/// kernel as scalar [`Datum`]s, so the regex is compiled once for the whole
/// array.
///
/// Applies when the values are an array, the pattern is a non-null scalar of
/// the same string type as the values, and the flags, if given, are a scalar of
/// that same type and are not the unsupported "global" flag.
///
/// Returns `Ok(None)` for every other argument shape, leaving the caller's
/// general path to materialize each argument as an array, zip the rows, and
/// raise whatever error the shape warrants.
fn regexp_match_scalar_pattern(args: &[ColumnarValue]) -> Result<Option<ArrayRef>> {
    let (values, pattern, flags) = match args {
        [values, pattern] => (values, pattern, None),
        [values, pattern, flags] => (values, pattern, Some(flags)),
        _ => return Ok(None),
    };

    let (ColumnarValue::Array(values), ColumnarValue::Scalar(pattern)) = (values, pattern) else {
        return Ok(None);
    };
    let flags = match flags {
        // An array of flags has to be zipped with the values row by row.
        Some(ColumnarValue::Array(_)) => return Ok(None),
        Some(ColumnarValue::Scalar(flags)) => Some(flags),
        None => None,
    };

    // The kernel requires the values, the pattern and the flags to share one
    // string type.
    let value_type = values.data_type();

    if !matches!(pattern.try_as_str(), Some(Some(_)))
        || &pattern.data_type() != value_type
        || flags.is_some_and(|flags| {
            flags.try_as_str().flatten().is_some_and(|flags| flags.contains('g'))
                || &flags.data_type() != value_type
        })
    {
        return Ok(None);
    }

    let pattern = pattern.to_scalar()?;
    let flags = flags
        .filter(|flags| flags.try_as_str() != Some(Some("")))
        .map(ScalarValue::to_scalar)
        .transpose()?;

    regexp::regexp_match(values, &pattern, flags.as_ref().map(|flags| flags as &dyn Datum))
        .map(Some)
        // The kernel compiles the pattern. A scalar argument reaches it as an
        // array of one value.
        .map_err(|error| {
            super::explain_regexp_kernel_error(
                "regexp_match",
                error,
                // The kernel compiles the one pattern up front, whatever the
                // values are.
                None,
                pattern.get().0,
                flags.as_ref().map(|flags| flags.get().0),
            )
        })
}

/// Regexp match.
pub fn regexp_match(args: &[ArrayRef]) -> Result<ArrayRef> {
    match args.len() {
        2 => regexp::regexp_match(&args[0], &args[1], None).map_err(|error| {
            super::explain_regexp_kernel_error(
                "regexp_match",
                error,
                Some(args[0].as_ref()),
                args[1].as_ref(),
                None,
            )
        }),
        3 => {
            match args[2].data_type() {
                DataType::Utf8View => {
                    if args[2].as_string_view().iter().any(|s| s.is_some_and(|s| s.contains('g'))) {
                        return plan_err!("regexp_match() does not support the \"global\" option");
                    }
                }
                DataType::Utf8 => {
                    if args[2].as_string::<i32>().iter().any(|s| s.is_some_and(|s| s.contains('g')))
                    {
                        return plan_err!("regexp_match() does not support the \"global\" option");
                    }
                }
                DataType::LargeUtf8 => {
                    if args[2].as_string::<i64>().iter().any(|s| s.is_some_and(|s| s.contains('g')))
                    {
                        return plan_err!("regexp_match() does not support the \"global\" option");
                    }
                }
                e => {
                    return plan_err!("regexp_match was called with unexpected data type {e:?}");
                }
            }

            let flags = super::normalize_empty_flags(&args[2])?;
            regexp::regexp_match(&args[0], &args[1], Some(&flags)).map_err(|error| {
                super::explain_regexp_kernel_error(
                    "regexp_match",
                    error,
                    Some(args[0].as_ref()),
                    args[1].as_ref(),
                    Some(flags.as_ref()),
                )
            })
        }
        other => exec_err!(
            "regexp_match was called with {other} arguments. It requires at least 2 and at most 3."
        ),
    }
}
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use crate::scalar::regex::regexpmatch::regexp_match;
    use std::rc::Rc;
    use teseladb_columns::array::StringArray;
    use teseladb_columns::array::{GenericStringBuilder, ListBuilder};

    #[test]
    fn test_case_sensitive_regexp_match() {
        let values = StringArray::from(vec!["abc"; 5]);
        let patterns = StringArray::from(vec!["^(a)", "^(A)", "(b|d)", "(B|D)", "^(b|c)"]);

        let elem_builder: GenericStringBuilder<i32> = GenericStringBuilder::new();
        let mut expected_builder = ListBuilder::new(elem_builder);
        expected_builder.values().append_value("a");
        expected_builder.append(true);
        expected_builder.append(false);
        expected_builder.values().append_value("b");
        expected_builder.append(true);
        expected_builder.append(false);
        expected_builder.append(false);
        let expected = expected_builder.finish();

        let re = regexp_match(&[Rc::new(values), Rc::new(patterns)]).unwrap();

        assert_eq!(re.as_ref(), &expected);
    }

    #[test]
    fn test_case_insensitive_regexp_match() {
        let values = StringArray::from(vec!["abc"; 5]);
        let patterns = StringArray::from(vec!["^(a)", "^(A)", "(b|d)", "(B|D)", "^(b|c)"]);
        let flags = StringArray::from(vec!["i"; 5]);

        let elem_builder: GenericStringBuilder<i32> = GenericStringBuilder::new();
        let mut expected_builder = ListBuilder::new(elem_builder);
        expected_builder.values().append_value("a");
        expected_builder.append(true);
        expected_builder.values().append_value("a");
        expected_builder.append(true);
        expected_builder.values().append_value("b");
        expected_builder.append(true);
        expected_builder.values().append_value("b");
        expected_builder.append(true);
        expected_builder.append(false);
        let expected = expected_builder.finish();

        let re = regexp_match(&[Rc::new(values), Rc::new(patterns), Rc::new(flags)]).unwrap();

        assert_eq!(re.as_ref(), &expected);
    }

    #[test]
    fn test_unsupported_global_flag_regexp_match() {
        let values = StringArray::from(vec!["abc"]);
        let patterns = StringArray::from(vec!["^(a)"]);
        let flags = StringArray::from(vec!["g"]);

        let re_err = regexp_match(&[Rc::new(values), Rc::new(patterns), Rc::new(flags)])
            .expect_err("unsupported flag should have failed");

        assert_eq!(
            re_err.strip_backtrace(),
            "Error during planning: regexp_match() does not support the \"global\" option"
        );
    }

    /// The literal-pattern fast path must agree with the general path that
    /// zips a pattern array with the values, for every argument shape.
    #[test]
    fn test_scalar_pattern_matches_array_pattern() {
        use super::{RegexpMatchFunc, ScalarValue};
        use teseladb_columns::array::{Array, ArrayRef};
        use teseladb_columns::datatypes::{DataType, Field};
        use teseladb_sqlplan::common::config::ConfigOptions;
        use teseladb_sqlplan::expr::{ColumnarValue, ScalarFunctionArgs, ScalarUDFImpl};

        let values = Rc::new(StringArray::from(vec![
            Some("abc"),
            Some("ABC"),
            None,
            Some(""),
            Some("a-b-c"),
        ])) as ArrayRef;

        for pattern in ["([a-z])(b)?", "^(A)", "no-match", "", "[a-z]+"] {
            for flags in [None, Some("i")] {
                let mut scalar_args = vec![
                    ColumnarValue::Array(Rc::clone(&values)),
                    ColumnarValue::Scalar(ScalarValue::Utf8(Some(pattern.to_string()))),
                ];
                let mut array_args = vec![
                    Rc::clone(&values),
                    Rc::new(StringArray::from(vec![pattern; values.len()])) as ArrayRef,
                ];
                if let Some(flags) = flags {
                    scalar_args
                        .push(ColumnarValue::Scalar(ScalarValue::Utf8(Some(flags.to_string()))));
                    array_args
                        .push(Rc::new(StringArray::from(vec![flags; values.len()])) as ArrayRef);
                }

                let arg_fields = scalar_args
                    .iter()
                    .enumerate()
                    .map(|(idx, arg)| {
                        Field::new(format!("arg_{idx}"), arg.data_type(), true).into()
                    })
                    .collect();
                let actual = RegexpMatchFunc::new()
                    .invoke_with_args(ScalarFunctionArgs {
                        args: scalar_args,
                        arg_fields,
                        number_rows: values.len(),
                        return_field: Field::new_list(
                            "f",
                            Field::new_list_field(DataType::Utf8, true),
                            true,
                        )
                        .into(),
                        config_options: Rc::new(ConfigOptions::default()),
                    })
                    .unwrap()
                    .to_array(values.len())
                    .unwrap();

                let expected = regexp_match(&array_args).unwrap();
                assert_eq!(&actual, &expected, "pattern={pattern:?} flags={flags:?}");
            }
        }
    }
}
