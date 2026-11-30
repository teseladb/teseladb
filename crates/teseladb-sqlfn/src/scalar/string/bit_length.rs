// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

use teseladb_columns::compute::kernels::length::bit_length;
use teseladb_columns::datatypes::DataType;

use crate::scalar::utils::{transform_leaf_type_preserving_encoding, utf8_to_int_type};
use teseladb_sqlplan::common::types::logical_string;
use teseladb_sqlplan::common::utils::take_function_args;
use teseladb_sqlplan::common::{Result, ScalarValue};
use teseladb_sqlplan::expr::{
    Coercion, ColumnarValue, Documentation, EncodingPreservation, ScalarFunctionArgs,
    ScalarUDFImpl, Signature, TypeSignatureClass, Volatility,
};

/// The SQL function `bit_length`.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct BitLengthFunc {
    signature: Signature,
}

impl BitLengthFunc {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(
                crate::doc::section("String Functions"),
                "Returns the bit length of a string.".to_string(),
                "bit_length(str)".to_string(),
            )
            .with_sql_example(
                r#"```sql
> select bit_length('tessellate');
+--------------------------------+
| bit_length(Utf8("tessellate")) |
+--------------------------------+
| 80                             |
+--------------------------------+
```"#,
            )
            .with_standard_argument("str", Some("String"))
            .with_related_udf("length")
            .with_related_udf("octet_length")
            .build()
        })
    }
}

impl Default for BitLengthFunc {
    fn default() -> Self {
        Self::new()
    }
}

impl BitLengthFunc {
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

impl ScalarUDFImpl for BitLengthFunc {
    fn name(&self) -> &str {
        "bit_length"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, arg_types: &[DataType]) -> Result<DataType> {
        transform_leaf_type_preserving_encoding(&arg_types[0], &|data_type| {
            utf8_to_int_type(data_type, "bit_length")
        })
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let [array] = take_function_args(self.name(), &args.args)?;

        match array {
            ColumnarValue::Array(v) => Ok(ColumnarValue::Array(bit_length(v.as_ref())?)),
            ColumnarValue::Scalar(v) => Ok(ColumnarValue::Scalar(bit_length_scalar(v))),
        }
    }

    fn documentation(&self) -> Option<&Documentation> {
        self.doc()
    }
}

fn bit_length_scalar(value: &ScalarValue) -> ScalarValue {
    match value {
        ScalarValue::Utf8(v) => ScalarValue::Int32(v.as_ref().map(|x| (x.len() * 8) as i32)),
        ScalarValue::LargeUtf8(v) => ScalarValue::Int64(v.as_ref().map(|x| (x.len() * 8) as i64)),
        ScalarValue::Utf8View(v) => ScalarValue::Int32(v.as_ref().map(|x| (x.len() * 8) as i32)),
        ScalarValue::Dictionary(key_type, value) => {
            ScalarValue::Dictionary(key_type.clone(), Box::new(bit_length_scalar(value)))
        }
        _ => unreachable!("bit length"),
    }
}
