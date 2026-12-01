// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

/// The accumulators by groups the functions share, and the adapter of the accumulators of one group.
pub mod groups_accumulator {
    /// The state of the groups that saw no value.
    pub mod accumulate {
        pub use teseladb_sqlfn::aggregate::common::aggregate::groups_accumulator::accumulate::NullState;
    }
    pub use teseladb_sqlfn::aggregate::common::aggregate::groups_accumulator::{
        GroupsAccumulatorAdapter, accumulate::NullState,
    };
}
/// Whether a statistic is of a population or of a sample.
pub mod stats {
    pub use teseladb_sqlfn::aggregate::common::stats::StatsType;
}
/// Utilities the aggregates share.
pub mod utils {
    pub use teseladb_sqlfn::aggregate::common::utils::{
        DecimalAverager, Hashable, get_accum_scalar_values_as_arrays, get_sort_options,
        ordering_fields,
    };
}

use std::fmt::Debug;
use std::rc::Rc;

use crate::physical_expr::physical_expr::create_physical_sort_exprs;
use crate::physical_expr::planner::{create_physical_expr, create_physical_exprs};

use teseladb_columns::datatypes::{DataType, FieldRef, Schema, SchemaRef};
use teseladb_sqlplan::common::metadata::FieldMetadata;
use teseladb_sqlplan::common::{DFSchema, Result, ScalarValue};
use teseladb_sqlplan::expr::execution_props::ExecutionProps;
use teseladb_sqlplan::expr::expr::{
    AggregateFunction, AggregateFunctionParams, NullTreatment, physical_name,
};
use teseladb_sqlplan::expr::physical_planning_context::PhysicalPlanningContext;
use teseladb_sqlplan::expr::{AggregateUDF, Expr, ReversedUDAF};
use teseladb_sqlplan::expr_common::accumulator::Accumulator;
use teseladb_sqlplan::expr_common::groups_accumulator::GroupsAccumulator;
use teseladb_sqlplan::expr_common::type_coercion::aggregates::check_arg_count;
use teseladb_sqlplan::function_args::aggregate::accumulator::{AccumulatorArgs, StateFieldsArgs};
use teseladb_sqlplan::physical_common::physical_expr::PhysicalExpr;
use teseladb_sqlplan::physical_common::sort_expr::{LexOrdering, PhysicalSortExpr};
use teseladb_sqlplan::{assert_or_internal_err, internal_err, not_impl_err};

#[derive(Debug, Clone)]
struct AggregateHumanDisplay {
    expression: String,
    alias: Option<String>,
}

impl AggregateHumanDisplay {
    fn try_new(
        expression: Option<String>,
        alias: Option<String>,
        name: &str,
    ) -> Result<Option<Self>> {
        let alias = alias.filter(|alias| !alias.is_empty());
        let Some(expression) = expression else {
            if alias.is_some() {
                return internal_err!(
                    "AggregateExprBuilder::human_display must be provided when human_display_alias is set"
                );
            }
            return Ok(None);
        };

        if expression.is_empty() {
            if alias.is_some() {
                return internal_err!(
                    "AggregateExprBuilder::human_display must be non-empty when human_display_alias is set"
                );
            }
            return Ok(None);
        }

        if let Some(alias) = alias.as_deref()
            && alias != name
        {
            return internal_err!(
                "aggregate human_display_alias must match aggregate name `{name}`: {alias}"
            );
        }

        Ok(Some(Self { expression, alias }))
    }

    fn expression(&self) -> &str {
        &self.expression
    }

    fn alias(&self) -> Option<&str> {
        self.alias.as_deref()
    }
}

/// Builder for physical [`AggregateFunctionExpr`]
///
/// `AggregateFunctionExpr` contains the information necessary to call
/// an aggregate expression.
#[derive(Debug, Clone)]
pub struct AggregateExprBuilder {
    fun: Rc<AggregateUDF>,
    /// Physical expressions of the aggregate function
    args: Vec<Rc<dyn PhysicalExpr>>,
    alias: Option<String>,
    output_metadata: Option<FieldMetadata>,
    /// A human readable name
    human_display: Option<String>,
    /// Optional visible output alias for `human_display`.
    human_display_alias: Option<String>,
    /// Arrow Schema for the aggregate function
    schema: SchemaRef,
    /// The physical order by expressions
    order_bys: Vec<PhysicalSortExpr>,
    /// Whether to ignore null values
    ignore_nulls: bool,
    /// Whether is distinct aggregate function
    is_distinct: bool,
    /// Whether the expression is reversed
    is_reversed: bool,
}

impl AggregateExprBuilder {
    /// A builder of an aggregate over its function and its arguments.
    pub fn new(fun: Rc<AggregateUDF>, args: Vec<Rc<dyn PhysicalExpr>>) -> Self {
        Self {
            fun,
            args,
            alias: None,
            output_metadata: None,
            human_display: None,
            human_display_alias: None,
            schema: Rc::new(Schema::empty()),
            order_bys: vec![],
            ignore_nulls: false,
            is_distinct: false,
            is_reversed: false,
        }
    }

