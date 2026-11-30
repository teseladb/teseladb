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

struct SHA224Doc;

impl SHA224Doc {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(
                crate::doc::section("Hashing Functions"),
                "Computes the SHA-224 hash of a binary string.".to_string(),
                "sha224(expression)".to_string(),
            )
            .with_sql_example(
                r#"```sql
> select sha224('foo');
+----------------------------------------------------------+
| sha224(Utf8("foo"))                                      |
+----------------------------------------------------------+
| 0808f64e60d58979fcb676c96ec938270dea42445aeefcd3a4e6f8db |
+----------------------------------------------------------+
```"#,
            )
            .with_standard_argument("expression", Some("String"))
            .build()
        })
    }
}

struct SHA256Doc;

impl SHA256Doc {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(
                crate::doc::section("Hashing Functions"),
                "Computes the SHA-256 hash of a binary string.".to_string(),
                "sha256(expression)".to_string(),
            )
            .with_sql_example(
                r#"```sql
> select sha256('foo');
+------------------------------------------------------------------+
| sha256(Utf8("foo"))                                              |
+------------------------------------------------------------------+
| 2c26b46b68ffc68ff99b453c1d30413413422d706483bfa0f98a5e886266e7ae |
+------------------------------------------------------------------+
```"#,
            )
            .with_standard_argument("expression", Some("String"))
            .build()
        })
    }
}

struct SHA384Doc;

impl SHA384Doc {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(
                crate::doc::section("Hashing Functions"),
                "Computes the SHA-384 hash of a binary string.".to_string(),
                "sha384(expression)".to_string(),
            )
            .with_sql_example(
                r#"```sql
> select sha384('foo');
+--------------------------------------------------------------------------------------------------+
| sha384(Utf8("foo"))                                                                              |
+--------------------------------------------------------------------------------------------------+
| 98c11ffdfdd540676b1a137cb1a22b2a70350c9a44171d6b1180c6be5cbb2ee3f79d532c8a1dd9ef2e8e08e752a3babb |
+--------------------------------------------------------------------------------------------------+
```"#,
            )
            .with_standard_argument("expression", Some("String"))
            .build()
        })
    }
}

struct SHA512Doc;

impl SHA512Doc {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(crate::doc::section("Hashing Functions"), "Computes the SHA-512 hash of a binary string.".to_string(), "sha512(expression)".to_string())
                .with_sql_example(r#"```sql
> select sha512('foo');
+----------------------------------------------------------------------------------------------------------------------------------+
| sha512(Utf8("foo"))                                                                                                              |
+----------------------------------------------------------------------------------------------------------------------------------+
| f7fbba6e0636f890e56fbbf3283e524c6fa3204ae298382d624741d0dc6638326e282c41be5e4254d8820772c5518a2c5a8c0c7f7eda19594a7eb539453e1ed7 |
+----------------------------------------------------------------------------------------------------------------------------------+
```"#)
                .with_standard_argument("expression", Some("String"))
                .build()
        })
    }
}

/// Shafunc.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct SHAFunc {
    signature: Signature,
    name: &'static str,
    algorithm: DigestAlgorithm,
}

impl SHAFunc {
    /// Sha224.
    pub fn sha224() -> Self {
        Self::new("sha224", DigestAlgorithm::Sha224)
    }

    /// Sha256.
    pub fn sha256() -> Self {
        Self::new("sha256", DigestAlgorithm::Sha256)
    }

    /// Sha384.
    pub fn sha384() -> Self {
        Self::new("sha384", DigestAlgorithm::Sha384)
    }

    /// Sha512.
    pub fn sha512() -> Self {
        Self::new("sha512", DigestAlgorithm::Sha512)
    }

    fn new(name: &'static str, algorithm: DigestAlgorithm) -> Self {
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
            name,
            algorithm,
        }
    }
}

impl ScalarUDFImpl for SHAFunc {
    fn name(&self) -> &str {
        self.name
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, _arg_types: &[DataType]) -> Result<DataType> {
        Ok(DataType::Binary)
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let [data] = take_function_args(self.name(), args.args)?;
        digest_process(&data, self.algorithm)
    }

    fn documentation(&self) -> Option<&Documentation> {
        match self.algorithm {
            DigestAlgorithm::Sha224 => SHA224Doc {}.doc(),
            DigestAlgorithm::Sha256 => SHA256Doc {}.doc(),
            DigestAlgorithm::Sha384 => SHA384Doc {}.doc(),
            DigestAlgorithm::Sha512 => SHA512Doc {}.doc(),
            DigestAlgorithm::Md5
            | DigestAlgorithm::Blake2s
            | DigestAlgorithm::Blake2b
            | DigestAlgorithm::Blake3 => unreachable!(),
        }
    }
}
