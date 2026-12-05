// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! [`Optimizer`] and [`OptimizerRule`]

use std::fmt::Debug;
use std::rc::Rc;

use crate::expr::registry::FunctionRegistry;
use crate::expr::{InvariantLevel, assert_expected_schema};
use teseladb_columns::time::{DateTime, Utc};

use crate::common::alias::AliasGenerator;
use crate::common::config::ConfigOptions;
use crate::common::error::_internal_err as internal_err;
use crate::common::tree_node::{Transformed, TreeNode, TreeNodeRecursion, TreeNodeRewriter};
use crate::common::{DFSchema, HashSet, Result, SqlError};
use crate::expr::logical_plan::LogicalPlan;
use crate::expr::{
    Aggregate, Analyze, Distinct, DistinctOn, Explain, Expr, Extension, Filter, Join, Limit,
    MaterializedCte, MaterializedCtePlan, Projection, RecursiveQuery, Repartition, Sort, Statement,
    Subquery, SubqueryAlias, Union, Unnest, Window,
};

use crate::optimizer::common_subexpr_eliminate::CommonSubexprEliminate;
use crate::optimizer::decorrelate_lateral_join::DecorrelateLateralJoin;
use crate::optimizer::decorrelate_predicate_subquery::DecorrelatePredicateSubquery;
use crate::optimizer::eliminate_aggregate_distinct::EliminateAggregateDistinct;
use crate::optimizer::eliminate_cross_join::EliminateCrossJoin;
use crate::optimizer::eliminate_duplicated_expr::EliminateDuplicatedExpr;
use crate::optimizer::eliminate_filter::EliminateFilter;
use crate::optimizer::eliminate_group_by_constant::EliminateGroupByConstant;
use crate::optimizer::eliminate_join::EliminateJoin;
use crate::optimizer::eliminate_limit::EliminateLimit;
use crate::optimizer::eliminate_outer_join::EliminateOuterJoin;
use crate::optimizer::extract_equijoin_predicate::ExtractEquijoinPredicate;
use crate::optimizer::extract_leaf_expressions::{ExtractLeafExpressions, PushDownLeafProjections};
use crate::optimizer::filter_null_join_keys::FilterNullJoinKeys;
use crate::optimizer::optimize_projections::OptimizeProjections;
use crate::optimizer::optimize_unions::OptimizeUnions;
use crate::optimizer::plan_signature::LogicalPlanSignature;
use crate::optimizer::propagate_empty_relation::PropagateEmptyRelation;
use crate::optimizer::push_down_filter::PushDownFilter;
use crate::optimizer::push_down_limit::PushDownLimit;
use crate::optimizer::replace_distinct_aggregate::ReplaceDistinctWithAggregate;
use crate::optimizer::rewrite_set_comparison::RewriteSetComparison;
use crate::optimizer::scalar_subquery_to_join::ScalarSubqueryToJoin;
use crate::optimizer::simplify_expressions::SimplifyExpressions;
use crate::optimizer::single_distinct_to_groupby::SingleDistinctToGroupBy;
use crate::optimizer::unions_to_filter::UnionsToFilter;
use crate::optimizer::vector_top_k::VectorTopK;

/// Transforms one [`LogicalPlan`] into another which computes the same results,
/// but in a potentially more efficient way.
///
/// See notes on [`Self::rewrite`] for details on how to implement an `OptimizerRule`.
///
/// To change the semantics of a `LogicalPlan`, see [`AnalyzerRule`].
///
/// Use [`SessionState::add_optimizer_rule`] to register additional
/// `OptimizerRule`s.
///
/// [`AnalyzerRule`]: crate::optimizer::analyzer::AnalyzerRule
pub trait OptimizerRule: Debug {
    /// A human readable name for this optimizer rule
    fn name(&self) -> &str;

    /// How should the rule be applied by the optimizer? See comments on
    /// [`ApplyOrder`] for details.
    ///
    /// If returns `None`, the default, the rule must handle recursion itself
    fn apply_order(&self) -> Option<ApplyOrder> {
        None
    }

    /// Try to rewrite `plan` to an optimized form, returning [`Transformed::yes`]
    /// if the plan was rewritten and [`Transformed::no`] if it was not.
    ///
    /// # Notes for implementations:
    ///
    /// ## Return the same plan if no changes were made
    ///
    /// If there are no suitable transformations for the input plan,
    /// the optimizer should simply return it unmodified.
    ///
    /// The optimizer will call `rewrite` several times until a fixed point is
    /// reached, so it is important that `rewrite` return [`Transformed::no`] if
    /// the output is the same.
    ///
    /// ## Matching on functions
    ///
    /// The rule should avoid function-specific transformations, and instead use methods on
    /// [`ScalarUDFImpl`] and [`AggregateUDFImpl`].
    ///
    /// Please see [#18643] for more details and to help remove these cases.
    ///
    /// [`ScalarUDFImpl`]: teseladb_sqlplan::expr::ScalarUDFImpl
    /// [`AggregateUDFImpl`]: teseladb_sqlplan::expr::ScalarUDFImpl
    fn rewrite(
        &self,
        _plan: LogicalPlan,
        _config: &dyn OptimizerConfig,
    ) -> Result<Transformed<LogicalPlan>, SqlError> {
        internal_err!("rewrite is not implemented for {}", self.name())
    }
}