    /// Constructs an `AggregateFunctionExpr` from the builder
    ///
    /// Note that an [`Self::alias`] must be provided before calling this method.
    ///
    /// # Example: Create an [`AggregateUDF`]
    ///
    /// In the following example, [`AggregateFunctionExpr`] will be built using [`AggregateExprBuilder`]
    /// which provides a build function. Full example could be accessed from the source file.
    ///
    /// ```
    /// # use std::any::Any;
    /// # use std::rc::Rc;
    /// # use teseladb_columns::datatypes::{DataType, FieldRef};
    /// # use teseladb_sqlplan::common::{Result, ScalarValue};
    /// # use teseladb_sqlplan::expr::{col, ColumnarValue, Documentation, Signature, Volatility, Expr};
    /// # use teseladb_sqlplan::expr::{AggregateUDFImpl, AggregateUDF, Accumulator, function::{AccumulatorArgs, StateFieldsArgs}};
    /// # use teseladb_columns::datatypes::Field;
    /// #
    /// # #[derive(Debug, Clone, PartialEq, Eq, Hash)]
    /// # struct FirstValueUdf {
    /// #     signature: Signature,
    /// # }
    /// #
    /// # impl FirstValueUdf {
    /// #     fn new() -> Self {
    /// #         Self {
    /// #             signature: Signature::any(1, Volatility::Immutable),
    /// #         }
    /// #     }
    /// # }
    /// #
    /// # impl AggregateUDFImpl for FirstValueUdf {
    /// #     fn name(&self) -> &str {
    /// #         unimplemented!()
    /// #     }
    /// #
    /// #     fn signature(&self) -> &Signature {
    /// #         unimplemented!()
    /// #     }
    /// #
    /// #     fn return_type(&self, args: &[DataType]) -> Result<DataType> {
    /// #         unimplemented!()
    /// #     }
    /// #
    /// #     fn accumulator(&self, acc_args: AccumulatorArgs) -> Result<Box<dyn Accumulator>> {
    /// #         unimplemented!()
    /// #         }
    /// #
    /// #     fn state_fields(&self, args: StateFieldsArgs) -> Result<Vec<FieldRef>> {
    /// #         unimplemented!()
    /// #     }
    /// #
    /// #     fn documentation(&self) -> Option<&Documentation> {
    /// #         unimplemented!()
    /// #     }
    /// # }
    /// #
    /// # let first_value = AggregateUDF::from(FirstValueUdf::new());
    /// # let expr = first_value.call(vec![col("a")]);
    /// #
    /// # use teseladb_sqlexec::physical_expr::expressions::Column;
    /// # use teseladb_sqlplan::physical_common::physical_expr::PhysicalExpr;
    /// # use teseladb_sqlexec::physical_expr::aggregate::AggregateExprBuilder;
    /// # use teseladb_sqlexec::physical_expr::expressions::PhysicalSortExpr;
    /// # use teseladb_sqlexec::physical_expr::PhysicalSortRequirement;
    /// #
    /// fn build_aggregate_expr() -> Result<()> {
    ///     let args = vec![Rc::new(Column::new("a", 0)) as Rc<dyn PhysicalExpr>];
    ///     let order_by = vec![PhysicalSortExpr {
    ///         expr: Rc::new(Column::new("x", 1)) as Rc<dyn PhysicalExpr>,
    ///         options: Default::default(),
    ///     }];
    ///
    ///     let first_value = AggregateUDF::from(FirstValueUdf::new());
    ///
    ///     let aggregate_expr = AggregateExprBuilder::new(
    ///         Rc::new(first_value),
    ///         args
    ///     )
    ///     .order_by(order_by)
    ///     .alias("first_a_by_x")
    ///     .ignore_nulls()
    ///     .build()?;
    ///
    ///     Ok(())
    /// }
    /// ```
    ///
    /// This creates a physical expression equivalent to SQL:
    /// `first_value(a ORDER BY x) IGNORE NULLS AS first_a_by_x`
    pub fn build(self) -> Result<AggregateFunctionExpr> {
        let Self {
            fun,
            args,
            alias,
            output_metadata,
            human_display,
            human_display_alias,
            schema,
            order_bys,
            ignore_nulls,
            is_distinct,
            is_reversed,
        } = self;
        assert_or_internal_err!(!args.is_empty(), "args should not be empty");

        // An order-insensitive aggregate ignores its ORDER BY, so drop it here.
        // Otherwise drop sort keys that repeat an earlier one: a repeated key can
        // never break a tie the earlier one left (`ORDER BY b ASC, b DESC` orders
        // like `ORDER BY b ASC`), and accumulators build their ordering with
        // `LexOrdering`, which drops such repeats. Everything derived from
        // `order_bys` below, such as the ordering fields in the aggregate's
        // state, then matches the sort keys the accumulators compare.
        let order_bys = if fun.order_sensitivity().is_insensitive() {
            vec![]
        } else {
            LexOrdering::new(order_bys).map(Vec::from).unwrap_or_default()
        };

        let ordering_types =
            order_bys.iter().map(|e| e.expr.data_type(&schema)).collect::<Result<Vec<_>>>()?;

        let ordering_fields = utils::ordering_fields(&order_bys, &ordering_types);

        let input_exprs_fields =
            args.iter().map(|arg| arg.return_field(&schema)).collect::<Result<Vec<_>>>()?;

        check_arg_count(fun.name(), &input_exprs_fields, &fun.signature().type_signature)?;

        let mut return_field = fun.return_field(&input_exprs_fields)?;
        if let Some(output_metadata) = output_metadata {
            return_field = output_metadata.add_to_field_ref(return_field);
        }
        let Some(name) = alias else {
            return internal_err!(
                "AggregateExprBuilder::alias must be provided prior to calling build"
            );
        };

        let human_display =
            AggregateHumanDisplay::try_new(human_display, human_display_alias, &name)?;

        let arg_fields =
            args.iter().map(|e| e.return_field(schema.as_ref())).collect::<Result<Vec<_>>>()?;

        Ok(AggregateFunctionExpr {
            fun: Rc::unwrap_or_clone(fun),
            args,
            arg_fields,
            return_field,
            name,
            human_display,
            schema: Rc::unwrap_or_clone(schema),
            order_bys,
            ignore_nulls,
            ordering_fields,
            is_distinct,
            input_fields: input_exprs_fields,
            is_reversed,
        })
    }

    /// The name of the aggregate in its output.
    pub fn alias(mut self, alias: impl Into<String>) -> Self {
        self.alias = Some(alias.into());
        self
    }

    fn output_metadata(mut self, metadata: Option<FieldMetadata>) -> Self {
        self.output_metadata = metadata;
        self
    }

    /// The name of the aggregate as it is shown to a person.
    pub fn human_display(mut self, name: impl Into<String>) -> Self {
        let name = name.into();
        self.human_display = (!name.is_empty()).then_some(name);
        if self.human_display.is_none() {
            self.human_display_alias = None;
        }
        self
    }

    /// # Public Only for Internal Use:
    ///
    /// This is not a public API and is for internal use only; see [API policy] for details.
    #[doc(hidden)]
    pub fn human_display_alias(mut self, alias: impl Into<String>) -> Self {
        let alias = alias.into();
        self.human_display_alias = (!alias.is_empty()).then_some(alias);
        self
    }

    /// The schema of the input of the aggregate.
    pub fn schema(mut self, schema: SchemaRef) -> Self {
        self.schema = schema;
        self
    }

    /// The order the aggregate takes its input in.
    pub fn order_by(mut self, order_bys: Vec<PhysicalSortExpr>) -> Self {
        self.order_bys = order_bys;
        self
    }

    /// The aggregate takes its input in the reverse of its order.
    pub fn reversed(mut self) -> Self {
        self.is_reversed = true;
        self
    }

    /// Whether the aggregate takes its input in the reverse of its order.
    pub fn with_reversed(mut self, is_reversed: bool) -> Self {
        self.is_reversed = is_reversed;
        self
    }

    /// The aggregate counts each distinct value once.
    pub fn distinct(mut self) -> Self {
        self.is_distinct = true;
        self
    }

    /// Whether the aggregate counts each distinct value once.
    pub fn with_distinct(mut self, is_distinct: bool) -> Self {
        self.is_distinct = is_distinct;
        self
    }

