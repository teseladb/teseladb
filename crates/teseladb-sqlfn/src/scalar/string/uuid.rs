// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

use std::rc::Rc;

use crate::env::Generator;
use teseladb_columns::datatypes::DataType;
use teseladb_columns::datatypes::DataType::Utf8;

use crate::scalar::strings::GenericStringArrayBuilder;
use teseladb_sqlplan::assert_or_internal_err;
use teseladb_sqlplan::common::Result;
use teseladb_sqlplan::expr::{ColumnarValue, Documentation, Volatility};
use teseladb_sqlplan::expr::{ScalarFunctionArgs, ScalarUDFImpl, Signature};

/// The SQL function `uuid`.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct UuidFunc {
    signature: Signature,
    generator: Generator,
}

impl UuidFunc {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(crate::doc::section("String Functions"), "Returns [`UUID v4`](https://en.wikipedia.org/wiki/Universally_unique_identifier#Version_4_%28random%29) string value which is unique per row.".to_string(), "uuid()".to_string())
                .with_sql_example(r#"```sql
> select uuid();
+--------------------------------------+
| uuid()                               |
+--------------------------------------+
| 6ec17ef8-1934-41cc-8d59-d0c8f9eea1f0 |
+--------------------------------------+
```"#)
                .build()
        })
    }
}

impl Default for UuidFunc {
    fn default() -> Self {
        Self::new()
    }
}

impl UuidFunc {
    /// `uuid()` drawing from the seed zero; a statement registers its own with [`UuidFunc::with_generator`].
    pub fn new() -> Self {
        Self::with_generator(Generator::new(0))
    }

    /// `uuid()` drawing from `generator`, which the statement makes from its seed (025 FR-040).
    pub fn with_generator(generator: Generator) -> Self {
        Self { signature: Signature::nullary(Volatility::Volatile), generator }
    }
}

/// The 128 bits of `value` as the lowercase hexadecimal text of a UUID, `8-4-4-4-12`, written into `buffer`.
fn hyphenated(value: u128, buffer: &mut [u8; 36]) -> &str {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut at = 0;
    for (index, byte) in value.to_be_bytes().iter().enumerate() {
        if matches!(index, 4 | 6 | 8 | 10) {
            buffer[at] = b'-';
            at += 1;
        }
        buffer[at] = DIGITS[usize::from(byte >> 4)];
        buffer[at + 1] = DIGITS[usize::from(byte & 0x0F)];
        at += 2;
    }
    std::str::from_utf8(buffer).expect("hexadecimal digits are text")
}

impl ScalarUDFImpl for UuidFunc {
    fn name(&self) -> &str {
        "uuid"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, _arg_types: &[DataType]) -> Result<DataType> {
        Ok(Utf8)
    }

    /// Prints random (v4) uuid values per row
    /// uuid() = 'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11'
    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        assert_or_internal_err!(
            args.args.is_empty(),
            "{} function does not accept arguments",
            self.name()
        );

        let mut builder = GenericStringArrayBuilder::<i32>::with_capacity(
            args.number_rows,
            args.number_rows * 36,
        );

        let mut buffer = [0u8; 36];
        for _ in 0..args.number_rows {
            // A version 4 value: the version and variant bits set, the rest random.
            let x = self.generator.next_u128() & 0xFFFFFFFFFFFF4FFFBFFFFFFFFFFFFFFF
                | 0x40008000000000000000;
            builder.append_value(hyphenated(x, &mut buffer));
        }

        Ok(ColumnarValue::Array(Rc::new(builder.finish(None)?)))
    }

    fn documentation(&self) -> Option<&Documentation> {
        self.doc()
    }
}