/// What the rules are run with: the time of the statement, the generator of aliases and the options.
pub trait OptimizerConfig {
    /// Return the time at which the query execution started. This
    /// time is used as the value for `now()`. If `None`, time-dependent
    /// functions like `now()` will not be simplified during optimization.
    fn query_execution_start_time(&self) -> Option<DateTime<Utc>>;

    /// Return alias generator used to generate unique aliases for subqueries
    fn alias_generator(&self) -> &Rc<AliasGenerator>;

    /// The options of the session.
    fn options(&self) -> Rc<ConfigOptions>;

    /// The functions the rules may look up by name, when there are any.
    fn function_registry(&self) -> Option<&dyn FunctionRegistry> {
        None
    }
}

/// The [`OptimizerConfig`] of a statement.
pub struct OptimizerContext {
    /// Query execution start time that can be used to rewrite
    /// expressions such as `now()` to use a literal value instead.
    /// If `None`, time-dependent functions will not be simplified.
    query_execution_start_time: Option<DateTime<Utc>>,

    /// Alias generator used to generate unique aliases for subqueries
    alias_generator: Rc<AliasGenerator>,

    options: Rc<ConfigOptions>,

    /// The functions of the session, which rules such as the one that rewrites `DISTINCT ON` look up by name.
    function_registry: Option<Rc<dyn FunctionRegistry>>,
}

impl Debug for OptimizerContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OptimizerContext")
            .field("query_execution_start_time", &self.query_execution_start_time)
            .field("alias_generator", &self.alias_generator)
            .field("options", &self.options)
            .field("function_registry", &self.function_registry.is_some())
            .finish()
    }
}

impl OptimizerContext {
    /// Create optimizer config
    pub fn new() -> Self {
        let mut options = ConfigOptions::default();
        options.optimizer.filter_null_join_keys = true;

        Self::new_with_config_options(Rc::new(options))
    }

    /// Create a optimizer config with provided [ConfigOptions].
    pub fn new_with_config_options(options: Rc<ConfigOptions>) -> Self {
        Self {
            // The SQL crates read no clock (FR-007): the node gives the statement's time with
            // `with_query_execution_start_time`.
            query_execution_start_time: None,
            alias_generator: Rc::new(AliasGenerator::new()),
            options,
            function_registry: None,
        }
    }

    /// Gives the rules the functions of the session, as the original's session does: without them `DISTINCT ON`
    /// cannot be planned and a single distinct `count` is not split in two phases.
    pub fn with_function_registry(mut self, registry: Rc<dyn FunctionRegistry>) -> Self {
        self.function_registry = Some(registry);
        self
    }

    /// Specify whether to enable the filter_null_keys rule
    pub fn filter_null_keys(mut self, filter_null_keys: bool) -> Self {
        Rc::make_mut(&mut self.options).optimizer.filter_null_join_keys = filter_null_keys;
        self
    }

    /// Set the query execution start time
    pub fn with_query_execution_start_time(
        mut self,
        query_execution_start_time: DateTime<Utc>,
    ) -> Self {
        self.query_execution_start_time = Some(query_execution_start_time);
        self
    }

    /// Specify whether the optimizer should skip rules that produce
    /// errors, or fail the query
    pub fn with_skip_failing_rules(mut self, b: bool) -> Self {
        Rc::make_mut(&mut self.options).optimizer.skip_failed_rules = b;
        self
    }

    /// Specify how many times to attempt to optimize the plan
    pub fn with_max_passes(mut self, v: u8) -> Self {
        Rc::make_mut(&mut self.options).optimizer.max_passes = v as usize;
        self
    }
}

impl Default for OptimizerContext {
    /// Create optimizer config
    fn default() -> Self {
        Self::new()
    }
}

impl OptimizerConfig for OptimizerContext {
    fn query_execution_start_time(&self) -> Option<DateTime<Utc>> {
        self.query_execution_start_time
    }

    fn alias_generator(&self) -> &Rc<AliasGenerator> {
        &self.alias_generator
    }

    fn options(&self) -> Rc<ConfigOptions> {
        Rc::clone(&self.options)
    }

    fn function_registry(&self) -> Option<&dyn FunctionRegistry> {
        self.function_registry.as_deref()
    }
}

/// A rule-based logical optimizer.
#[derive(Clone, Debug)]
pub struct Optimizer {
    /// All optimizer rules to apply
    pub rules: Vec<Rc<dyn OptimizerRule>>,
}