    /// The aggregate skips the nulls of its input.
    pub fn ignore_nulls(mut self) -> Self {
        self.ignore_nulls = true;
        self
    }

    /// Whether the aggregate skips the nulls of its input.
    pub fn with_ignore_nulls(mut self, ignore_nulls: bool) -> Self {
        self.ignore_nulls = ignore_nulls;
        self
    }
}

#[derive(Debug, Clone)]
struct LoweredAggregateHumanDisplay {
    expression: String,
    alias: Option<String>,
}

/// Result of lowering a logical aggregate expression into physical aggregate
/// planning pieces.
#[derive(Debug, Clone)]
pub struct LoweredAggregate {
    /// Physical aggregate expression that can be used by an aggregate execution
    /// plan.
    pub aggregate: Rc<AggregateFunctionExpr>,
    /// Optional physical filter expression for `FILTER (WHERE ...)`.
    pub filter: Option<Rc<dyn PhysicalExpr>>,
    /// Physical ordering expressions from aggregate `ORDER BY`.
    pub order_bys: Vec<PhysicalSortExpr>,
}

/// Builder for converting a logical aggregate [`Expr`] into physical aggregate
/// planning pieces.
///
/// This builder handles the logical-to-physical work needed for aggregate
/// planning: unwrapping aggregate aliases, choosing the output name, preserving
/// user-facing display text, lowering aggregate arguments, lowering the optional
/// filter, and lowering aggregate `ORDER BY` expressions.
pub struct LoweredAggregateBuilder<'a> {
    expr: &'a Expr,
    name: Option<String>,
    human_display: Option<LoweredAggregateHumanDisplay>,
    output_metadata: Option<FieldMetadata>,
    preserve_alias_metadata: bool,
    logical_input_schema: &'a DFSchema,
    physical_input_schema: &'a Schema,
    execution_props: &'a ExecutionProps,
    planning_ctx: &'a PhysicalPlanningContext,
}

impl<'a> LoweredAggregateBuilder<'a> {
    /// Create a builder for lowering `expr`.
    ///
    /// `logical_input_schema` is used to resolve logical expressions such as
    /// columns, while `physical_input_schema` is the input schema used by the
    /// physical aggregate expression. `planning_ctx` is used when creating
    /// physical expressions that reference uncorrelated scalar subqueries.
    /// Callers creating physical aggregates outside of physical planning should
    /// pass `&PhysicalPlanningContext::default()`, in which case converting a
    /// scalar-subquery expression returns a planning error.
    pub fn new(
        expr: &'a Expr,
        logical_input_schema: &'a DFSchema,
        physical_input_schema: &'a Schema,
        execution_props: &'a ExecutionProps,
        planning_ctx: &'a PhysicalPlanningContext,
    ) -> Self {
        Self {
            expr,
            name: None,
            human_display: None,
            output_metadata: None,
            preserve_alias_metadata: true,
            logical_input_schema,
            physical_input_schema,
            execution_props,
            planning_ctx,
        }
    }

    /// Override the output column name for the aggregate.
    ///
    /// If this is not set, the builder uses the alias from `expr` when present,
    /// or derives the physical name from the aggregate expression.
    pub fn with_name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// Override the human-readable display text for the aggregate.
    ///
    /// This is useful when a caller has already computed the exact display text
    /// it wants to preserve. When this override is used, aliases with metadata
    /// are still unwrapped for planning, but alias metadata is not copied to the
    /// aggregate output field.
    pub fn with_human_display(mut self, human_display: impl Into<String>) -> Self {
        self.human_display =
            Some(LoweredAggregateHumanDisplay { expression: human_display.into(), alias: None });
        self.preserve_alias_metadata = false;
        self
    }

    /// Lower the logical aggregate expression into physical aggregate pieces.
    pub fn build(self) -> Result<LoweredAggregate> {
        let Self {
            expr,
            name,
            human_display,
            output_metadata,
            preserve_alias_metadata,
            logical_input_schema,
            physical_input_schema,
            execution_props,
            planning_ctx,
        } = self;

        let (name, human_display, output_metadata, expr) = lower_aggregate_display(
            expr,
            name,
            human_display,
            output_metadata,
            preserve_alias_metadata,
        );

        let Expr::AggregateFunction(AggregateFunction {
            func,
            params: AggregateFunctionParams { args, distinct, filter, order_by, null_treatment },
        }) = &expr
        else {
            return internal_err!("Invalid aggregate expression '{expr:?}'");
        };

        let name = if let Some(name) = name { name } else { physical_name(&expr)? };

        let physical_args =
            create_physical_exprs(args, logical_input_schema, execution_props, planning_ctx)?;
        let filter = filter
            .as_ref()
            .map(|filter| {
                create_physical_expr(filter, logical_input_schema, execution_props, planning_ctx)
            })
            .transpose()?;
        let order_bys = create_physical_sort_exprs(
            order_by,
            logical_input_schema,
            execution_props,
            planning_ctx,
        )?;
        let ignore_nulls =
            null_treatment.unwrap_or(NullTreatment::RespectNulls) == NullTreatment::IgnoreNulls;

        let mut builder = AggregateExprBuilder::new(func.to_owned(), physical_args)
            .order_by(order_bys.clone())
            .schema(Rc::new(physical_input_schema.to_owned()))
            .alias(name)
            .output_metadata(output_metadata)
            .with_ignore_nulls(ignore_nulls)
            .with_distinct(*distinct);

        if let Some(human_display) = human_display {
            builder = builder.human_display(human_display.expression);
            if let Some(alias) = human_display.alias {
                builder = builder.human_display_alias(alias);
            }
        }

        Ok(LoweredAggregate { aggregate: Rc::new(builder.build()?), filter, order_bys })
    }
}

fn lower_aggregate_display(
    expr: &Expr,
    name: Option<String>,
    human_display: Option<LoweredAggregateHumanDisplay>,
    output_metadata: Option<FieldMetadata>,
    preserve_alias_metadata: bool,
) -> (Option<String>, Option<LoweredAggregateHumanDisplay>, Option<FieldMetadata>, Expr) {
    let mut expr = expr.clone();
    let mut alias_name = None;
    let mut alias_metadata = None;
    while let Expr::Alias(alias) = expr {
        if alias_name.is_none() {
            alias_name = Some(alias.name);
            alias_metadata = alias.metadata;
        }
        expr = *alias.expr;
    }

    let output_metadata =
        if preserve_alias_metadata { output_metadata.or(alias_metadata) } else { output_metadata };

    if human_display.is_some() {
        return (name.or(alias_name), human_display, output_metadata, expr);
    }

    match &expr {
        Expr::AggregateFunction(_) => {
            if let Some(alias_name) = alias_name {
                let name = name.unwrap_or(alias_name);
                let expression = expr.human_display().to_string();
                let human_display = if expression.is_empty() || expression == name {
                    LoweredAggregateHumanDisplay { expression: name.clone(), alias: None }
                } else {
                    LoweredAggregateHumanDisplay { expression, alias: Some(name.clone()) }
                };

                return (Some(name), Some(human_display), output_metadata, expr);
            }

            let name = name.unwrap_or_else(|| expr.schema_name().to_string());
            let human_display = LoweredAggregateHumanDisplay {
                expression: expr.human_display().to_string(),
                alias: None,
            };

            (Some(name), Some(human_display), output_metadata, expr)
        }
        _ => (name.or(alias_name), None, output_metadata, expr),
    }
}

