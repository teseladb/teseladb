// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

use teseladb_columns::datatypes::DataType;
use teseladb_sqlplan::common::{Result, ScalarValue, utils::take_function_args};
use teseladb_sqlplan::expr::{ColumnarValue, Documentation, ScalarFunctionArgs};
use teseladb_sqlplan::expr::{ScalarUDFImpl, Signature, Volatility};

/// The SQL function `arrow_typeof`.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct ArrowTypeOfFunc {
    signature: Signature,
}

impl ArrowTypeOfFunc {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(crate::doc::section("Other Functions"), "Returns the name of the underlying [Arrow data type](https://docs.rs/arrow/latest/arrow/datatypes/enum.DataType.html) of the expression.".to_string(), "arrow_typeof(expression)".to_string())
                .with_sql_example(r#"```sql
> select arrow_typeof('foo'), arrow_typeof(1);
+---------------------------+------------------------+
| arrow_typeof(Utf8("foo")) | arrow_typeof(Int64(1)) |
+---------------------------+------------------------+
| Utf8                      | Int64                  |
+---------------------------+------------------------+
```
"#)
                .with_argument("expression", "Expression to evaluate. The expression can be a constant, column, or function, and any combination of operators.")
                .build()
        })
    }
}

impl Default for ArrowTypeOfFunc {
    fn default() -> Self {
        Self::new()
    }
}

impl ArrowTypeOfFunc {
    /// Makes it with its signature.
    pub fn new() -> Self {
        Self { signature: Signature::any(1, Volatility::Immutable) }
    }
}

impl ScalarUDFImpl for ArrowTypeOfFunc {
    fn name(&self) -> &str {
        "arrow_typeof"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, _arg_types: &[DataType]) -> Result<DataType> {
        Ok(DataType::Utf8)
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let [arg] = take_function_args(self.name(), args.args)?;
        let input_data_type = arg.data_type();
        Ok(ColumnarValue::Scalar(ScalarValue::from(format!("{input_data_type}"))))
    }

    fn documentation(&self) -> Option<&Documentation> {
        self.doc()
    }
}
