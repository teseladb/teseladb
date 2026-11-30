// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

use std::rc::Rc;
use std::str::FromStr;

use crate::sql::height::check_plan_height;
use crate::sql::planner::{ContextProvider, PlannerContext, SqlToRel};
use crate::sql::utils::normalize_ident;

use crate::common::error::{_not_impl_err as not_impl_err, _plan_err as plan_err};
use crate::common::format::ExplainStatementOptions;
use crate::common::{Result, ToDFSchema};
use crate::expr::logical_plan::information_schema::ColumnsDetail;
use crate::expr::{
    Analyze, Explain, ExplainFormat, LogicalPlan, LogicalPlanBuilder, PlanType, SetVariable,
    Statement as PlanStatement, ToStringifiedPlan,
};
use teseladb_sqlparse::ast::{
    AnalyzeFormatKind, Expr as SQLExpr, Ident, ObjectName, Set, ShowStatementFilter,
    ShowStatementIn, ShowStatementOptions, Statement, UnaryOperator,
};

/// The name of the option that holds the time zone of a session.
const TIME_ZONE_OPTION: &str = "teseladb.execution.time_zone";

fn ident_to_string(ident: &Ident) -> String {
    normalize_ident(ident.to_owned())
}

fn object_name_to_string(object_name: &ObjectName) -> String {
    object_name
        .0
        .iter()
        .map(|object_name_part| {
            object_name_part
                .as_ident()
                // TODO: It might be better to return an error
                // than to silently use a default value.
                .map_or_else(String::new, ident_to_string)
        })
        .collect::<Vec<String>>()
        .join(".")
}