/// Physical aggregate expression of a UDAF.
///
/// Instances are constructed via [`AggregateExprBuilder`].
#[derive(Debug, Clone)]
pub struct AggregateFunctionExpr {
    fun: AggregateUDF,
    args: Vec<Rc<dyn PhysicalExpr>>,
    /// Fields corresponding to args (same order & length)
    arg_fields: Vec<FieldRef>,
    /// Output / return field of this aggregate
    return_field: FieldRef,
    /// Output column name that this expression creates
    name: String,
    /// Simplified name for `tree` explain.
    human_display: Option<AggregateHumanDisplay>,
    schema: Schema,
    // The physical order by expressions
    order_bys: Vec<PhysicalSortExpr>,
    // Whether to ignore null values
    ignore_nulls: bool,
    // fields used for order sensitive aggregation functions
    ordering_fields: Vec<FieldRef>,
    is_distinct: bool,
    is_reversed: bool,
    input_fields: Vec<FieldRef>,
}

impl AggregateFunctionExpr {
    /// Return the `AggregateUDF` used by this `AggregateFunctionExpr`
    pub fn fun(&self) -> &AggregateUDF {
        &self.fun
    }

    /// expressions that are passed to the Accumulator.
    /// Single-column aggregations such as `sum` return a single value, others (e.g. `cov`) return many.
    pub fn expressions(&self) -> Vec<Rc<dyn PhysicalExpr>> {
        self.args.clone()
    }

    /// Human readable name such as `"MIN(c2)"`.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Simplified name for `tree` explain.
    pub fn human_display(&self) -> Option<&str> {
        self.human_display.as_ref().map(AggregateHumanDisplay::expression)
    }

    /// # Public Only for Internal Use:
    ///
    /// This is not a public API and is for internal use only; see [API policy] for details.
    #[doc(hidden)]
    pub fn human_display_alias(&self) -> Option<&str> {
        self.human_display.as_ref().and_then(AggregateHumanDisplay::alias)
    }

    fn return_field_metadata(&self) -> Option<FieldMetadata> {
        let metadata = FieldMetadata::from(self.return_field.as_ref());
        (!metadata.is_empty()).then_some(metadata)
    }

    /// Return if the aggregation is distinct
    pub fn is_distinct(&self) -> bool {
        self.is_distinct
    }

    /// Return if the aggregation ignores nulls
    pub fn ignore_nulls(&self) -> bool {
        self.ignore_nulls
    }

    /// Return if the aggregation is reversed
    pub fn is_reversed(&self) -> bool {
        self.is_reversed
    }

    /// the field of the final result of this aggregation.
    pub fn field(&self) -> FieldRef {
        self.return_field.as_ref().clone().with_name(&self.name).into()
    }

    /// the accumulator used to accumulate values from the expressions.
    /// the accumulator expects the same number of arguments as `expressions` and must
    /// return states with the same description as `state_fields`
    pub fn create_accumulator(&self) -> Result<Box<dyn Accumulator>> {
        let acc_args = AccumulatorArgs {
            return_field: Rc::clone(&self.return_field),
            schema: &self.schema,
            expr_fields: &self.arg_fields,
            ignore_nulls: self.ignore_nulls,
            order_bys: self.order_bys.as_ref(),
            is_distinct: self.is_distinct,
            name: &self.name,
            is_reversed: self.is_reversed,
            exprs: &self.args,
        };

        self.fun.accumulator(acc_args)
    }

    /// the field of the final result of this aggregation.
    pub fn state_fields(&self) -> Result<Vec<FieldRef>> {
        let args = StateFieldsArgs {
            name: &self.name,
            input_fields: &self.input_fields,
            return_field: Rc::clone(&self.return_field),
            ordering_fields: &self.ordering_fields,
            is_distinct: self.is_distinct,
        };

        self.fun.state_fields(args)
    }

    /// Returns the ORDER BY expressions for the aggregate function.
    pub fn order_bys(&self) -> &[PhysicalSortExpr] {
        &self.order_bys
    }

    /// Creates accumulator implementation that supports retract
    pub fn create_sliding_accumulator(&self) -> Result<Box<dyn Accumulator>> {
        let args = AccumulatorArgs {
            return_field: Rc::clone(&self.return_field),
            schema: &self.schema,
            expr_fields: &self.arg_fields,
            ignore_nulls: self.ignore_nulls,
            order_bys: self.order_bys.as_ref(),
            is_distinct: self.is_distinct,
            name: &self.name,
            is_reversed: self.is_reversed,
            exprs: &self.args,
        };

        let accumulator = self.fun.create_sliding_accumulator(args)?;

        // Accumulators that have window frame startings different than `UNBOUNDED PRECEDING`, such
        // as `1 PRECEDING`, need to implement retract_batch method in order to run correctly
        // currently.
        //
        // If this `retract_batches` is not present, there is no way
        // to calculate result correctly. For example, the query
        //
        // ```sql
        // SELECT
        //  SUM(a) OVER(ORDER BY a ROWS BETWEEN 1 PRECEDING AND 1 FOLLOWING) AS sum_a
        // FROM
        //  t
        // ```
        //
        // 1. First sum value will be the sum of rows between `[0, 1)`,
        //
        // 2. Second sum value will be the sum of rows between `[0, 2)`
        //
        // 3. Third sum value will be the sum of rows between `[1, 3)`, etc.
        //
        // Since the accumulator keeps the running sum:
        //
        // 1. First sum we add to the state sum value between `[0, 1)`
        //
        // 2. Second sum we add to the state sum value between `[1, 2)`
        // (`[0, 1)` is already in the state sum, hence running sum will
        // cover `[0, 2)` range)
        //
        // 3. Third sum we add to the state sum value between `[2, 3)`
        // (`[0, 2)` is already in the state sum).  Also we need to
        // retract values between `[0, 1)` by this way we can obtain sum
        // between [1, 3) which is indeed the appropriate range.
        //
        // When we use `UNBOUNDED PRECEDING` in the query starting
        // index will always be 0 for the desired range, and hence the
        // `retract_batch` method will not be called. In this case
        // having retract_batch is not a requirement.
        //
        // This approach is a bit different than window function
        // approach. In window function (when they use a window frame)
        // they get all the desired range during evaluation.
        if !accumulator.supports_retract_batch() {
            return not_impl_err!(
                "Aggregate can not be used as a sliding accumulator because \
                     `retract_batch` is not implemented: {}",
                self.name
            );
        }
        Ok(accumulator)
    }

