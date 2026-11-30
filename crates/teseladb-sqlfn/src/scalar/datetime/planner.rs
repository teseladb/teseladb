// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! SQL planning extensions like [`DatetimeFunctionPlanner`]
use teseladb_sqlplan::expr::Expr;
use teseladb_sqlplan::expr::expr::ScalarFunction;
use teseladb_sqlplan::expr::planner::{ExprPlanner, PlannerResult};

/// Datetime function planner.
#[derive(Default, Debug)]
pub struct DatetimeFunctionPlanner;

impl ExprPlanner for DatetimeFunctionPlanner {
    fn plan_extract(
        &self,
        args: Vec<Expr>,
    ) -> teseladb_sqlplan::common::Result<PlannerResult<Vec<Expr>>> {
        Ok(PlannerResult::Planned(Expr::ScalarFunction(ScalarFunction::new_udf(
            crate::scalar::datetime::date_part(),
            args,
        ))))
    }

    /// `<expr> AT TIME ZONE 'tz'` is `timezone('tz', <expr>)`.
    fn plan_at_time_zone(
        &self,
        args: Vec<Expr>,
    ) -> teseladb_sqlplan::common::Result<PlannerResult<Vec<Expr>>> {
        Ok(PlannerResult::Planned(Expr::ScalarFunction(ScalarFunction::new_udf(
            crate::scalar::datetime::timezone(),
            args,
        ))))
    }
}