impl<S: ContextProvider> SqlToRel<'_, S> {
    /// Generate a logical plan from an SQL statement
    pub fn sql_statement_to_plan(&self, statement: Statement) -> Result<LogicalPlan> {
        self.sql_statement_to_plan_with_context(statement, &mut PlannerContext::new())
    }

    /// Generate a logical plan from an SQL statement
    pub fn sql_statement_to_plan_with_context(
        &self,
        statement: Statement,
        planner_context: &mut PlannerContext,
    ) -> Result<LogicalPlan> {
        let plan = self.sql_statement_to_plan_with_context_impl(statement, planner_context)?;
        // The walks of the plan are recursive: its height is bounded before the first one (FR-009).
        check_plan_height(&plan)?;
        check_plan(&plan)?;
        Ok(plan)
    }

    fn sql_statement_to_plan_with_context_impl(
        &self,
        statement: Statement,
        planner_context: &mut PlannerContext,
    ) -> Result<LogicalPlan> {
        match statement {
            Statement::Explain { verbose, statement, analyze, format, options, .. } => {
                // The original reads EXPLAIN with its own grammar: the option list `(ANALYZE, LEVEL dev, ...)`
                // and `FORMAT <name>` with the name alone. The node's analyser gives both here.
                let options = match options {
                    Some(raw) => ExplainStatementOptions::from_utility_options(&raw)?,
                    None => {
                        let format = format
                            .map(|format| match format {
                                AnalyzeFormatKind::Keyword(name)
                                | AnalyzeFormatKind::Assignment(name) => {
                                    ExplainFormat::from_str(&name.to_string())
                                }
                            })
                            .transpose()?;
                        ExplainStatementOptions {
                            analyze,
                            verbose,
                            format,
                            analyze_level: None,
                            analyze_categories: None,
                            show_statistics: None,
                        }
                    }
                };
                self.explain_to_plan(options, *statement)
            }
            Statement::Query(query) => self.query_to_plan(*query, planner_context),
            Statement::ShowVariable { variable } => self.show_variable_to_plan(&variable),
            Statement::Set(statement) => self.set_statement_to_plan(statement),
            Statement::ShowTables { extended, full, terse, history, external, show_options } => {
                // We only support the basic "SHOW TABLES"
                if extended {
                    return not_impl_err!("SHOW TABLES EXTENDED not supported")?;
                }
                if full {
                    return not_impl_err!("SHOW FULL TABLES not supported")?;
                }
                if terse {
                    return not_impl_err!("SHOW TERSE TABLES not supported")?;
                }
                if history {
                    return not_impl_err!("SHOW TABLES HISTORY not supported")?;
                }
                if external {
                    return not_impl_err!("SHOW EXTERNAL TABLES not supported")?;
                }
                let ShowStatementOptions {
                    show_in,
                    starts_with,
                    limit,
                    limit_from,
                    filter_position,
                } = show_options;
                if show_in.is_some() {
                    return not_impl_err!("SHOW TABLES IN not supported")?;
                }
                if starts_with.is_some() {
                    return not_impl_err!("SHOW TABLES LIKE not supported")?;
                }
                if limit.is_some() {
                    return not_impl_err!("SHOW TABLES LIMIT not supported")?;
                }
                if limit_from.is_some() {
                    return not_impl_err!("SHOW TABLES LIMIT FROM not supported")?;
                }
                if filter_position.is_some() {
                    return not_impl_err!("SHOW TABLES FILTER not supported")?;
                }
                self.show_tables_to_plan()
            }

            Statement::ShowColumns { extended, full, show_options } => {
                let ShowStatementOptions {
                    show_in,
                    starts_with,
                    limit,
                    limit_from,
                    filter_position,
                } = show_options;
                if starts_with.is_some() {
                    return not_impl_err!("SHOW COLUMNS LIKE not supported")?;
                }
                if limit.is_some() {
                    return not_impl_err!("SHOW COLUMNS LIMIT not supported")?;
                }
                if limit_from.is_some() {
                    return not_impl_err!("SHOW COLUMNS LIMIT FROM not supported")?;
                }
                if filter_position.is_some() {
                    return not_impl_err!("SHOW COLUMNS with WHERE or LIKE is not supported")?;
                }
                let Some(ShowStatementIn {
                    // Specifies if the syntax was `SHOW COLUMNS IN` or `SHOW COLUMNS FROM` which is
                    // not different
                    clause: _,
                    parent_type,
                    parent_name,
                }) = show_in
                else {
                    return plan_err!("SHOW COLUMNS requires a table name");
                };

                if let Some(parent_type) = parent_type {
                    return not_impl_err!("SHOW COLUMNS IN {parent_type} not supported");
                }
                let Some(table_name) = parent_name else {
                    return plan_err!("SHOW COLUMNS requires a table name");
                };

                self.show_columns_to_plan(extended, full, table_name)
            }

            Statement::ShowFunctions { filter, .. } => self.show_functions_to_plan(filter),
            // What these do is the connection's: they are answered where the session is, without a plan
            // (FR-022, contracts/bi-wire.md).
            Statement::StartTransaction { .. }
            | Statement::Commit { .. }
            | Statement::Rollback { .. }
            | Statement::Discard { .. }
            | Statement::Deallocate { .. }
            | Statement::Reset(_) => {
                plan_err!("{statement} is answered by the session and has no plan")
            }
        }
    }

    /// Generate a plan for EXPLAIN ... that will print out a plan
    fn explain_to_plan(
        &self,
        opts: ExplainStatementOptions,
        statement: Statement,
    ) -> Result<LogicalPlan> {
        let plan = self.sql_statement_to_plan(statement)?;
        if matches!(plan, LogicalPlan::Explain(_)) {
            return plan_err!("Nested EXPLAINs are not supported");
        }

        let plan = Rc::new(plan);
        let schema = LogicalPlan::explain_schema();
        let schema = schema.to_dfschema_ref()?;

        let ExplainStatementOptions {
            analyze,
            verbose,
            format,
            analyze_level,
            analyze_categories,
            show_statistics,
        } = opts;

        // Mutual exclusivity checks
        if verbose && format.is_some() {
            return plan_err!("EXPLAIN VERBOSE with FORMAT is not supported");
        }
        if !analyze {
            if analyze_level.is_some() {
                return plan_err!("EXPLAIN option LEVEL requires ANALYZE");
            }
            if analyze_categories.is_some() {
                return plan_err!("EXPLAIN option METRICS requires ANALYZE");
            }
        }
        if analyze && show_statistics.is_some() {
            return plan_err!("EXPLAIN option COSTS cannot be combined with ANALYZE");
        }

        // Resolve the requested output format.
        //
        // Verbose mode only supports indent format, and for EXPLAIN ANALYZE
        // only `Indent` and `NestedJSON` are supported today — `Tree` and
        // `Graphviz` require additional work to render with live metrics.
        let options = self.context_provider.options();
        let format = if verbose {
            ExplainFormat::Indent
        } else if let Some(format) = format {
            format
        } else if analyze {
            ExplainFormat::Indent
        } else {
            options.explain.format.clone()
        };

        if analyze {
            match &format {
                ExplainFormat::Indent => {}
                ExplainFormat::NestedJSON => {
                    // The pgjson renderer does not emit statistics yet, so
                    // reject the combination rather than silently ignoring it.
                    if options.explain.show_statistics {
                        return plan_err!(
                            "EXPLAIN ANALYZE with FORMAT pgjson does not support show_statistics"
                        );
                    }
                }
                ExplainFormat::Tree | ExplainFormat::Graphviz => {
                    return plan_err!("EXPLAIN ANALYZE with FORMAT {format} is not supported");
                }
            }
            Ok(LogicalPlan::Analyze(Analyze {
                verbose,
                format,
                input: plan,
                schema,
                analyze_level,
                analyze_categories,
            }))
        } else {
            let stringified_plans = vec![plan.to_stringified(PlanType::InitialLogicalPlan)];

            Ok(LogicalPlan::Explain(Explain {
                verbose,
                explain_format: format,
                plan,
                stringified_plans,
                schema,
                logical_optimization_succeeded: false,
                show_statistics,
            }))
        }
    }

    fn show_variable_to_plan(&self, variable: &[Ident]) -> Result<LogicalPlan> {
        let verbose = variable.last().map(|s| ident_to_string(s) == "verbose").unwrap_or(false);
        let mut variable_vec = variable.to_vec();

        if verbose {
            variable_vec = variable_vec.split_at(variable_vec.len() - 1).0.to_vec();
        }

        let variable = object_name_to_string(&ObjectName::from(variable_vec));
        let name = if variable == "all" {
            None
        } else {
            // No need to validate if the variable exists here; that is handled at execution time.
            Some(variable)
        };

        LogicalPlanBuilder::show_variables(name, verbose)?.build()
    }

    fn set_statement_to_plan(&self, statement: Set) -> Result<LogicalPlan> {
        match statement {
            Set::SingleAssignment { scope, hivevar, variable, values } => {
                if scope.is_some() {
                    return not_impl_err!("SET with scope modifiers is not supported");
                }

                if hivevar {
                    return not_impl_err!("SET HIVEVAR is not supported");
                }

                let variable = object_name_to_string(&variable);
                let mut variable_lower = variable.to_lowercase();

                if variable_lower == "timezone" || variable_lower == "time.zone" {
                    variable_lower = TIME_ZONE_OPTION.to_string();
                }

                if values.len() != 1 {
                    return plan_err!("SET only supports single value assignment");
                }

                let value_string = match &values[0] {
                    SQLExpr::Identifier(i) => ident_to_string(i),
                    SQLExpr::Value(v) => match crate::sql::utils::value_to_string(&v.value) {
                        None => {
                            return plan_err!("Unsupported value {:?}", v.value);
                        }
                        Some(s) => s,
                    },
                    SQLExpr::UnaryOp { op, expr } => match op {
                        UnaryOperator::Plus => format!("+{expr}"),
                        UnaryOperator::Minus => format!("-{expr}"),
                        _ => return plan_err!("Unsupported unary op {:?}", op),
                    },
                    _ => return plan_err!("Unsupported expr {:?}", values[0]),
                };

                Ok(LogicalPlan::Statement(PlanStatement::SetVariable(SetVariable {
                    variable: variable_lower,
                    value: value_string,
                })))
            }
            Set::SetTimeZone { local: false, value } => {
                let value = match &value {
                    SQLExpr::Value(v) => crate::sql::utils::value_to_string(&v.value),
                    SQLExpr::Identifier(i) => Some(ident_to_string(i)),
                    _ => None,
                };
                let Some(value) = value else {
                    return plan_err!("Unsupported time zone {value:?}");
                };
                Ok(LogicalPlan::Statement(PlanStatement::SetVariable(SetVariable {
                    variable: TIME_ZONE_OPTION.to_string(),
                    value,
                })))
            }
            other => not_impl_err!("SET variant not implemented yet: {other:?}"),
        }
    }

    /// Generate a logical plan from a "SHOW TABLES" query
    fn show_tables_to_plan(&self) -> Result<LogicalPlan> {
        LogicalPlanBuilder::show_tables()?.build()
    }

    fn show_columns_to_plan(
        &self,
        extended: bool,
        full: bool,
        sql_table_name: ObjectName,
    ) -> Result<LogicalPlan> {
        let table_ref = self.object_name_to_table_reference(sql_table_name)?;
        // Do a table lookup to verify the table exists
        let _ = self.context_provider.get_table_source(table_ref.clone())?;

        // Treat both FULL and EXTENDED as the same
        let detail = if full || extended { ColumnsDetail::Full } else { ColumnsDetail::Basic };

        LogicalPlanBuilder::show_columns(table_ref, detail)?.build()
    }

    /// `SHOW FUNCTIONS [LIKE <pattern>]`.
    fn show_functions_to_plan(&self, filter: Option<ShowStatementFilter>) -> Result<LogicalPlan> {
        let filter = match filter {
            Some(ShowStatementFilter::Like(like)) => Some(like),
            Some(_) => return plan_err!("Unsupported SHOW FUNCTIONS filter"),
            None => None,
        };

        LogicalPlanBuilder::show_functions(filter)?.build()
    }
}

fn check_plan(plan: &LogicalPlan) -> Result<()> {
    use crate::common::error::_plan_err as plan_err;
    use crate::common::tree_node::{TreeNode, TreeNodeRecursion};
    plan.apply(|node| {
        for field in node.schema().fields() {
            if field.name().starts_with("__common_expr") {
                return plan_err!(
                    "{} is a reserved column name, please use another name",
                    field.name()
                );
            }
        }
        Ok(TreeNodeRecursion::Continue)
    })
    .map(|_| ())
}