    /// If the aggregate expression has a specialized
    /// [`GroupsAccumulator`] implementation. If this returns true,
    /// `[Self::create_groups_accumulator`] will be called.
    pub fn groups_accumulator_supported(&self) -> bool {
        let args = AccumulatorArgs {
            return_field: Rc::clone(&self.return_field),
            schema: &self.schema,
            expr_fields: &self.arg_fields,
            ignore_nulls: self.ignore_nulls,
            order_bys: self.order_bys.as_ref(),
            is_distinct: self.is_distinct,
            name: &self.name,
            is_reversed: self.is_reversed,
            exprs: &self.args,
        };
        self.fun.groups_accumulator_supported(args)
    }

    /// Return a specialized [`GroupsAccumulator`] that manages state
    /// for all groups.
    ///
    /// For maximum performance, a [`GroupsAccumulator`] should be
    /// implemented in addition to [`Accumulator`].
    pub fn create_groups_accumulator(&self) -> Result<Box<dyn GroupsAccumulator>> {
        let args = AccumulatorArgs {
            return_field: Rc::clone(&self.return_field),
            schema: &self.schema,
            expr_fields: &self.arg_fields,
            ignore_nulls: self.ignore_nulls,
            order_bys: self.order_bys.as_ref(),
            is_distinct: self.is_distinct,
            name: &self.name,
            is_reversed: self.is_reversed,
            exprs: &self.args,
        };
        self.fun.create_groups_accumulator(args)
    }

    /// An expression that calculates the aggregate in reverse, with the output
    /// `name` carried over unchanged; `None` when the function cannot be
    /// reversed. Typically the "reverse" expression is itself (e.g. SUM, COUNT).
    ///
    /// Window operators derive their output schema from the window expression's
    /// field, which for aggregate-backed window expressions is this expression's
    /// `name`. If reversal renamed it, the rebuilt window operator would expose a
    /// differently named column while parent plan nodes still reference the old
    /// one. Only the lowered expression in `human_display` is rewritten.
    pub(crate) fn reverse_expr_preserving_name(&self) -> Option<AggregateFunctionExpr> {
        match self.fun.reverse_udf() {
            ReversedUDAF::NotSupported => None,
            ReversedUDAF::Identical => Some(self.clone()),
            ReversedUDAF::Reversed(reverse_udf) => {
                let name = self.name().to_string();
                let mut human_display = self.human_display.clone();
                // If the function is changed, we need to reverse order_by clause as well
                // i.e. First(a order by b asc null first) -> Last(a order by b desc null last)
                if let Some(human_display) = human_display.as_mut() {
                    if self.fun().name() != reverse_udf.name() {
                        replace_order_by_clause(&mut human_display.expression);
                    }
                    replace_fn_name_clause(
                        &mut human_display.expression,
                        self.fun.name(),
                        reverse_udf.name(),
                    );
                }

                let mut builder = AggregateExprBuilder::new(reverse_udf, self.args.to_vec())
                    .order_by(self.order_bys.iter().map(|e| e.reverse()).collect())
                    .schema(Rc::new(self.schema.clone()))
                    .alias(name)
                    .output_metadata(self.return_field_metadata())
                    .with_ignore_nulls(self.ignore_nulls)
                    .with_distinct(self.is_distinct)
                    .with_reversed(!self.is_reversed);
                if let Some(human_display) = human_display {
                    builder = builder.human_display(human_display.expression);
                    if let Some(alias) = human_display.alias {
                        builder = builder.human_display_alias(alias);
                    }
                }
                builder.build().ok()
            }
        }
    }

    /// Returns all expressions used in the [`AggregateFunctionExpr`].
    /// These expressions are  (1)function arguments, (2) order by expressions.
    pub fn all_expressions(&self) -> AggregatePhysicalExpressions {
        let args = self.expressions();
        let order_by_exprs =
            self.order_bys().iter().map(|sort_expr| Rc::clone(&sort_expr.expr)).collect();
        AggregatePhysicalExpressions { args, order_by_exprs }
    }

    /// Rewrites [`AggregateFunctionExpr`], with new expressions given. The argument should be consistent
    /// with the return value of the [`AggregateFunctionExpr::all_expressions`] method.
    /// Returns `Some(Rc<dyn AggregateExpr>)` if re-write is supported, otherwise returns `None`.
    pub fn with_new_expressions(
        &self,
        args: Vec<Rc<dyn PhysicalExpr>>,
        order_by_exprs: Vec<Rc<dyn PhysicalExpr>>,
    ) -> Option<AggregateFunctionExpr> {
        if args.len() != self.args.len() || order_by_exprs.len() != self.order_bys.len() {
            return None;
        }

        let new_order_bys = self
            .order_bys
            .iter()
            .zip(order_by_exprs)
            .map(|(req, new_expr)| PhysicalSortExpr { expr: new_expr, options: req.options })
            .collect();

        Some(AggregateFunctionExpr {
            fun: self.fun.clone(),
            args,
            // TODO: need to align arg_fields here with new args
            arg_fields: self.arg_fields.clone(),
            return_field: Rc::clone(&self.return_field),
            name: self.name.clone(),
            // TODO: Human name should be updated after re-write to not mislead
            human_display: self.human_display.clone(),
            schema: self.schema.clone(),
            order_bys: new_order_bys,
            ignore_nulls: self.ignore_nulls,
            ordering_fields: self.ordering_fields.clone(),
            is_distinct: self.is_distinct,
            is_reversed: false,
            input_fields: self.input_fields.clone(),
        })
    }

    /// If this function is max, return (output_field, true)
    /// if the function is min, return (output_field, false)
    /// otherwise return None (the default)
    ///
    /// output_field is the name of the column produced by this aggregate
    ///
    /// Note: this is used to use special aggregate implementations in certain conditions
    pub fn get_minmax_desc(&self) -> Option<(FieldRef, bool)> {
        self.fun.is_descending().map(|flag| (self.field(), flag))
    }

    /// Returns default value of the function given the input is Null
    /// Most of the aggregate function return Null if input is Null,
    /// while `count` returns 0 if input is Null
    pub fn default_value(&self, data_type: &DataType) -> Result<ScalarValue> {
        self.fun.default_value(data_type)
    }
}