/// Specifies how recursion for an `OptimizerRule` should be handled.
///
/// * `Some(apply_order)`: The Optimizer will recursively apply the rule to the plan.
/// * `None`: the rule must handle any required recursion itself.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ApplyOrder {
    /// Apply the rule to the node before its inputs
    TopDown,
    /// Apply the rule to the node after its inputs
    BottomUp,
}

impl Default for Optimizer {
    fn default() -> Self {
        Self::new()
    }
}

impl Optimizer {
    /// Create a new optimizer using the recommended list of rules
    pub fn new() -> Self {
        // NOTEs:
        // - The order of rules in this list is important, as it determines the
        //   order in which they are applied.
        // - Adding a new rule here is expensive as it will be applied to all
        //   queries, and will likely increase the optimization time. Please extend
        //   existing rules when possible, rather than adding a new rule.
        //   If you do add a new rule considering having aggressive no-op paths
        //   (e.g. if the plan doesn't contain any of the nodes you are looking for
        //    return `Transformed::no`; only works if you control the traversal).
        let rules: Vec<Rc<dyn OptimizerRule>> = vec![
            Rc::new(RewriteSetComparison::new()),
            Rc::new(OptimizeUnions::new()),
            Rc::new(UnionsToFilter::new()),
            Rc::new(SimplifyExpressions::new()),
            Rc::new(ReplaceDistinctWithAggregate::new()),
            Rc::new(EliminateJoin::new()),
            Rc::new(DecorrelatePredicateSubquery::new()),
            Rc::new(ScalarSubqueryToJoin::new()),
            Rc::new(DecorrelateLateralJoin::new()),
            Rc::new(ExtractEquijoinPredicate::new()),
            Rc::new(EliminateDuplicatedExpr::new()),
            Rc::new(EliminateFilter::new()),
            Rc::new(EliminateCrossJoin::new()),
            Rc::new(EliminateLimit::new()),
            Rc::new(PropagateEmptyRelation::new()),
            Rc::new(FilterNullJoinKeys::default()),
            Rc::new(EliminateOuterJoin::new()),
            // Filters can't be pushed down past Limits, we should do PushDownFilter after PushDownLimit
            Rc::new(PushDownLimit::new()),
            Rc::new(PushDownFilter::new()),
            Rc::new(EliminateAggregateDistinct::new()),
            Rc::new(SingleDistinctToGroupBy::new()),
            // The previous optimizations added expressions and projections,
            // that might benefit from the following rules
            Rc::new(EliminateGroupByConstant::new()),
            Rc::new(CommonSubexprEliminate::new()),
            Rc::new(ExtractLeafExpressions::new()),
            Rc::new(PushDownLeafProjections::new()),
            Rc::new(OptimizeProjections::new()),
            // Last, once the limits and the filters are where they go: an order by a vector distance with a limit
            // searches the column's vector index (026 FR-053). A plan without an order with a limit costs it one
            // walk that changes nothing.
            Rc::new(VectorTopK::new()),
        ];

        Self::with_rules(rules)
    }

    /// Create a new optimizer with the given rules
    pub fn with_rules(rules: Vec<Rc<dyn OptimizerRule>>) -> Self {
        Self { rules }
    }
}

/// Recursively rewrites LogicalPlans
struct Rewriter<'a> {
    apply_order: ApplyOrder,
    rule: &'a dyn OptimizerRule,
    config: &'a dyn OptimizerConfig,
}

impl<'a> Rewriter<'a> {
    fn new(
        apply_order: ApplyOrder,
        rule: &'a dyn OptimizerRule,
        config: &'a dyn OptimizerConfig,
    ) -> Self {
        Self { apply_order, rule, config }
    }
}

impl TreeNodeRewriter for Rewriter<'_> {
    type Node = LogicalPlan;

    fn f_down(&mut self, node: LogicalPlan) -> Result<Transformed<LogicalPlan>> {
        if self.apply_order == ApplyOrder::TopDown {
            self.rule.rewrite(node, self.config)
        } else {
            Ok(Transformed::no(node))
        }
    }

    fn f_up(&mut self, node: LogicalPlan) -> Result<Transformed<LogicalPlan>> {
        if self.apply_order == ApplyOrder::BottomUp {
            self.rule.rewrite(node, self.config)
        } else {
            Ok(Transformed::no(node))
        }
    }
}

