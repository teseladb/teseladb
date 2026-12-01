// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

use crate::scalar::utils::transform_leaf_type_preserving_encoding;
use std::rc::Rc;
use teseladb_columns::array::{ArrayRef, AsArray, Int32Array, StringArrayType};
use teseladb_columns::datatypes::DataType;
use teseladb_columns::error::ArrowError;
use teseladb_sqlplan::common::types::logical_string;
use teseladb_sqlplan::common::utils::take_function_args;
use teseladb_sqlplan::common::{Result, ScalarValue};
use teseladb_sqlplan::expr::{
    ColumnarValue, Documentation, EncodingPreservation, TypeSignatureClass,
};
use teseladb_sqlplan::expr::{ScalarFunctionArgs, ScalarUDFImpl, Signature, Volatility};
use teseladb_sqlplan::expr_common::signature::Coercion;
use teseladb_sqlplan::internal_err;

/// The SQL function `ascii`.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct AsciiFunc {
    signature: Signature,
}

impl AsciiFunc {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(
                crate::doc::section("String Functions"),
                "Returns the first Unicode scalar value of a string.".to_string(),
                "ascii(str)".to_string(),
            )
            .with_sql_example(
                r#"```sql
> select ascii('abc');
+--------------------+
| ascii(Utf8("abc")) |
+--------------------+
| 97                 |
+--------------------+
> select ascii('🚀');
+-------------------+
| ascii(Utf8("🚀")) |
+-------------------+
| 128640            |
+-------------------+
```"#,
            )
            .with_standard_argument("str", Some("String"))
            .with_related_udf("chr")
            .build()
        })
    }
}

impl Default for AsciiFunc {
    fn default() -> Self {
        Self::new()
    }
}

impl AsciiFunc {
    /// Makes it with its signature.
    pub fn new() -> Self {
        Self {
            signature: Signature::coercible(
                vec![
                    Coercion::new_exact(TypeSignatureClass::Native(logical_string()))
                        .with_encoding_preservation(EncodingPreservation::dictionary()),
                ],
                Volatility::Immutable,
            ),
        }
    }
}

impl ScalarUDFImpl for AsciiFunc {
    fn name(&self) -> &str {
        "ascii"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, arg_types: &[DataType]) -> Result<DataType> {
        transform_leaf_type_preserving_encoding(&arg_types[0], &|_| Ok(DataType::Int32))
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let [arg] = take_function_args(self.name(), args.args)?;

        match arg {
            ColumnarValue::Scalar(scalar) => Ok(ColumnarValue::Scalar(ascii_scalar(&scalar)?)),
            ColumnarValue::Array(array) => Ok(ColumnarValue::Array(ascii(&[array])?)),
        }
    }

    fn documentation(&self) -> Option<&Documentation> {
        self.doc()
    }
}

fn ascii_scalar(scalar: &ScalarValue) -> Result<ScalarValue> {
    match scalar {
        ScalarValue::Utf8(value) | ScalarValue::LargeUtf8(value) | ScalarValue::Utf8View(value) => {
            Ok(ScalarValue::Int32(value.as_deref().map(first_char_code)))
        }
        ScalarValue::Dictionary(key_type, value) => {
            Ok(ScalarValue::Dictionary(key_type.clone(), Box::new(ascii_scalar(value)?)))
        }
        _ => internal_err!("Unexpected data type {:?} for function ascii", scalar.data_type()),
    }
}

/// Returns the Unicode scalar value of the first character of `s`, or 0 when
/// `s` is empty. Reads the leading byte first so the common all-ASCII case
/// avoids constructing a `char` iterator and decoding a multi-byte sequence.
#[inline]
fn first_char_code(s: &str) -> i32 {
    match s.as_bytes().first() {
        None => 0,
        // ASCII byte: the codepoint equals the byte value.
        Some(&b) if b < 0x80 => b as i32,
        // Leading byte of a multi-byte sequence: decode the first char.
        Some(_) => s.chars().next().map_or(0, |c| c as i32),
    }
}

fn calculate_ascii<'a, V>(array: &V) -> Result<ArrayRef, ArrowError>
where
    V: StringArrayType<'a, Item = &'a str>,
{
    let len = array.len();
    let nulls = array.nulls().cloned();

    // Split the null-handling out of the hot loop: when there is no null
    // buffer every index is valid, so we can skip the per-element null check
    // and use unchecked accessors.
    let values: Vec<i32> = match nulls {
        Some(ref n) => (0..len)
            .map(|i| {
                if n.is_null(i) {
                    0
                } else {
                    let s = array.value(i);
                    first_char_code(s)
                }
            })
            .collect(),
        None => (0..len)
            .map(|i| {
                let s = array.value(i);
                first_char_code(s)
            })
            .collect(),
    };

    let array = Int32Array::new(values.into(), nulls);

    Ok(Rc::new(array))
}

/// Returns the numeric code of the first character of the argument.
pub fn ascii(args: &[ArrayRef]) -> Result<ArrayRef> {
    match args[0].data_type() {
        DataType::Utf8 => {
            let string_array = args[0].as_string::<i32>();
            Ok(calculate_ascii(&string_array)?)
        }
        DataType::LargeUtf8 => {
            let string_array = args[0].as_string::<i64>();
            Ok(calculate_ascii(&string_array)?)
        }
        DataType::Utf8View => {
            let string_array = args[0].as_string_view();
            Ok(calculate_ascii(&string_array)?)
        }
        DataType::Dictionary(_, _) => {
            let dictionary = args[0].as_any_dictionary();
            let converted = ascii(&[Rc::clone(dictionary.values())])?;
            Ok(dictionary.with_values(converted))
        }
        _ => internal_err!("Unsupported data type"),
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use crate::scalar::string::ascii::AsciiFunc;
    use crate::scalar::utils::test::test_function;
    use teseladb_columns::array::{Array, Int32Array};
    use teseladb_columns::datatypes::DataType::Int32;
    use teseladb_sqlplan::common::{Result, ScalarValue};
    use teseladb_sqlplan::expr::{ColumnarValue, ScalarUDFImpl};

    macro_rules! test_ascii {
        ($INPUT:expr, $EXPECTED:expr) => {
            test_function!(
                AsciiFunc::new(),
                vec![ColumnarValue::Scalar(ScalarValue::Utf8($INPUT))],
                $EXPECTED,
                i32,
                Int32,
                Int32Array
            );

            test_function!(
                AsciiFunc::new(),
                vec![ColumnarValue::Scalar(ScalarValue::LargeUtf8($INPUT))],
                $EXPECTED,
                i32,
                Int32,
                Int32Array
            );

            test_function!(
                AsciiFunc::new(),
                vec![ColumnarValue::Scalar(ScalarValue::Utf8View($INPUT))],
                $EXPECTED,
                i32,
                Int32,
                Int32Array
            );
        };
    }

    #[test]
    fn test_functions() -> Result<()> {
        test_ascii!(Some(String::from("x")), Ok(Some(120)));
        test_ascii!(Some(String::from("a")), Ok(Some(97)));
        test_ascii!(Some(String::from("")), Ok(Some(0)));
        test_ascii!(Some(String::from("🚀")), Ok(Some(128640)));
        test_ascii!(Some(String::from("\n")), Ok(Some(10)));
        test_ascii!(Some(String::from("\t")), Ok(Some(9)));
        test_ascii!(None, Ok(None));
        Ok(())
    }
}