/// Stores the physical expressions used inside the `AggregateExpr`.
pub struct AggregatePhysicalExpressions {
    /// Aggregate function arguments
    pub args: Vec<Rc<dyn PhysicalExpr>>,
    /// Order by expressions
    pub order_by_exprs: Vec<Rc<dyn PhysicalExpr>>,
}

impl PartialEq for AggregateFunctionExpr {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
            && self.return_field == other.return_field
            && self.fun == other.fun
            && self.args.len() == other.args.len()
            && self
                .args
                .iter()
                .zip(other.args.iter())
                .all(|(this_arg, other_arg)| this_arg.eq(other_arg))
    }
}

fn replace_order_by_clause(order_by: &mut String) {
    let suffixes = [
        (" DESC NULLS FIRST]", " ASC NULLS LAST]"),
        (" ASC NULLS FIRST]", " DESC NULLS LAST]"),
        (" DESC NULLS LAST]", " ASC NULLS FIRST]"),
        (" ASC NULLS LAST]", " DESC NULLS FIRST]"),
    ];

    if let Some(start) = order_by.find("ORDER BY [")
        && let Some(end) = order_by[start..].find(']')
    {
        let order_by_start = start + 9;
        let order_by_end = start + end;

        let column_order = &order_by[order_by_start..=order_by_end];
        for (suffix, replacement) in suffixes {
            if column_order.ends_with(suffix) {
                let new_order = column_order.replace(suffix, replacement);
                order_by.replace_range(order_by_start..=order_by_end, &new_order);
                break;
            }
        }
    }
}

