// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

use std::rc::Rc;

use crate::scalar::strings::{
    BulkNullStringArrayBuilder, GenericStringArrayBuilder, StringViewArrayBuilder,
};
use crate::scalar::utils::make_scalar_function;
use DataType::{LargeUtf8, Utf8, Utf8View};
use teseladb_columns::array::{Array, ArrayRef, AsArray, StringArrayType};
use teseladb_columns::datatypes::DataType;
use teseladb_sqlplan::common::Result;
use teseladb_sqlplan::common::types::logical_string;
use teseladb_sqlplan::common::utils::offset_span_len;
use teseladb_sqlplan::expr::{
    Coercion, ColumnarValue, Documentation, EncodingPreservation, ScalarFunctionArgs,
    ScalarUDFImpl, Signature, TypeSignatureClass, Volatility,
};

/// The SQL function `reverse`.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct ReverseFunc {
    signature: Signature,
}

impl ReverseFunc {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(
                crate::doc::section("String Functions"),
                "Reverses the character order of a string.".to_string(),
                "reverse(str)".to_string(),
            )
            .with_sql_example(
                r#"```sql
> select reverse('tessellate');
+-----------------------------+
| reverse(Utf8("tessellate")) |
+-----------------------------+
| noisufatad                  |
+-----------------------------+
```"#,
            )
            .with_standard_argument("str", Some("String"))
            .build()
        })
    }
}

impl Default for ReverseFunc {
    fn default() -> Self {
        Self::new()
    }
}

impl ReverseFunc {
    /// Makes it with its signature.
    pub fn new() -> Self {
        Self {
            signature: Signature::coercible(
                vec![
                    Coercion::new_implicit_native(logical_string(), vec![TypeSignatureClass::Any])
                        .with_encoding_preservation(EncodingPreservation::dictionary()),
                ],
                Volatility::Immutable,
            ),
        }
    }
}

impl ScalarUDFImpl for ReverseFunc {
    fn name(&self) -> &str {
        "reverse"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, arg_types: &[DataType]) -> Result<DataType> {
        Ok(arg_types[0].clone())
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        make_scalar_function(reverse, vec![])(&args.args)
    }

    fn documentation(&self) -> Option<&Documentation> {
        self.doc()
    }
}

/// Reverses the order of the characters in the string `reverse('abcde') = 'edcba'`.
/// The implementation uses UTF-8 code points as characters
fn reverse(args: &[ArrayRef]) -> Result<ArrayRef> {
    let len = args[0].len();

    match args[0].data_type() {
        LargeUtf8 => {
            let string_array = args[0].as_string::<i64>();
            reverse_impl(
                &string_array,
                GenericStringArrayBuilder::<i64>::with_capacity(
                    len,
                    offset_span_len(string_array.offsets()),
                ),
            )
        }
        Utf8 => {
            let string_array = args[0].as_string::<i32>();
            reverse_impl(
                &string_array,
                GenericStringArrayBuilder::<i32>::with_capacity(
                    len,
                    offset_span_len(string_array.offsets()),
                ),
            )
        }
        Utf8View => {
            reverse_impl(&args[0].as_string_view(), StringViewArrayBuilder::with_capacity(len))
        }
        DataType::Dictionary(_, _) => {
            let dictionary = args[0].as_any_dictionary();
            let converted = reverse(&[Rc::clone(dictionary.values())])?;
            Ok(dictionary.with_values(converted))
        }
        _ => unreachable!("Reverse can only be applied to Utf8View, Utf8 and LargeUtf8 types"),
    }
}

fn reverse_impl<'a, StringArrType, B>(
    string_array: &StringArrType,
    mut array_builder: B,
) -> Result<ArrayRef>
where
    StringArrType: StringArrayType<'a>,
    B: BulkNullStringArrayBuilder,
{
    let item_len = string_array.len();
    // Null-preserving: reuse the input null buffer as the output null buffer.
    let nulls = string_array.nulls().cloned();
    let mut string_buf = String::new();
    let mut byte_buf = Vec::<u8>::new();

    if let Some(ref n) = nulls {
        for i in 0..item_len {
            if n.is_null(i) {
                array_builder.append_placeholder();
            } else {
                let s = string_array.value(i);
                append_reversed(s, &mut array_builder, &mut byte_buf, &mut string_buf);
            }
        }
    } else {
        for i in 0..item_len {
            let s = string_array.value(i);
            append_reversed(s, &mut array_builder, &mut byte_buf, &mut string_buf);
        }
    }

    array_builder.finish(nulls)
}

#[inline]
fn append_reversed<B: BulkNullStringArrayBuilder>(
    s: &str,
    builder: &mut B,
    byte_buf: &mut Vec<u8>,
    string_buf: &mut String,
) {
    if s.is_ascii() {
        // reverse bytes directly since ASCII characters are single bytes
        byte_buf.extend(s.as_bytes());
        byte_buf.reverse();
        let reversed = std::str::from_utf8(byte_buf).expect("the bytes are text");
        builder.append_value(reversed);
        byte_buf.clear();
    } else {
        string_buf.extend(s.chars().rev());
        builder.append_value(string_buf);
        string_buf.clear();
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_columns::array::{Array, LargeStringArray, StringArray, StringViewArray};
    use teseladb_columns::datatypes::DataType::{LargeUtf8, Utf8, Utf8View};

    use teseladb_sqlplan::common::{Result, ScalarValue};
    use teseladb_sqlplan::expr::{ColumnarValue, ScalarUDFImpl};

    use crate::scalar::unicode::reverse::ReverseFunc;
    use crate::scalar::utils::test::test_function;

    macro_rules! test_reverse {
        ($INPUT:expr, $EXPECTED:expr) => {
            test_function!(
                ReverseFunc::new(),
                vec![ColumnarValue::Scalar(ScalarValue::Utf8($INPUT))],
                $EXPECTED,
                &str,
                Utf8,
                StringArray
            );

            test_function!(
                ReverseFunc::new(),
                vec![ColumnarValue::Scalar(ScalarValue::LargeUtf8($INPUT))],
                $EXPECTED,
                &str,
                LargeUtf8,
                LargeStringArray
            );

            test_function!(
                ReverseFunc::new(),
                vec![ColumnarValue::Scalar(ScalarValue::Utf8View($INPUT))],
                $EXPECTED,
                &str,
                Utf8View,
                StringViewArray
            );
        };
    }

    #[test]
    fn test_functions() -> Result<()> {
        test_reverse!(Some("abcde".into()), Ok(Some("edcba")));
        // `reverse` works per `char`, so a decomposed grapheme is split from its base char ...
        test_reverse!(Some("low\u{308}ks".into()), Ok(Some("sk\u{308}wol")));
        // ... while the composed form is a single `char` and stays intact.
        test_reverse!(Some("lo\u{1e85}ks".into()), Ok(Some("sk\u{1e85}ol")));
        test_reverse!(None, Ok(None));

        Ok(())
    }

    #[test]
    fn test_array_with_nulls() {
        use crate::scalar::unicode::reverse::reverse;
        use std::rc::Rc;
        use teseladb_columns::array::ArrayRef;

        let input_values = vec![Some("abcd"), None, Some("XYZ"), Some("héllo"), None];
        let expected: Vec<Option<&str>> =
            vec![Some("dcba"), None, Some("ZYX"), Some("olléh"), None];

        let cases: Vec<(&str, ArrayRef)> = vec![
            ("StringArray", Rc::new(StringArray::from(input_values.clone()))),
            ("LargeStringArray", Rc::new(LargeStringArray::from(input_values.clone()))),
            ("StringViewArray", Rc::new(StringViewArray::from(input_values.clone()))),
        ];

        for (label, input) in cases {
            let out = reverse(&[input]).unwrap();
            assert_eq!(out.len(), expected.len(), "{label}: length mismatch");

            let actual: Vec<Option<&str>> = match out.data_type() {
                Utf8 => out.as_any().downcast_ref::<StringArray>().unwrap().iter().collect(),
                LargeUtf8 => {
                    out.as_any().downcast_ref::<LargeStringArray>().unwrap().iter().collect()
                }
                Utf8View => {
                    out.as_any().downcast_ref::<StringViewArray>().unwrap().iter().collect()
                }
                other => panic!("{label}: unexpected output type {other:?}"),
            };
            assert_eq!(actual, expected, "{label}: value mismatch");
        }
    }
}
