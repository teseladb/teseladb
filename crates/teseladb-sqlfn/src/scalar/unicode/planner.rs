// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! SQL planning extensions like [`UnicodeFunctionPlanner`]

use teseladb_sqlplan::expr::Expr;
use teseladb_sqlplan::expr::expr::ScalarFunction;
use teseladb_sqlplan::expr::planner::{ExprPlanner, PlannerResult};

/// Unicode function planner.
#[derive(Default, Debug)]
pub struct UnicodeFunctionPlanner;

impl ExprPlanner for UnicodeFunctionPlanner {
    fn plan_position(
        &self,
        args: Vec<Expr>,
    ) -> teseladb_sqlplan::common::Result<PlannerResult<Vec<Expr>>> {
        Ok(PlannerResult::Planned(Expr::ScalarFunction(ScalarFunction::new_udf(
            crate::scalar::unicode::strpos(),
            args,
        ))))
    }

    fn plan_substring(
        &self,
        args: Vec<Expr>,
    ) -> teseladb_sqlplan::common::Result<PlannerResult<Vec<Expr>>> {
        Ok(PlannerResult::Planned(Expr::ScalarFunction(ScalarFunction::new_udf(
            crate::scalar::unicode::substr(),
            args,
        ))))
    }
}