/// Applies `f` to each child (input) of `plan` in place, using
/// [`Rc::make_mut`] for copy-on-write semantics on `Rc<LogicalPlan>`
/// children. When the `Rc` refcount is 1 (the common case here)
/// `Rc::make_mut` hands out a `&mut` without cloning; when it is >1 the
/// inner value is cloned first.
///
/// Returns `Ok(true)` if any child was modified by `f`.
///
/// This is deliberately private to the optimizer rather than a method on
/// [`LogicalPlan`]: it is an implementation detail of in-place rewriting, and
/// the `Rc::make_mut` approach does not generalize to the other tree types
/// (`Expr` children are `Box`ed; `PhysicalExpr`/`ExecutionPlan` children are
/// `Rc<dyn _>`, which `Rc::make_mut` cannot handle). If `TreeNode` ever
/// grows an in-place traversal this logic can move there.
///
/// # Error semantics
///
/// If `f` returns `Err` for a child, that error is returned immediately;
/// children visited earlier keep whatever modifications `f` already applied
/// to them — they are **not** rolled back.
fn map_children_mut<F: FnMut(&mut LogicalPlan) -> Result<bool>>(
    plan: &mut LogicalPlan,
    mut f: F,
) -> Result<bool> {
    Ok(match plan {
        LogicalPlan::Projection(Projection { input, .. })
        | LogicalPlan::Filter(Filter { input, .. })
        | LogicalPlan::Repartition(Repartition { input, .. })
        | LogicalPlan::Window(Window { input, .. })
        | LogicalPlan::Aggregate(Aggregate { input, .. })
        | LogicalPlan::Sort(Sort { input, .. })
        | LogicalPlan::Limit(Limit { input, .. })
        | LogicalPlan::SubqueryAlias(SubqueryAlias { input, .. })
        | LogicalPlan::Analyze(Analyze { input, .. })
        | LogicalPlan::Unnest(Unnest { input, .. }) => f(Rc::make_mut(input))?,
        LogicalPlan::Subquery(Subquery { subquery, .. }) => f(Rc::make_mut(subquery))?,
        LogicalPlan::Join(Join { left, right, .. }) => {
            let l = f(Rc::make_mut(left))?;
            let r = f(Rc::make_mut(right))?;
            l || r
        }
        LogicalPlan::AsOfJoin(join) => {
            let l = f(Rc::make_mut(&mut join.left))?;
            let r = f(Rc::make_mut(&mut join.right))?;
            l || r
        }
        LogicalPlan::Union(Union { inputs, .. }) => {
            let mut changed = false;
            for input in inputs {
                changed |= f(Rc::make_mut(input))?;
            }
            changed
        }
        LogicalPlan::Distinct(Distinct::All(input)) => f(Rc::make_mut(input))?,
        LogicalPlan::Distinct(Distinct::On(DistinctOn { input, .. })) => f(Rc::make_mut(input))?,
        LogicalPlan::Explain(Explain { plan, .. }) => f(Rc::make_mut(plan))?,
        LogicalPlan::RecursiveQuery(RecursiveQuery { static_term, recursive_term, .. }) => {
            let s = f(Rc::make_mut(static_term))?;
            let r = f(Rc::make_mut(recursive_term))?;
            s || r
        }
        LogicalPlan::MaterializedCte(MaterializedCtePlan::Cte(MaterializedCte {
            cte,
            continuation,
            ..
        })) => {
            let b = f(Rc::make_mut(cte))?;
            let c = f(Rc::make_mut(continuation))?;
            b || c
        }
        LogicalPlan::Statement(Statement::Prepare(p)) => f(Rc::make_mut(&mut p.input))?,
        LogicalPlan::Extension(Extension { node }) => {
            let inputs = node.inputs();
            if inputs.is_empty() {
                false
            } else {
                // Extension nodes don't expose mutable children,
                // fall back to the ownership-based API
                let mut changed = false;
                let exprs = node.expressions();
                let new_inputs: Vec<LogicalPlan> = inputs
                    .into_iter()
                    .map(|input| {
                        let mut plan = input.clone();
                        if f(&mut plan)? {
                            changed = true;
                        }
                        Ok(plan)
                    })
                    .collect::<Result<Vec<_>>>()?;
                *node = node.with_exprs_and_inputs(exprs, new_inputs)?;
                changed
            }
        }
        // plans without inputs
        LogicalPlan::TableScan { .. }
        | LogicalPlan::EmptyRelation { .. }
        | LogicalPlan::Values { .. }
        | LogicalPlan::MaterializedCte(MaterializedCtePlan::Scan(_))
        | LogicalPlan::Show(_)
        | LogicalPlan::Statement(_) => false,
    })
}

