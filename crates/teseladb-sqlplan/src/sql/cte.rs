// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

use crate::sql::planner::{ContextProvider, PlannerContext, SqlToRel};

use crate::common::Result;
use crate::common::error::{_not_impl_err as not_impl_err, _plan_err as plan_err};
use crate::expr::LogicalPlan;
use crate::sql::height::check_plan_height;
use teseladb_sqlparse::ast::{Query, With};

impl<S: ContextProvider> SqlToRel<'_, S> {
    pub(super) fn plan_with_clause(
        &self,
        with: With,
        planner_context: &mut PlannerContext,
    ) -> Result<()> {
        // The node does not run recursive CTEs (FR-022).
        if with.recursive {
            return not_impl_err!("Recursive CTEs are not supported");
        }
        // Process CTEs from top to bottom
        for cte in with.cte_tables {
            // A `WITH` block can't use the same name more than once
            let cte_name = self.ident_normalizer.normalize(cte.alias.name.clone());
            if planner_context.contains_cte(&cte_name) {
                return plan_err!("WITH query name {cte_name:?} specified more than once");
            }

            // Create a logical plan for the CTE
            let cte_plan = self.non_recursive_cte(*cte.query, planner_context)?;

            // Each `WITH` block can change the column names in the last projection
            // (e.g. "WITH table(t1, t2) AS SELECT 1, 2").
            let final_plan = self.apply_table_alias(cte_plan, cte.alias)?;
            // A CTE that names the one before it stacks its plan over that one's: the text nests nothing
            // and the plan grows (FR-009).
            check_plan_height(&final_plan)?;
            // Export the CTE to the outer query
            planner_context.insert_cte(cte_name, final_plan);
        }
        Ok(())
    }

    fn non_recursive_cte(
        &self,
        cte_query: Query,
        planner_context: &mut PlannerContext,
    ) -> Result<LogicalPlan> {
        self.query_to_plan(cte_query, planner_context)
    }
}
