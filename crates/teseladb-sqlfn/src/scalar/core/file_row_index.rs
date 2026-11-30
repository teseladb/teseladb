// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! Implementation of the `file_row_index` scalar function.

use teseladb_columns::datatypes::DataType;
use teseladb_sqlplan::common::Result;
use teseladb_sqlplan::common::utils::take_function_args;
use teseladb_sqlplan::doc::Documentation;
use teseladb_sqlplan::exec_err;
use teseladb_sqlplan::expr::{
    ColumnarValue, ExpressionPlacement, ScalarFunctionArgs, ScalarUDFImpl, Signature, Volatility,
};

/// Scalar UDF implementation for `file_row_index()`.
///
/// File sources that can expose per-file row indexes rewrite this placeholder
/// function into a source-provided physical expression. Direct evaluation
/// returns an error because there is no file context outside a scan.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct FileRowIndexFunc {
    signature: Signature,
}

impl FileRowIndexFunc {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(
                crate::doc::section("Other Functions"),
                r#"Returns the zero-based row offset within the source file
that produced the current row.

The value is scoped to one file, so rows from different files in the same scan
can have the same row index. This function is intended to be rewritten at
file-scan time. If the input file is not known (for example, if this function
is evaluated outside a file scan, or was not pushed down into one), direct
evaluation returns an error.
"#
                .to_string(),
                "file_row_index()".to_string(),
            )
            .with_sql_example(
                r#"```sql
> COPY (SELECT * from values (100), (200), (300)) to '/tmp/foo.parquet';

> select *, input_file_name(), file_row_index() from '/tmp/foo.parquet';
+---------+-------------------+------------------+
| column1 | input_file_name() | file_row_index() |
+---------+-------------------+------------------+
| 100     | tmp/foo.parquet   | 0                |
| 200     | tmp/foo.parquet   | 1                |
| 300     | tmp/foo.parquet   | 2                |
+---------+-------------------+------------------+
```"#,
            )
            .build()
        })
    }
}

impl Default for FileRowIndexFunc {
    fn default() -> Self {
        Self::new()
    }
}

impl FileRowIndexFunc {
    /// Makes it with its signature.
    pub fn new() -> Self {
        Self { signature: Signature::nullary(Volatility::Volatile) }
    }
}

impl ScalarUDFImpl for FileRowIndexFunc {
    fn name(&self) -> &str {
        "file_row_index"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, args: &[DataType]) -> Result<DataType> {
        let [] = take_function_args(self.name(), args)?;
        Ok(DataType::Int64)
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let [] = take_function_args(self.name(), args.args)?;
        exec_err!("file_row_index() is source dependent and cannot be evaluated directly")
    }

    fn placement(&self, _args: &[ExpressionPlacement]) -> ExpressionPlacement {
        ExpressionPlacement::MoveTowardsLeafNodes
    }

    fn documentation(&self) -> Option<&Documentation> {
        self.doc()
    }
}
