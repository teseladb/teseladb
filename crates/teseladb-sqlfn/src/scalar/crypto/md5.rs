// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

use std::rc::Rc;
use teseladb_columns::{
    array::{Array, BinaryViewBuilder},
    datatypes::DataType,
};
use teseladb_sqlplan::common::{
    Result, ScalarValue,
    cast::as_binary_array,
    types::{logical_binary, logical_string},
    utils::hex::{HexCase, encode_bytes_into},
    utils::take_function_args,
};
use teseladb_sqlplan::expr::{
    ColumnarValue, Documentation, ScalarFunctionArgs, ScalarUDFImpl, Signature, TypeSignature,
    Volatility,
};
use teseladb_sqlplan::expr_common::signature::{Coercion, TypeSignatureClass};
use teseladb_sqlplan::internal_err;

use crate::scalar::crypto::basic::{DigestAlgorithm, digest_process};

/// The SQL function `md5`.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct Md5Func {
    signature: Signature,
}

impl Md5Func {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(
                crate::doc::section("Hashing Functions"),
                "Computes an MD5 128-bit checksum for a string expression.".to_string(),
                "md5(expression)".to_string(),
            )
            .with_sql_example(
                r#"```sql
> select md5('foo');
+----------------------------------+
| md5(Utf8("foo"))                 |
+----------------------------------+
| acbd18db4cc2f85cedef654fccc4a4d8 |
+----------------------------------+
```"#,
            )
            .with_standard_argument("expression", Some("String"))
            .build()
        })
    }
}

impl Default for Md5Func {
    fn default() -> Self {
        Self::new()
    }
}

impl Md5Func {
    /// Makes it with its signature.
    pub fn new() -> Self {
        Self {
            signature: Signature::one_of(
                vec![
                    TypeSignature::Coercible(vec![Coercion::new_exact(
                        TypeSignatureClass::Native(logical_string()),
                    )]),
                    TypeSignature::Coercible(vec![Coercion::new_exact(
                        TypeSignatureClass::Native(logical_binary()),
                    )]),
                ],
                Volatility::Immutable,
            ),
        }
    }
}

impl ScalarUDFImpl for Md5Func {
    fn name(&self) -> &str {
        "md5"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, _arg_types: &[DataType]) -> Result<DataType> {
        Ok(DataType::Utf8View)
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        md5(&args.args)
    }

    fn documentation(&self) -> Option<&Documentation> {
        self.doc()
    }
}

fn md5(args: &[ColumnarValue]) -> Result<ColumnarValue> {
    let [data] = take_function_args("md5", args)?;
    let value = digest_process(data, DigestAlgorithm::Md5)?;

    // md5 requires special handling because of its unique utf8view return type
    Ok(match value {
        ColumnarValue::Array(array) => {
            let binary_array = as_binary_array(&array)?;
            let mut byte_builder = BinaryViewBuilder::with_capacity(binary_array.len());
            let mut hex_bytes = Vec::with_capacity(32);

            for i in 0..binary_array.len() {
                if binary_array.is_null(i) {
                    byte_builder.append_null();
                    continue;
                }

                hex_bytes.clear();
                let digest = binary_array.value(i);
                encode_bytes_into(digest, HexCase::Lower, &mut hex_bytes);
                byte_builder.append_value(&hex_bytes);
            }

            let str_array = {
                // Safe: `encode_bytes_into` only writes ASCII hex digits, so the bytes are valid UTF-8.
                byte_builder.finish().to_string_view().expect("the bytes are text")
            };
            ColumnarValue::Array(Rc::new(str_array))
        }
        ColumnarValue::Scalar(ScalarValue::Binary(opt)) => {
            ColumnarValue::Scalar(ScalarValue::Utf8View(opt.map(|b| {
                let mut hex_bytes = Vec::with_capacity(b.len() * 2);
                encode_bytes_into(&b, HexCase::Lower, &mut hex_bytes);
                // Safe: `encode_bytes_into` only writes ASCII hex digits, so the bytes are valid UTF-8.
                String::from_utf8(hex_bytes).expect("the bytes are text")
            })))
        }
        _ => return internal_err!("Impossibly got invalid results from digest"),
    })
}
