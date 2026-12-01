// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

use teseladb_columns::compute::kernels::length::length;
use teseladb_columns::datatypes::DataType;

use crate::scalar::utils::{transform_leaf_type_preserving_encoding, utf8_to_int_type};
use teseladb_sqlplan::common::types::logical_string;
use teseladb_sqlplan::common::utils::take_function_args;
use teseladb_sqlplan::common::{Result, ScalarValue};
use teseladb_sqlplan::expr::{
    Coercion, ColumnarValue, Documentation, EncodingPreservation, ScalarFunctionArgs,
    ScalarUDFImpl, Signature, TypeSignature, TypeSignatureClass, Volatility,
};

/// The SQL function `octet_length`.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct OctetLengthFunc {
    signature: Signature,
}

impl OctetLengthFunc {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(crate::doc::section("String Functions"), "Returns the length of a string or binary in bytes.".to_string(), "octet_length(str)".to_string())
                .with_sql_example(r#"```sql
> select octet_length('Ångström');
+--------------------------------+
| octet_length(Utf8("Ångström")) |
+--------------------------------+
| 10                             |
+--------------------------------+
```"#)
                .with_argument("str", "String or binary expression to operate on. Can be a constant, column, or function, and any combination of operators.")
                .with_related_udf("bit_length")
                .with_related_udf("length")
                .build()
        })
    }
}

impl Default for OctetLengthFunc {
    fn default() -> Self {
        Self::new()
    }
}

impl OctetLengthFunc {
    /// Makes it with its signature.
    pub fn new() -> Self {
        Self {
            signature: Signature::one_of(
                vec![
                    TypeSignature::Coercible(vec![
                        Coercion::new_exact(TypeSignatureClass::Native(logical_string()))
                            .with_encoding_preservation(EncodingPreservation::dictionary()),
                    ]),
                    // `TypeSignatureClass::Binary` also admits FixedSizeBinary,
                    // which `Native(logical_binary())` would reject.
                    TypeSignature::Coercible(vec![
                        Coercion::new_exact(TypeSignatureClass::Binary)
                            .with_encoding_preservation(EncodingPreservation::dictionary()),
                    ]),
                ],
                Volatility::Immutable,
            ),
        }
    }
}

impl ScalarUDFImpl for OctetLengthFunc {
    fn name(&self) -> &str {
        "octet_length"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, arg_types: &[DataType]) -> Result<DataType> {
        transform_leaf_type_preserving_encoding(&arg_types[0], &|data_type| {
            utf8_to_int_type(data_type, "octet_length")
        })
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let [array] = take_function_args(self.name(), &args.args)?;

        match array {
            ColumnarValue::Array(v) => Ok(ColumnarValue::Array(length(v.as_ref())?)),
            ColumnarValue::Scalar(v) => Ok(ColumnarValue::Scalar(octet_length_scalar(v))),
        }
    }

    fn documentation(&self) -> Option<&Documentation> {
        self.doc()
    }
}

fn octet_length_scalar(value: &ScalarValue) -> ScalarValue {
    match value {
        ScalarValue::Utf8(v) => ScalarValue::Int32(v.as_ref().map(|x| x.len() as i32)),
        ScalarValue::LargeUtf8(v) => ScalarValue::Int64(v.as_ref().map(|x| x.len() as i64)),
        ScalarValue::Utf8View(v) => ScalarValue::Int32(v.as_ref().map(|x| x.len() as i32)),
        ScalarValue::Binary(v) => ScalarValue::Int32(v.as_ref().map(|x| x.len() as i32)),
        ScalarValue::LargeBinary(v) => ScalarValue::Int64(v.as_ref().map(|x| x.len() as i64)),
        ScalarValue::BinaryView(v) => ScalarValue::Int32(v.as_ref().map(|x| x.len() as i32)),
        ScalarValue::FixedSizeBinary(_, v) => {
            ScalarValue::Int32(v.as_ref().map(|x| x.len() as i32))
        }
        ScalarValue::Dictionary(key_type, value) => {
            ScalarValue::Dictionary(key_type.clone(), Box::new(octet_length_scalar(value)))
        }
        _ => unreachable!("OctetLengthFunc"),
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use std::rc::Rc;

    use teseladb_columns::array::{
        Array, BinaryArray, BinaryViewArray, FixedSizeBinaryArray, Int32Array, Int64Array,
        LargeBinaryArray, StringArray,
    };
    use teseladb_columns::datatypes::DataType::{Int32, Int64};

    use teseladb_sqlplan::common::Result;
    use teseladb_sqlplan::common::ScalarValue;
    use teseladb_sqlplan::exec_err;
    use teseladb_sqlplan::expr::{ColumnarValue, ScalarUDFImpl};

    use crate::scalar::string::octet_length::OctetLengthFunc;
    use crate::scalar::utils::test::test_function;

    #[test]
    fn test_functions() -> Result<()> {
        test_function!(
            OctetLengthFunc::new(),
            vec![ColumnarValue::Scalar(ScalarValue::Int32(Some(12)))],
            exec_err!("The OCTET_LENGTH function can only accept strings, but got Int32."),
            i32,
            Int32,
            Int32Array
        );
        test_function!(
            OctetLengthFunc::new(),
            vec![ColumnarValue::Array(Rc::new(StringArray::from(vec![
                String::from("chars"),
                String::from("chars2"),
            ])))],
            Ok(Some(5)),
            i32,
            Int32,
            Int32Array
        );
        test_function!(
            OctetLengthFunc::new(),
            vec![
                ColumnarValue::Scalar(ScalarValue::Utf8(Some(String::from("chars")))),
                ColumnarValue::Scalar(ScalarValue::Utf8(Some(String::from("chars"))))
            ],
            exec_err!("octet_length function requires 1 argument, got 2"),
            i32,
            Int32,
            Int32Array
        );
        test_function!(
            OctetLengthFunc::new(),
            vec![ColumnarValue::Scalar(ScalarValue::Utf8(Some(String::from("chars"))))],
            Ok(Some(5)),
            i32,
            Int32,
            Int32Array
        );
        test_function!(
            OctetLengthFunc::new(),
            vec![ColumnarValue::Scalar(ScalarValue::Utf8(Some(String::from("josé"))))],
            Ok(Some(5)),
            i32,
            Int32,
            Int32Array
        );
        test_function!(
            OctetLengthFunc::new(),
            vec![ColumnarValue::Scalar(ScalarValue::Utf8(Some(String::from(""))))],
            Ok(Some(0)),
            i32,
            Int32,
            Int32Array
        );
        test_function!(
            OctetLengthFunc::new(),
            vec![ColumnarValue::Scalar(ScalarValue::Utf8(None))],
            Ok(None),
            i32,
            Int32,
            Int32Array
        );
        test_function!(
            OctetLengthFunc::new(),
            vec![ColumnarValue::Scalar(ScalarValue::Utf8View(Some(String::from(
                "joséjoséjoséjosé"
            ))))],
            Ok(Some(20)),
            i32,
            Int32,
            Int32Array
        );
        test_function!(
            OctetLengthFunc::new(),
            vec![ColumnarValue::Scalar(ScalarValue::Utf8View(Some(String::from("josé"))))],
            Ok(Some(5)),
            i32,
            Int32,
            Int32Array
        );
        test_function!(
            OctetLengthFunc::new(),
            vec![ColumnarValue::Scalar(ScalarValue::Utf8View(Some(String::from(""))))],
            Ok(Some(0)),
            i32,
            Int32,
            Int32Array
        );

        // Binary inputs: byte length, no string coercion.
        test_function!(
            OctetLengthFunc::new(),
            vec![ColumnarValue::Array(Rc::new(BinaryArray::from(vec![
                &b"chars"[..],
                &b"chars2"[..],
            ])))],
            Ok(Some(5)),
            i32,
            Int32,
            Int32Array
        );
        test_function!(
            OctetLengthFunc::new(),
            vec![ColumnarValue::Scalar(ScalarValue::Binary(Some(b"chars".to_vec())))],
            Ok(Some(5)),
            i32,
            Int32,
            Int32Array
        );
        // Arbitrary non-UTF-8 bytes: the case CAST(col AS VARCHAR) cannot serve.
        test_function!(
            OctetLengthFunc::new(),
            vec![ColumnarValue::Scalar(ScalarValue::Binary(Some(vec![0xff, 0xfe, 0x00, 0x80])))],
            Ok(Some(4)),
            i32,
            Int32,
            Int32Array
        );
        test_function!(
            OctetLengthFunc::new(),
            vec![ColumnarValue::Scalar(ScalarValue::Binary(Some(vec![])))],
            Ok(Some(0)),
            i32,
            Int32,
            Int32Array
        );
        test_function!(
            OctetLengthFunc::new(),
            vec![ColumnarValue::Scalar(ScalarValue::Binary(None))],
            Ok(None),
            i32,
            Int32,
            Int32Array
        );
        test_function!(
            OctetLengthFunc::new(),
            vec![ColumnarValue::Array(Rc::new(BinaryViewArray::from(vec![
                &b"chars"[..],
                &b"chars2"[..],
            ])))],
            Ok(Some(5)),
            i32,
            Int32,
            Int32Array
        );
        test_function!(
            OctetLengthFunc::new(),
            vec![ColumnarValue::Scalar(ScalarValue::BinaryView(Some(b"chars".to_vec())))],
            Ok(Some(5)),
            i32,
            Int32,
            Int32Array
        );
        // FixedSizeBinary reports its fixed width per non-null row.
        test_function!(
            OctetLengthFunc::new(),
            vec![ColumnarValue::Array(Rc::new(FixedSizeBinaryArray::try_from_iter(
                vec![&b"abc"[..], &b"def"[..]].into_iter()
            )?))],
            Ok(Some(3)),
            i32,
            Int32,
            Int32Array
        );
        test_function!(
            OctetLengthFunc::new(),
            vec![ColumnarValue::Scalar(ScalarValue::FixedSizeBinary(5, Some(b"chars".to_vec())))],
            Ok(Some(5)),
            i32,
            Int32,
            Int32Array
        );
        test_function!(
            OctetLengthFunc::new(),
            vec![ColumnarValue::Scalar(ScalarValue::FixedSizeBinary(5, None))],
            Ok(None),
            i32,
            Int32,
            Int32Array
        );
        // LargeBinary widens the return type to Int64, mirroring LargeUtf8.
        test_function!(
            OctetLengthFunc::new(),
            vec![ColumnarValue::Array(Rc::new(LargeBinaryArray::from(vec![
                &b"chars"[..],
                &b"chars2"[..]
            ])))],
            Ok(Some(5)),
            i64,
            Int64,
            Int64Array
        );
        test_function!(
            OctetLengthFunc::new(),
            vec![ColumnarValue::Scalar(ScalarValue::LargeBinary(Some(b"chars".to_vec())))],
            Ok(Some(5)),
            i64,
            Int64,
            Int64Array
        );

        Ok(())
    }
}
