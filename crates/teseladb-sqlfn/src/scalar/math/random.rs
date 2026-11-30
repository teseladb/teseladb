// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

use std::rc::Rc;

use crate::env::Generator;
use teseladb_columns::array::Float64Array;
use teseladb_columns::datatypes::DataType;
use teseladb_columns::datatypes::DataType::Float64;

use teseladb_sqlplan::assert_or_internal_err;
use teseladb_sqlplan::common::Result;
use teseladb_sqlplan::expr::{ColumnarValue, ScalarFunctionArgs};
use teseladb_sqlplan::expr::{Documentation, ScalarUDFImpl, Signature, Volatility};

/// The SQL function `random`.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct RandomFunc {
    signature: Signature,
    aliases: Vec<String>,
    generator: Generator,
}

impl RandomFunc {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(
                crate::doc::section("Math Functions"),
                r#"Returns a random float value in the range [0, 1).
The random seed is unique to each row."#
                    .to_string(),
                "random()".to_string(),
            )
            .with_sql_example(
                r#"```sql
> SELECT random();
+------------------+
| random()         |
+------------------+
| 0.7389238902938  |
+------------------+
```"#,
            )
            .build()
        })
    }
}

impl Default for RandomFunc {
    fn default() -> Self {
        RandomFunc::new()
    }
}

impl RandomFunc {
    /// `random()` drawing from the seed zero; a statement registers its own with [`RandomFunc::with_generator`].
    pub fn new() -> Self {
        Self::with_generator(Generator::new(0))
    }

    /// `random()` drawing from `generator`, which the statement makes from its seed (025 FR-040).
    pub fn with_generator(generator: Generator) -> Self {
        Self {
            signature: Signature::nullary(Volatility::Volatile),
            aliases: vec![String::from("rand")],
            generator,
        }
    }
}

impl ScalarUDFImpl for RandomFunc {
    fn name(&self) -> &str {
        "random"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, _arg_types: &[DataType]) -> Result<DataType> {
        Ok(Float64)
    }

    fn aliases(&self) -> &[String] {
        &self.aliases
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        assert_or_internal_err!(
            args.args.is_empty(),
            "{} function does not accept arguments",
            self.name()
        );
        let values: Vec<f64> = (0..args.number_rows).map(|_| self.generator.next_f64()).collect();
        let array = Float64Array::from(values);

        Ok(ColumnarValue::Array(Rc::new(array)))
    }

    fn documentation(&self) -> Option<&Documentation> {
        self.doc()
    }
}
