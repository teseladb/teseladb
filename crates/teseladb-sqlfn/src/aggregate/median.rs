// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

use std::fmt::Debug;

use teseladb_columns::datatypes::DataType;

use teseladb_columns::datatypes::FieldRef;

use crate::aggregate::percentile_cont::{
    PercentileCont, create_percentile_accumulator, create_percentile_groups_accumulator,
};
use crate::aggregate::utils::{PercentileParam, PercentileParamState};
use teseladb_sqlplan::common::Result;
use teseladb_sqlplan::common::types::logical_float64;
use teseladb_sqlplan::expr::GroupsAccumulator;
use teseladb_sqlplan::expr::function::StateFieldsArgs;
use teseladb_sqlplan::expr::utils::AggregateOrderSensitivity;
use teseladb_sqlplan::expr::{
    Accumulator, AggregateUDFImpl, Coercion, Documentation, Signature, TypeSignature,
    TypeSignatureClass, Volatility, function::AccumulatorArgs,
};

make_udaf_expr_and_func!(
    Median,
    median,
    expression,
    "Computes the median of a set of numbers",
    median_udaf
);

/// MEDIAN aggregate expression. If using the non-distinct variation, then this uses a
/// lot of memory because all values need to be stored in memory before a result can be
/// computed. If an approximation is sufficient then APPROX_MEDIAN provides a much more
/// efficient solution.
///
/// If using the distinct variation, the memory usage will be similarly high if the
/// cardinality is high as it stores all distinct values in memory before computing the
/// result, but if cardinality is low then memory usage will also be lower.
#[derive(PartialEq, Eq, Hash, Debug)]
pub struct Median {
    signature: Signature,
    percentile_cont: PercentileCont,
}

impl Median {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(
                crate::doc::section("General Functions"),
                "Returns the median value in the specified column.".to_string(),
                "median(expression)".to_string(),
            )
            .with_sql_example(
                r#"```sql
> SELECT median(column_name) FROM table_name;
+----------------------+
| median(column_name)  |
+----------------------+
| 45.5                 |
+----------------------+
```"#,
            )
            .with_standard_argument("expression", Some("The"))
            .build()
        })
    }
}

impl Default for Median {
    fn default() -> Self {
        Self::new()
    }
}

impl Median {
    /// Makes it with its signature.
    pub fn new() -> Self {
        Self {
            // Integer inputs are coerced to Float64 so the average of the two middle values is not
            // truncated. Float and Decimal inputs preserve their type.
            signature: Signature::one_of(
                vec![
                    TypeSignature::Coercible(vec![Coercion::new_exact(
                        TypeSignatureClass::Decimal,
                    )]),
                    TypeSignature::Coercible(vec![Coercion::new_exact(TypeSignatureClass::Float)]),
                    TypeSignature::Coercible(vec![Coercion::new_implicit_native(
                        logical_float64(),
                        vec![TypeSignatureClass::Integer],
                    )]),
                ],
                Volatility::Immutable,
            ),
            percentile_cont: PercentileCont::new(),
        }
    }
}

impl AggregateUDFImpl for Median {
    fn name(&self) -> &str {
        "median"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, arg_types: &[DataType]) -> Result<DataType> {
        self.percentile_cont.return_type(arg_types)
    }

    fn state_fields(&self, args: StateFieldsArgs) -> Result<Vec<FieldRef>> {
        self.percentile_cont.state_fields(args)
    }

    fn accumulator(&self, args: AccumulatorArgs) -> Result<Box<dyn Accumulator>> {
        create_percentile_accumulator(
            self.name(),
            PercentileParam {
                aggregate_fn_name: "MEDIAN".to_string(),
                state: PercentileParamState::Resolved(0.5),
                is_desc: false,
            },
            args.expr_fields[0].data_type(),
            args.is_distinct,
        )
    }

    fn groups_accumulator_supported(&self, args: AccumulatorArgs) -> bool {
        self.percentile_cont.groups_accumulator_supported(args)
    }

    fn create_groups_accumulator(
        &self,
        args: AccumulatorArgs,
    ) -> Result<Box<dyn GroupsAccumulator>> {
        create_percentile_groups_accumulator(
            self.name(),
            PercentileParam {
                aggregate_fn_name: "MEDIAN".to_string(),
                state: PercentileParamState::Resolved(0.5),
                is_desc: false,
            },
            args.expr_fields[0].data_type(),
        )
    }

    fn order_sensitivity(&self) -> AggregateOrderSensitivity {
        AggregateOrderSensitivity::Insensitive
    }

    fn documentation(&self) -> Option<&Documentation> {
        self.doc()
    }
}
