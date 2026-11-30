// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

use crate::scalar::crypto::basic::{DigestAlgorithm, digest_process};

use teseladb_columns::datatypes::DataType;
use teseladb_sqlplan::common::{
    Result,
    types::{logical_binary, logical_string},
    utils::take_function_args,
};
use teseladb_sqlplan::expr::{
    ColumnarValue, Documentation, ScalarFunctionArgs, ScalarUDFImpl, Signature, TypeSignature,
    Volatility,
};
use teseladb_sqlplan::expr_common::signature::{Coercion, TypeSignatureClass};
use teseladb_sqlplan::{exec_err, not_impl_err};

/// The SQL function `digest`.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct DigestFunc {
    signature: Signature,
}

impl DigestFunc {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(
                crate::doc::section("Hashing Functions"),
                "Computes the binary hash of an expression using the specified algorithm."
                    .to_string(),
                "digest(expression, algorithm)".to_string(),
            )
            .with_sql_example(
                r#"```sql
> select digest('foo', 'sha256');
+------------------------------------------------------------------+
| digest(Utf8("foo"),Utf8("sha256"))                               |
+------------------------------------------------------------------+
| 2c26b46b68ffc68ff99b453c1d30413413422d706483bfa0f98a5e886266e7ae |
+------------------------------------------------------------------+
```"#,
            )
            .with_standard_argument("expression", Some("String"))
            .with_argument(
                "algorithm",
                "String expression specifying algorithm to use. Must be one of:
    - md5
    - sha224
    - sha256
    - sha384
    - sha512
    - blake2s
    - blake2b
    - blake3",
            )
            .build()
        })
    }
}

impl Default for DigestFunc {
    fn default() -> Self {
        Self::new()
    }
}

impl DigestFunc {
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
                        Coercion::new_exact(TypeSignatureClass::Native(logical_binary())),
                        Coercion::new_exact(TypeSignatureClass::Native(logical_string())),
                    ]),
                ],
                Volatility::Immutable,
            ),
        }
    }
}

impl ScalarUDFImpl for DigestFunc {
    fn name(&self) -> &str {
        "digest"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, _arg_types: &[DataType]) -> Result<DataType> {
        Ok(DataType::Binary)
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let [data, digest_algorithm] = take_function_args(self.name(), &args.args)?;
        digest(data, digest_algorithm)
    }

    fn documentation(&self) -> Option<&Documentation> {
        self.doc()
    }
}

/// Compute binary hash of the given `data` (String or Binary array), according
/// to the specified `digest_algorithm`. See [`DigestAlgorithm`] for supported
/// algorithms.
fn digest(data: &ColumnarValue, digest_algorithm: &ColumnarValue) -> Result<ColumnarValue> {
    let digest_algorithm = match digest_algorithm {
        ColumnarValue::Scalar(scalar) => match scalar.try_as_str() {
            Some(Some(method)) => method.parse::<DigestAlgorithm>(),
            _ => exec_err!("Unsupported data type {scalar:?} for function digest"),
        },
        ColumnarValue::Array(_) => {
            not_impl_err!("Digest using dynamically decided method is not yet supported")
        }
    }?;
    digest_process(data, digest_algorithm)
}
