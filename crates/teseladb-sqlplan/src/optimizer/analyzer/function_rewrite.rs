// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! [`ApplyFunctionRewrites`] to replace `Expr`s with function calls (e.g `||` to array_concat`)

use super::AnalyzerRule;
use crate::common::config::ConfigOptions;
use crate::common::tree_node::{Transformed, TreeNode};
use crate::common::{DFSchema, Result};

use crate::expr::LogicalPlan;
use crate::expr::expr_rewriter::FunctionRewrite;
use crate::expr::utils::merge_schema;
use crate::optimizer::utils::{NamePreserver, merge_into_schema};
use std::rc::Rc;

/// Analyzer rule that invokes [`FunctionRewrite`]s on expressions
#[derive(Default, Debug)]
pub struct ApplyFunctionRewrites {
    /// Expr --> Function writes to apply
    function_rewrites: Vec<Rc<dyn FunctionRewrite>>,
}

impl ApplyFunctionRewrites {
    /// A new instance.
    pub fn new(function_rewrites: Vec<Rc<dyn FunctionRewrite>>) -> Self {
        Self { function_rewrites }
    }

    /// Rewrite a single plan, and all its expressions using the provided rewriters
    fn rewrite_plan(
        &self,
        plan: LogicalPlan,
        options: &ConfigOptions,
    ) -> Result<Transformed<LogicalPlan>> {
        // get schema representing all available input fields. This is used for data type
        // resolution only, so order does not matter here
        let mut schema = merge_schema(&plan.inputs());

        if let LogicalPlan::TableScan(ts) = &plan {
            let source_schema =
                DFSchema::try_from_qualified_schema(ts.table_name.clone(), &ts.source.schema())?;
            schema.merge(&source_schema);
        }

        // MERGE expressions reference the target table, which is not one of
        // `plan.inputs()`. Use the operation's visible qualifier when adding
        // its target schema.
        if let Some(merge_schema) = merge_into_schema(&plan)? {
            schema = merge_schema;
        }

        let name_preserver = NamePreserver::new(&plan);

        plan.map_expressions(|expr| {
            let original_name = name_preserver.save(&expr);

            // recursively transform the expression, applying the rewrites at each step
            let transformed_expr = expr.transform_up(|expr| {
                let mut result = Transformed::no(expr);
                for rewriter in self.function_rewrites.iter() {
                    result =
                        result.transform_data(|expr| rewriter.rewrite(expr, &schema, options))?;
                }
                Ok(result)
            })?;

            Ok(transformed_expr.update_data(|expr| original_name.restore(expr)))
        })
    }
}

impl AnalyzerRule for ApplyFunctionRewrites {
    fn name(&self) -> &str {
        "apply_function_rewrites"
    }

    fn analyze(&self, plan: LogicalPlan, options: &ConfigOptions) -> Result<LogicalPlan> {
        plan.transform_up_with_subqueries(|plan| self.rewrite_plan(plan, options))
            .map(|res| res.data)
    }
}