fn replace_fn_name_clause(aggr_name: &mut String, fn_name_old: &str, fn_name_new: &str) {
    if let Some(rest) = aggr_name.strip_prefix(fn_name_old) {
        *aggr_name = format!("{fn_name_new}{rest}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::physical_expr::expressions::Column;
    use teseladb_columns::compute::SortOptions;
    use teseladb_columns::datatypes::Field;
    use teseladb_sqlfn::aggregate::count::count_udaf;
    use teseladb_sqlfn::aggregate::expr_fn::sum;
    use teseladb_sqlfn::aggregate::first_last::first_value_udaf;
    use teseladb_sqlfn::aggregate::sum::sum_udaf;
    use teseladb_sqlplan::common::metadata::FieldMetadata;
    use teseladb_sqlplan::expr::{AggregateUDFImpl, Signature, Volatility, col, lit};
    use teseladb_sqlplan::function_args::aggregate::order::AggregateOrderSensitivity;

    fn aggregate_test_schema() -> Result<(Schema, DFSchema)> {
        let schema = Schema::new(vec![Field::new("column1", DataType::Int64, true)]);
        let logical_schema = DFSchema::try_from(schema.clone())?;
        Ok((schema, logical_schema))
    }

    fn test_metadata() -> FieldMetadata {
        FieldMetadata::from(std::collections::BTreeMap::from([(
            "some_key".to_string(),
            "some_value".to_string(),
        )]))
    }

    fn aggregate_alias_with_metadata() -> Expr {
        sum(col("column1")).alias_with_metadata("agg", Some(test_metadata()))
    }

    #[test]
    fn lowered_aggregate_builder_unwraps_alias_with_metadata() -> Result<()> {
        let (schema, logical_schema) = aggregate_test_schema()?;
        let expr = aggregate_alias_with_metadata();

        let lowered = LoweredAggregateBuilder::new(
            &expr,
            &logical_schema,
            &schema,
            &ExecutionProps::new(),
            &PhysicalPlanningContext::default(),
        )
        .build()?;

        assert_eq!(lowered.aggregate.name(), "agg");
        assert_eq!(lowered.aggregate.human_display_alias(), Some("agg"));
        assert_eq!(
            lowered.aggregate.field().metadata().get("some_key"),
            Some(&"some_value".to_string())
        );

        Ok(())
    }

    #[test]
    fn lowered_aggregate_builder_display_override_skips_alias_metadata() -> Result<()> {
        let (schema, logical_schema) = aggregate_test_schema()?;
        let expr = aggregate_alias_with_metadata();

        let lowered = LoweredAggregateBuilder::new(
            &expr,
            &logical_schema,
            &schema,
            &ExecutionProps::new(),
            &PhysicalPlanningContext::default(),
        )
        .with_human_display(expr.human_display().to_string())
        .build()?;

        assert_eq!(lowered.aggregate.name(), "agg");
        assert_eq!(lowered.aggregate.human_display_alias(), None);
        assert!(lowered.aggregate.field().metadata().get("some_key").is_none());

        Ok(())
    }

    /// An aggregate that uses the default `AggregateUDFImpl::state_fields`,
    /// which appends the ordering fields to the state.
    #[derive(Debug, PartialEq, Eq, Hash)]
    struct DefaultStateUdaf {
        signature: Signature,
        order_insensitive: bool,
    }

    impl DefaultStateUdaf {
        fn new(order_insensitive: bool) -> Self {
            Self { signature: Signature::any(1, Volatility::Immutable), order_insensitive }
        }
    }

    impl AggregateUDFImpl for DefaultStateUdaf {
        fn name(&self) -> &str {
            "default_state_udaf"
        }

        fn signature(&self) -> &Signature {
            &self.signature
        }

        fn return_type(&self, arg_types: &[DataType]) -> Result<DataType> {
            Ok(arg_types[0].clone())
        }

        /// Always fails, reporting how many ORDER BY expressions it was given.
        fn accumulator(&self, acc_args: AccumulatorArgs) -> Result<Box<dyn Accumulator>> {
            not_impl_err!("accumulator with {} order_bys", acc_args.order_bys.len())
        }

        fn order_sensitivity(&self) -> AggregateOrderSensitivity {
            if self.order_insensitive {
                AggregateOrderSensitivity::Insensitive
            } else {
                AggregateOrderSensitivity::HardRequirement
            }
        }
    }

    /// Builds `default_state_udaf(v ORDER BY k)`.
    fn build_with_order_by(order_insensitive: bool) -> Result<AggregateFunctionExpr> {
        let schema = Rc::new(Schema::new(vec![
            Field::new("v", DataType::Int64, true),
            Field::new("k", DataType::Int64, true),
        ]));
        let fun = AggregateUDF::from(DefaultStateUdaf::new(order_insensitive));
        AggregateExprBuilder::new(Rc::new(fun), vec![Rc::new(Column::new("v", 0))])
            .order_by(vec![PhysicalSortExpr {
                expr: Rc::new(Column::new("k", 1)),
                options: SortOptions::default(),
            }])
            .schema(schema)
            .alias("default_state_udaf(v) ORDER BY [k ASC NULLS LAST]")
            .build()
    }

    #[test]
    fn order_insensitive_aggregate_discards_order_by() -> Result<()> {
        let expr = build_with_order_by(true)?;
        assert!(expr.order_bys().is_empty());
        assert!(expr.all_expressions().order_by_exprs.is_empty());
        // Only the value: the default `state_fields` has no ordering fields to append
        assert_eq!(expr.state_fields()?.len(), 1);
        let err = expr.create_accumulator().unwrap_err();
        assert!(err.message().contains("accumulator with 0 order_bys"));

        // Rewriting the expressions does not bring the ORDER BY back
        let rewritten =
            expr.with_new_expressions(expr.expressions(), vec![]).expect("rewrite is supported");
        assert!(rewritten.order_bys().is_empty());
        assert_eq!(rewritten.state_fields()?.len(), 1);

        Ok(())
    }

    #[test]
    fn order_sensitive_aggregate_keeps_order_by() -> Result<()> {
        let expr = build_with_order_by(false)?;
        assert_eq!(expr.order_bys().len(), 1);
        assert_eq!(expr.all_expressions().order_by_exprs.len(), 1);
        // The value, followed by the ordering field
        assert_eq!(expr.state_fields()?.len(), 2);
        let err = expr.create_accumulator().unwrap_err();
        assert!(err.message().contains("accumulator with 1 order_bys"));

        Ok(())
    }

    fn value_key_schema() -> SchemaRef {
        Rc::new(Schema::new(vec![
            Field::new("v", DataType::Int64, true),
            Field::new("k", DataType::Int64, true),
        ]))
    }

    fn column(name: &str, index: usize) -> Rc<dyn PhysicalExpr> {
        Rc::new(Column::new(name, index))
    }

    /// `ORDER BY k ASC NULLS LAST`.
    fn by_key_ascending() -> Vec<PhysicalSortExpr> {
        vec![PhysicalSortExpr {
            expr: column("k", 1),
            options: SortOptions { descending: false, nulls_first: false },
        }]
    }

    fn first_value_builder() -> AggregateExprBuilder {
        AggregateExprBuilder::new(first_value_udaf(), vec![column("v", 0)])
            .order_by(by_key_ascending())
            .schema(value_key_schema())
            .alias("first_v")
    }

    #[test]
    fn building_without_an_alias_is_an_internal_error() {
        let err = AggregateExprBuilder::new(sum_udaf(), vec![column("v", 0)])
            .schema(value_key_schema())
            .build()
            .unwrap_err();
        assert!(err.message().contains("alias must be provided"), "{err}");
    }

    #[test]
    fn a_display_alias_needs_a_display_that_names_the_aggregate() -> Result<()> {
        let err = AggregateExprBuilder::new(sum_udaf(), vec![column("v", 0)])
            .schema(value_key_schema())
            .alias("s")
            .human_display_alias("s")
            .build()
            .unwrap_err();
        assert!(err.message().contains("must be provided when human_display_alias"), "{err}");

        let empty = AggregateHumanDisplay::try_new(Some(String::new()), Some("s".into()), "s");
        assert!(empty.unwrap_err().message().contains("must be non-empty"));
        assert!(AggregateHumanDisplay::try_new(Some(String::new()), None, "s")?.is_none());

        let mismatch = AggregateHumanDisplay::try_new(Some("x".into()), Some("t".into()), "s");
        assert!(mismatch.unwrap_err().message().contains("must match aggregate name `s`: t"));

        let shown = AggregateHumanDisplay::try_new(Some("x".into()), Some("s".into()), "s")?
            .expect("a display");
        assert_eq!((shown.expression(), shown.alias()), ("x", Some("s")));
        Ok(())
    }

    #[test]
    fn an_empty_display_clears_the_display_alias() -> Result<()> {
        let expr = AggregateExprBuilder::new(sum_udaf(), vec![column("v", 0)])
            .schema(value_key_schema())
            .alias("s")
            .human_display_alias("s")
            .human_display("")
            .build()?;
        assert_eq!(expr.human_display(), None);
        assert_eq!(expr.human_display_alias(), None);
        Ok(())
    }

    #[test]
    fn builder_flags_reach_the_built_aggregate() -> Result<()> {
        let expr = AggregateExprBuilder::new(sum_udaf(), vec![column("v", 0)])
            .schema(value_key_schema())
            .alias("s")
            .reversed()
            .ignore_nulls()
            .distinct()
            .build()?;
        assert!(expr.is_reversed());
        assert!(expr.ignore_nulls());
        assert!(expr.is_distinct());
        assert_eq!(expr.field().name(), "s");
        Ok(())
    }

    #[test]
    fn reversing_first_value_gives_last_value_under_the_same_name() -> Result<()> {
        let expr = first_value_builder()
            .output_metadata(Some(test_metadata()))
            .human_display("first_value(v) ORDER BY [k ASC NULLS LAST]")
            .human_display_alias("first_v")
            .build()?;
        assert_eq!(expr.human_display(), Some("first_value(v) ORDER BY [k ASC NULLS LAST]"));

        let reversed = expr.reverse_expr_preserving_name().expect("first_value reverses");
        assert_eq!(reversed.fun().name(), "last_value");
        assert_eq!(reversed.name(), "first_v");
        assert_eq!(reversed.human_display(), Some("last_value(v) ORDER BY [k DESC NULLS FIRST]"));
        assert_eq!(reversed.human_display_alias(), Some("first_v"));
        assert!(reversed.is_reversed());
        assert_eq!(
            reversed.order_bys()[0].options,
            SortOptions { descending: true, nulls_first: true }
        );
        assert_eq!(reversed.field().metadata().get("some_key"), Some(&"some_value".to_string()));
        Ok(())
    }

    #[test]
    fn reversing_keeps_a_display_without_alias_and_no_display_at_all() -> Result<()> {
        let shown = first_value_builder().human_display("first_value(v)").build()?;
        let reversed = shown.reverse_expr_preserving_name().expect("first_value reverses");
        assert_eq!(reversed.human_display(), Some("last_value(v)"));
        assert_eq!(reversed.human_display_alias(), None);

        let bare = first_value_builder().build()?;
        let reversed = bare.reverse_expr_preserving_name().expect("first_value reverses");
        assert_eq!(reversed.human_display(), None);
        assert!(reversed.field().metadata().is_empty());
        Ok(())
    }

    #[test]
    fn an_identical_reverse_is_the_same_aggregate_and_an_unsupported_one_is_none() -> Result<()> {
        let sum_v = AggregateExprBuilder::new(sum_udaf(), vec![column("v", 0)])
            .schema(value_key_schema())
            .alias("s")
            .build()?;
        assert!(sum_v.reverse_expr_preserving_name() == Some(sum_v.clone()));
        assert!(build_with_order_by(false)?.reverse_expr_preserving_name().is_none());
        Ok(())
    }

    #[test]
    fn aggregates_are_equal_only_with_same_name_field_function_and_arguments() -> Result<()> {
        let build = |fun: Rc<AggregateUDF>, arg: Rc<dyn PhysicalExpr>, name: &str| {
            AggregateExprBuilder::new(fun, vec![arg]).schema(value_key_schema()).alias(name).build()
        };
        let sum_v = build(sum_udaf(), column("v", 0), "s")?;
        assert!(sum_v == build(sum_udaf(), column("v", 0), "s")?);
        assert!(sum_v != build(sum_udaf(), column("v", 0), "other")?);
        assert!(sum_v != build(count_udaf(), column("v", 0), "s")?);
        assert!(sum_v != build(sum_udaf(), column("k", 1), "s")?);
        Ok(())
    }

    #[test]
    fn a_sliding_window_needs_an_accumulator_that_retracts() -> Result<()> {
        let err = first_value_builder().build()?.create_sliding_accumulator().unwrap_err();
        assert!(err.message().contains("`retract_batch` is not implemented: first_v"), "{err}");

        let sum_v = AggregateExprBuilder::new(sum_udaf(), vec![column("v", 0)])
            .schema(value_key_schema())
            .alias("s")
            .build()?;
        assert!(sum_v.create_sliding_accumulator()?.supports_retract_batch());
        Ok(())
    }

    #[test]
    fn new_expressions_must_match_the_arguments_and_the_order() -> Result<()> {
        let expr = build_with_order_by(false)?;
        assert!(expr.with_new_expressions(vec![], vec![column("k", 1)]).is_none());
        assert!(expr.with_new_expressions(expr.expressions(), vec![]).is_none());

        let swapped = expr
            .with_new_expressions(vec![column("k", 1)], vec![column("v", 0)])
            .expect("same lengths");
        assert_eq!(
            swapped.order_bys()[0].expr.downcast_ref::<Column>().map(Column::name),
            Some("v")
        );
        assert_eq!(swapped.order_bys()[0].options, SortOptions::default());
        assert!(!swapped.is_reversed());
        Ok(())
    }

    #[test]
    fn the_order_clause_of_a_name_turns_around() {
        for (before, after) in [
            ("f(a) ORDER BY [b DESC NULLS FIRST]", "f(a) ORDER BY [b ASC NULLS LAST]"),
            ("f(a) ORDER BY [b ASC NULLS FIRST]", "f(a) ORDER BY [b DESC NULLS LAST]"),
            ("f(a) ORDER BY [b DESC NULLS LAST]", "f(a) ORDER BY [b ASC NULLS FIRST]"),
            ("f(a) ORDER BY [b ASC NULLS LAST]", "f(a) ORDER BY [b DESC NULLS FIRST]"),
            ("f(a) ORDER BY [b]", "f(a) ORDER BY [b]"),
            ("f(a) ORDER BY [b", "f(a) ORDER BY [b"),
            ("f(a)", "f(a)"),
        ] {
            let mut name = before.to_string();
            replace_order_by_clause(&mut name);
            assert_eq!(name, after, "from {before}");
        }

        let mut name = "first_value(a)".to_string();
        replace_fn_name_clause(&mut name, "first_value", "last_value");
        assert_eq!(name, "last_value(a)");
        replace_fn_name_clause(&mut name, "first_value", "other");
        assert_eq!(name, "last_value(a)");
    }

    fn lower(expr: &Expr) -> Result<LoweredAggregate> {
        let (schema, logical_schema) = aggregate_test_schema()?;
        LoweredAggregateBuilder::new(
            expr,
            &logical_schema,
            &schema,
            &ExecutionProps::new(),
            &PhysicalPlanningContext::default(),
        )
        .build()
    }

    #[test]
    fn lowering_a_plain_column_is_an_internal_error() -> Result<()> {
        let err = lower(&col("column1")).unwrap_err();
        assert!(err.message().contains("Invalid aggregate expression"), "{err}");
        Ok(())
    }

    #[test]
    fn lowering_takes_the_outer_alias_and_an_explicit_name_over_it() -> Result<()> {
        let nested = sum(col("column1")).alias("inner").alias("outer");
        assert_eq!(lower(&nested)?.aggregate.name(), "outer");

        let (schema, logical_schema) = aggregate_test_schema()?;
        let aliased = sum(col("column1")).alias("agg");
        let lowered = LoweredAggregateBuilder::new(
            &aliased,
            &logical_schema,
            &schema,
            &ExecutionProps::new(),
            &PhysicalPlanningContext::default(),
        )
        .with_name("total")
        .build()?;
        assert_eq!(lowered.aggregate.name(), "total");
        assert_eq!(lowered.aggregate.human_display_alias(), Some("total"));
        Ok(())
    }

    #[test]
    fn an_alias_equal_to_the_display_shows_no_alias() -> Result<()> {
        let plain = sum(col("column1"));
        let shown = plain.human_display().to_string();
        let lowered = lower(&plain.alias(shown.clone()))?;
        assert_eq!(lowered.aggregate.name(), shown);
        assert_eq!(lowered.aggregate.human_display(), Some(shown.as_str()));
        assert_eq!(lowered.aggregate.human_display_alias(), None);
        Ok(())
    }

    #[test]
    fn a_display_override_without_a_name_takes_the_physical_name() -> Result<()> {
        let (schema, logical_schema) = aggregate_test_schema()?;
        let plain = sum(col("column1"));
        let lowered = LoweredAggregateBuilder::new(
            &plain,
            &logical_schema,
            &schema,
            &ExecutionProps::new(),
            &PhysicalPlanningContext::default(),
        )
        .with_human_display("total of column1")
        .build()?;
        assert_eq!(lowered.aggregate.name(), physical_name(&plain)?);
        assert_eq!(lowered.aggregate.human_display(), Some("total of column1"));
        Ok(())
    }

    #[test]
    fn lowering_carries_the_filter_and_ignore_nulls() -> Result<()> {
        let expr = Expr::AggregateFunction(AggregateFunction::new_udf(
            sum_udaf(),
            vec![col("column1")],
            false,
            Some(Box::new(col("column1").gt(lit(0i64)))),
            vec![],
            Some(NullTreatment::IgnoreNulls),
        ));
        let lowered = lower(&expr)?;
        assert!(lowered.filter.is_some());
        assert!(lowered.aggregate.ignore_nulls());
        assert!(lowered.order_bys.is_empty());
        Ok(())
    }
}