/// Rewrites a plan tree in place using `Rc::make_mut` for
/// copy-on-write semantics on `Rc<LogicalPlan>` children.
///
/// This avoids the `Rc::unwrap_or_clone` + `Rc::new` cycle that the
/// ownership-based `TreeNode::rewrite` performs at every child node.
///
/// # Error semantics
///
/// On `Err`, `*plan` is left in an **unspecified** state and must not be used.
/// Note this is different than consuming APIs such as [`TreeNode::rewrite`]
/// where the original plan is freed and no longer available on error
fn rewrite_plan_in_place(
    plan: &mut LogicalPlan,
    apply_order: ApplyOrder,
    rule: &dyn OptimizerRule,
    config: &dyn OptimizerConfig,
) -> Result<bool> {
    // f_down phase
    let mut changed = false;
    if apply_order == ApplyOrder::TopDown {
        // `rule.rewrite()` takes the plan by value, so bridge the `&mut` to an
        // owned value with `std::mem::take`. `LogicalPlan::default()` is a cheap
        // empty placeholder (shared empty schema, no allocation) and is
        // overwritten with the rule's output on the next line.
        let owned = std::mem::take(plan);
        let result = rule.rewrite(owned, config)?;
        *plan = result.data;
        changed |= result.transformed;
        // Respect TreeNodeRecursion::Stop/Jump from the rule
        if result.tnr == TreeNodeRecursion::Stop {
            return Ok(changed);
        }
    }

    let mut child_schema_changed = false;
    let children_changed = map_children_mut(plan, |child| {
        let old_schema = Rc::clone(child.schema());
        let child_changed = rewrite_plan_in_place(child, apply_order, rule, config)?;
        if child_changed && old_schema.as_ref() != child.schema().as_ref() {
            child_schema_changed = true;
        }
        Ok(child_changed)
    })?;
    changed |= children_changed;

    if child_schema_changed {
        // Child rewrites can change their output schemas. Recompute the current
        // node before later rules use positional requirements from that schema.
        let owned = std::mem::take(plan);
        *plan = owned.recompute_schema()?;
    }

    // f_up phase
    if apply_order == ApplyOrder::BottomUp {
        let owned = std::mem::take(plan);
        let result = rule.rewrite(owned, config)?;
        *plan = result.data;
        changed |= result.transformed;
    }

    Ok(changed)
}

/// Returns true if the plan contains any subquery expressions
/// (EXISTS, IN subquery, scalar subquery, set comparison).
///
/// Used to determine whether the more expensive `rewrite_with_subqueries`
/// traversal is needed. When the plan has no subqueries, the cheaper
/// `rewrite` traversal is sufficient since all plan nodes are reachable
/// via direct children.
fn plan_has_subqueries(plan: &LogicalPlan) -> bool {
    let mut found = false;
    let _ = plan.apply(|node| {
        if found {
            return Ok(TreeNodeRecursion::Stop);
        }
        node.apply_expressions(|expr| {
            if found {
                return Ok(TreeNodeRecursion::Stop);
            }
            expr.apply(|e| {
                if matches!(
                    e,
                    Expr::Exists(_)
                        | Expr::InSubquery(_)
                        | Expr::SetComparison(_)
                        | Expr::ScalarSubquery(_)
                ) {
                    found = true;
                    Ok(TreeNodeRecursion::Stop)
                } else {
                    Ok(TreeNodeRecursion::Continue)
                }
            })
        })?;
        Ok(if found { TreeNodeRecursion::Stop } else { TreeNodeRecursion::Continue })
    });
    found
}

