// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! Defines physical expressions that can evaluated at runtime during query execution

use teseladb_columns::datatypes::Field;
use teseladb_columns::datatypes::{DataType, FieldRef};
use teseladb_sqlplan::common::Result;
use teseladb_sqlplan::expr::DistinctHandling;
use teseladb_sqlplan::expr::function::AccumulatorArgs;
use teseladb_sqlplan::expr::function::StateFieldsArgs;
use teseladb_sqlplan::expr::utils::format_state_name;
use teseladb_sqlplan::expr::{Accumulator, AggregateUDFImpl, Documentation, Signature, Volatility};
use teseladb_sqlplan::not_impl_err;

make_udaf_expr_and_func!(
    Grouping,
    grouping,
    expression,
    "Returns 1 if the data is aggregated across the specified column or 0 for not aggregated in the result set.",
    grouping_udaf
);

/// The SQL function `grouping`.
#[derive(PartialEq, Eq, Hash, Debug)]
pub struct Grouping {
    signature: Signature,
}

impl Grouping {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(crate::doc::section("General Functions"), "Returns 1 if the data is aggregated across the specified column, or 0 if it is not aggregated in the result set.".to_string(), "grouping(expression)".to_string())
                .with_sql_example(r#"```sql
> SELECT column_name, GROUPING(column_name) AS group_column
  FROM table_name
  GROUP BY GROUPING SETS ((column_name), ());
+-------------+--------------+
| column_name | group_column |
+-------------+--------------+
| value1      | 0            |
| value2      | 0            |
| NULL        | 1            |
+-------------+--------------+
```"#)
                .with_argument("expression", "Expression to evaluate whether data is aggregated across the specified column. Can be a constant, column, or function.")
                .build()
        })
    }
}

impl Default for Grouping {
    fn default() -> Self {
        Self::new()
    }
}

impl Grouping {
    /// Create a new GROUPING aggregate function.
    pub fn new() -> Self {
        Self { signature: Signature::variadic_any(Volatility::Immutable) }
    }
}

impl AggregateUDFImpl for Grouping {
    fn name(&self) -> &str {
        "grouping"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, _arg_types: &[DataType]) -> Result<DataType> {
        Ok(DataType::Int32)
    }

    fn state_fields(&self, args: StateFieldsArgs) -> Result<Vec<FieldRef>> {
        Ok(vec![Field::new(format_state_name(args.name, "grouping"), DataType::Int32, true).into()])
    }

    fn accumulator(&self, _acc_args: AccumulatorArgs) -> Result<Box<dyn Accumulator>> {
        not_impl_err!("physical plan is not yet implemented for GROUPING aggregate function")
    }

    fn documentation(&self) -> Option<&Documentation> {
        self.doc()
    }

    fn distinct_handling(&self) -> DistinctHandling {
        // The result depends only on which grouping set a row belongs to, not
        // on how many rows share a value, so duplicates cannot change it.
        // `ResolveGroupingFunction` replaces the call before the optimizer
        // runs, so this tag is not reachable from SQL and the accumulator
        // above is never built.
        DistinctHandling::Insensitive
    }
}