impl Optimizer {
    /// Optimizes the logical plan by applying optimizer rules, and
    /// invoking observer function after each call
    pub fn optimize<F>(
        &self,
        plan: LogicalPlan,
        config: &dyn OptimizerConfig,
        mut observer: F,
    ) -> Result<LogicalPlan>
    where
        F: FnMut(&LogicalPlan, &dyn OptimizerRule),
    {
        // verify LP is valid, before the first LP optimizer pass.
        plan.check_invariants(InvariantLevel::Executable)
            .map_err(|e| e.context("Invalid input plan before LP Optimizers"))?;

        let options = config.options();
        let mut new_plan = plan;

        let mut previous_plans =
            HashSet::with_capacity_and_hasher(16, crate::common::DefaultHashBuilder::default());
        previous_plans.insert(LogicalPlanSignature::new(&new_plan));

        let starting_schema = Rc::clone(new_plan.schema());

        let mut i = 0;
        while i < options.optimizer.max_passes {
            // Track subquery presence across the pass. Refresh after changed
            // rules so decorrelation can move later rules onto the in-place
            // path; that path refreshes parent schemas after child schemas
            // change.
            let mut has_subqueries = plan_has_subqueries(&new_plan);

            for rule in &self.rules {
                // If skipping failed rules, copy plan before attempting to rewrite
                // as rewriting is destructive
                let prev_plan = options.optimizer.skip_failed_rules.then(|| new_plan.clone());

                let starting_schema = Rc::clone(new_plan.schema());

                let result = match rule.apply_order() {
                    // optimizer handles recursion
                    Some(apply_order) => {
                        if has_subqueries {
                            // Plans with subqueries need the full
                            // rewrite_with_subqueries traversal to
                            // recurse into subquery plans.
                            new_plan.rewrite_with_subqueries(&mut Rewriter::new(
                                apply_order,
                                rule.as_ref(),
                                config,
                            ))
                        } else {
                            // No subqueries: use in-place rewriting
                            // with Rc::make_mut for zero-cost CoW on
                            // children, avoiding Rc unwrap/rewrap.
                            //
                            // On error `new_plan` is left in an unspecified
                            // state (see `rewrite_plan_in_place`); the result
                            // handling below discards it, restoring `prev_plan`
                            // when `skip_failed_rules` is set or propagating
                            // the error otherwise.
                            rewrite_plan_in_place(&mut new_plan, apply_order, rule.as_ref(), config)
                                .map(|transformed| {
                                    Transformed::new_transformed(
                                        std::mem::take(&mut new_plan),
                                        transformed,
                                    )
                                })
                        }
                    }
                    // rule handles recursion itself
                    None => rule.rewrite(new_plan, config),
                }
                .and_then(|tnr| {
                    // run checks optimizer invariant checks, per optimizer rule applied
                    assert_valid_optimization(&tnr.data, &starting_schema).map_err(|e| {
                        e.context(format!(
                            "Check optimizer-specific invariants after optimizer rule: {}",
                            rule.name()
                        ))
                    })?;

                    // run LP invariant checks only in debug mode for performance reasons
                    #[cfg(debug_assertions)]
                    tnr.data.check_invariants(InvariantLevel::Executable).map_err(|e| {
                        e.context(format!(
                            "Invalid (non-executable) plan after Optimizer rule: {}",
                            rule.name()
                        ))
                    })?;

                    Ok(tnr)
                });

                // Handle results
                match (result, prev_plan) {
                    // OptimizerRule was successful
                    (Ok(Transformed { data, transformed, .. }), _) => {
                        new_plan = data;
                        observer(&new_plan, rule.as_ref());
                        if transformed {
                            has_subqueries = plan_has_subqueries(&new_plan);
                        }
                    }
                    // OptimizerRule was unsuccessful, but skipped failed rules is on
                    // so use the previous plan
                    (Err(_), Some(orig_plan)) => {
                        // A rule that fails is a defect of the rule; the plan stays as it was.
                        new_plan = orig_plan;
                    }
                    // OptimizerRule was unsuccessful, but skipped failed rules is off, return error
                    (Err(e), None) => {
                        return Err(e.context(format!("Optimizer rule '{}' failed", rule.name())));
                    }
                }
            }

            // HashSet::insert returns, whether the value was newly inserted.
            let plan_is_fresh = previous_plans.insert(LogicalPlanSignature::new(&new_plan));
            if !plan_is_fresh {
                // plan did not change, so no need to continue trying to optimize
                break;
            }
            i += 1;
        }

        // verify that the optimizer passes only mutated what was permitted.
        assert_valid_optimization(&new_plan, &starting_schema)
            .map_err(|e| e.context("Check optimizer-specific invariants after all passes"))?;

        // verify LP is valid, after the last optimizer pass.
        new_plan
            .check_invariants(InvariantLevel::Executable)
            .map_err(|e| e.context("Invalid (non-executable) plan after LP Optimizers"))?;

        Ok(new_plan)
    }
}

/// These are invariants which should hold true before and after [`LogicalPlan`] optimization.
///
/// This differs from [`LogicalPlan::check_invariants`], which addresses if a singular
/// LogicalPlan is valid. Instead, this address if the optimization was valid based upon permitted changes.
fn assert_valid_optimization(plan: &LogicalPlan, prev_schema: &Rc<DFSchema>) -> Result<()> {
    // verify invariant: optimizer passes should not change the schema if the schema can't be cast from the previous schema.
    // Refer to
    assert_expected_schema(prev_schema, plan)?;

    Ok(())
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use teseladb_columns::datatypes::Metadata;

    use crate::common::error::_plan_err as plan_err;
    use crate::common::tree_node::Transformed;
    use crate::common::{Column, DFSchema, DFSchemaRef, Result, SqlError};
    use crate::expr::logical_plan::EmptyRelation;
    use crate::expr::{Expr, JoinType, LogicalPlan, LogicalPlanBuilder, Projection, col, lit};
    use teseladb_sqltest::assert_contains;

    use crate::optimizer::optimizer::Optimizer;
    use crate::optimizer::test::{test_table_scan, test_table_scan_with_name};
    use crate::optimizer::{OptimizerConfig, OptimizerContext, OptimizerRule};

    use super::ApplyOrder;

    #[test]
    fn skip_failing_rule() {
        let opt = Optimizer::with_rules(vec![Rc::new(BadRule {})]);
        let config = OptimizerContext::new().with_skip_failing_rules(true);
        let plan = LogicalPlan::EmptyRelation(EmptyRelation {
            produce_one_row: false,
            schema: Rc::new(DFSchema::empty()),
        });
        opt.optimize(plan, &config, &observe).unwrap();
    }

    #[test]
    fn no_skip_failing_rule() {
        let opt = Optimizer::with_rules(vec![Rc::new(BadRule {})]);
        let config = OptimizerContext::new().with_skip_failing_rules(false);
        let plan = LogicalPlan::EmptyRelation(EmptyRelation {
            produce_one_row: false,
            schema: Rc::new(DFSchema::empty()),
        });
        let err = opt.optimize(plan, &config, &observe).unwrap_err();
        assert_eq!(
            "Optimizer rule 'bad rule' failed\ncaused by\n\
            Error during planning: rule failed",
            err.strip_backtrace()
        );
    }

    #[test]
    fn generate_different_schema() {
        let opt = Optimizer::with_rules(vec![Rc::new(GetTableScanRule {})]);
        let config = OptimizerContext::new().with_skip_failing_rules(false);
        let plan = LogicalPlan::EmptyRelation(EmptyRelation {
            produce_one_row: false,
            schema: Rc::new(DFSchema::empty()),
        });
        let err = opt.optimize(plan, &config, &observe).unwrap_err();

        // Simplify assert to check the error message contains the expected message
        assert_contains!(
            err.strip_backtrace(),
            "Failed due to a difference in schemas: original schema: DFSchema"
        );
    }

    #[test]
    fn skip_generate_different_schema() {
        let opt = Optimizer::with_rules(vec![Rc::new(GetTableScanRule {})]);
        let config = OptimizerContext::new().with_skip_failing_rules(true);
        let plan = LogicalPlan::EmptyRelation(EmptyRelation {
            produce_one_row: false,
            schema: Rc::new(DFSchema::empty()),
        });
        opt.optimize(plan, &config, &observe).unwrap();
    }

    #[test]
    fn generate_same_schema_different_metadata() -> Result<()> {
        // if the plan creates more metadata than previously (because
        // some wrapping functions are removed, etc) do not error
        let opt = Optimizer::with_rules(vec![Rc::new(GetTableScanRule {})]);
        let config = OptimizerContext::new().with_skip_failing_rules(false);

        let input = Rc::new(test_table_scan()?);
        let input_schema = Rc::clone(input.schema());

        let plan = LogicalPlan::Projection(Projection::try_new_with_schema(
            vec![col("a"), col("b"), col("c")],
            input,
            add_metadata_to_fields(input_schema.as_ref()),
        )?);

        // optimizing should be ok, but the schema will have changed  (no metadata)
        assert_ne!(plan.schema().as_ref(), input_schema.as_ref());
        let optimized_plan = opt.optimize(plan, &config, &observe)?;
        // metadata was removed
        assert_eq!(optimized_plan.schema().as_ref(), input_schema.as_ref());
        Ok(())
    }

    #[test]
    fn in_place_rewrite_recomputes_parent_schema_when_child_schema_changes() -> Result<()> {
        let left = LogicalPlanBuilder::from(test_table_scan_with_name("left")?)
            .project(vec![col("left.a"), col("left.b"), col("left.c")])?
            .build()?;
        let right = LogicalPlanBuilder::from(test_table_scan_with_name("right")?)
            .project(vec![col("right.a"), col("right.b"), col("right.c")])?
            .build()?;
        let mut plan = LogicalPlanBuilder::from(left)
            .join_on(right, JoinType::Inner, [col("left.a").eq(col("right.a"))])?
            .build()?;

        assert_eq!(plan.schema().fields().len(), 6);

        let changed = super::rewrite_plan_in_place(
            &mut plan,
            ApplyOrder::TopDown,
            &KeepOnlyAProjectionRule {},
            &OptimizerContext::new(),
        )?;

        assert!(changed);
        assert_eq!(plan.schema().fields().len(), 2);
        assert!(plan.schema().has_column_with_unqualified_name("a"));
        Ok(())
    }

    #[test]
    fn optimizer_detects_plan_equal_to_the_initial() -> Result<()> {
        // Run a goofy optimizer, which rotates projection columns
        // [1, 2, 3] -> [2, 3, 1] -> [3, 1, 2] -> [1, 2, 3]

        let opt = Optimizer::with_rules(vec![Rc::new(RotateProjectionRule::new(false))]);
        let config = OptimizerContext::new().with_max_passes(16);

        let initial_plan = LogicalPlanBuilder::empty(false)
            .project([lit(1), lit(2), lit(3)])?
            .project([lit(100)])? // to not trigger changed schema error
            .build()?;

        let mut plans: Vec<LogicalPlan> = Vec::new();
        let final_plan =
            opt.optimize(initial_plan.clone(), &config, |p, _| plans.push(p.clone()))?;

        // initial_plan is not observed, so we have 3 plans
        assert_eq!(3, plans.len());

        // we got again the initial_plan with [1, 2, 3]
        assert_eq!(initial_plan, final_plan);

        Ok(())
    }

    #[test]
    fn optimizer_detects_plan_equal_to_a_non_initial() -> Result<()> {
        // Run a goofy optimizer, which reverses and rotates projection columns
        // [1, 2, 3] -> [3, 2, 1] -> [2, 1, 3] -> [1, 3, 2] -> [3, 2, 1]

        let opt = Optimizer::with_rules(vec![Rc::new(RotateProjectionRule::new(true))]);
        let config = OptimizerContext::new().with_max_passes(16);

        let initial_plan = LogicalPlanBuilder::empty(false)
            .project([lit(1), lit(2), lit(3)])?
            .project([lit(100)])? // to not trigger changed schema error
            .build()?;

        let mut plans: Vec<LogicalPlan> = Vec::new();
        let final_plan = opt.optimize(initial_plan, &config, |p, _| plans.push(p.clone()))?;

        // initial_plan is not observed, so we have 4 plans
        assert_eq!(4, plans.len());

        // we got again the plan with [3, 2, 1]
        assert_eq!(plans[0], final_plan);

        Ok(())
    }

    fn add_metadata_to_fields(schema: &DFSchema) -> DFSchemaRef {
        let new_fields = schema
            .iter()
            .enumerate()
            .map(|(i, (qualifier, field))| {
                let metadata = Metadata::new().with("key", format!("value {i}"));

                let new_arrow_field = field.as_ref().clone().with_metadata(metadata);
                (qualifier.cloned(), Rc::new(new_arrow_field))
            })
            .collect::<Vec<_>>();

        let new_metadata = schema.metadata().clone();
        Rc::new(DFSchema::new_with_metadata(new_fields, new_metadata).unwrap())
    }

    fn observe(_plan: &LogicalPlan, _rule: &dyn OptimizerRule) {}

    #[derive(Default, Debug)]
    struct BadRule {}

    impl OptimizerRule for BadRule {
        fn name(&self) -> &str {
            "bad rule"
        }

        fn rewrite(
            &self,
            _plan: LogicalPlan,
            _config: &dyn OptimizerConfig,
        ) -> Result<Transformed<LogicalPlan>, SqlError> {
            plan_err!("rule failed")
        }
    }

    /// Replaces whatever plan with a single table scan
    #[derive(Default, Debug)]
    struct GetTableScanRule {}

    impl OptimizerRule for GetTableScanRule {
        fn name(&self) -> &str {
            "get table_scan rule"
        }

        fn rewrite(
            &self,
            _plan: LogicalPlan,
            _config: &dyn OptimizerConfig,
        ) -> Result<Transformed<LogicalPlan>> {
            let table_scan = test_table_scan()?;
            Ok(Transformed::yes(LogicalPlanBuilder::from(table_scan).build()?))
        }
    }

    #[derive(Default, Debug)]
    struct KeepOnlyAProjectionRule {}

    impl OptimizerRule for KeepOnlyAProjectionRule {
        fn name(&self) -> &str {
            "keep_only_a_projection"
        }

        fn apply_order(&self) -> Option<ApplyOrder> {
            Some(ApplyOrder::TopDown)
        }

        fn rewrite(
            &self,
            plan: LogicalPlan,
            _config: &dyn OptimizerConfig,
        ) -> Result<Transformed<LogicalPlan>> {
            let LogicalPlan::Projection(projection) = plan else {
                return Ok(Transformed::no(plan));
            };

            let expr = Expr::from(Column::from(projection.schema.qualified_field(0)));

            Ok(Transformed::yes(LogicalPlan::Projection(Projection::try_new(
                vec![expr],
                Rc::clone(&projection.input),
            )?)))
        }
    }

    /// A goofy rule doing rotation of columns in all projections.
    ///
    /// Useful to test cycle detection.
    #[derive(Default, Debug)]
    struct RotateProjectionRule {
        // reverse exprs instead of rotating on the first pass
        reverse_on_first_pass: Cell<bool>,
    }

    impl RotateProjectionRule {
        fn new(reverse_on_first_pass: bool) -> Self {
            Self { reverse_on_first_pass: Cell::new(reverse_on_first_pass) }
        }
    }

    impl OptimizerRule for RotateProjectionRule {
        fn name(&self) -> &str {
            "rotate_projection"
        }

        fn apply_order(&self) -> Option<ApplyOrder> {
            Some(ApplyOrder::TopDown)
        }

        fn rewrite(
            &self,
            plan: LogicalPlan,
            _config: &dyn OptimizerConfig,
        ) -> Result<Transformed<LogicalPlan>> {
            let projection = match plan {
                LogicalPlan::Projection(p) if p.expr.len() >= 2 => p,
                _ => return Ok(Transformed::no(plan)),
            };

            let mut exprs = projection.expr.clone();

            if self.reverse_on_first_pass.replace(false) {
                exprs.reverse();
            } else {
                exprs.rotate_left(1);
            }

            Ok(Transformed::yes(LogicalPlan::Projection(Projection::try_new(
                exprs,
                Rc::clone(&projection.input),
            )?)))
        }
    }
}
