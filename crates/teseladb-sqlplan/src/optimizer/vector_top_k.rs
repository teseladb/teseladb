//! The rule `vector_top_k` (026 FR-053, contracts/sql-vector.md, «Top-k por el índice»): an `ORDER BY f(column,
//! constant) [ASC] LIMIT k` over a table becomes a search of the column's vector index on each range when all of this
//! holds:
//!
//! - `f` is the function of the index's similarity: `vec_cosine_distance` with `cosine`, `vec_l2_distance` with
//!   `euclidean` and `-vec_inner_product` (the operator `<#>`) with `dotProduct`;
//! - the column has a vector index its table's source describes (a `READY` one), and the other argument is a constant
//!   vector;
//! - the `WHERE` has only conditions on the index's `filter` fields, which become its prefilter;
//! - between the order and the scan there are only projections, filters and aliases: no aggregation, window, join,
//!   union nor limit;
//! - the session's `vector_index_scan` is on.
//!
//! The order and its limit stay where they were: a [`VectorSearch`] goes over the scan, and the order runs over the
//! rows it gives. Otherwise the statement runs as it was, its order computed exactly over every row.
//!
//! What it costs a statement without a vector distance: the rule's first check walks the plan once without changing
//! it, looking for an order with a limit, and gives the plan back as it was when there is none. Only an order with a
//! limit is looked at further, and one whose first key is not a distance is given up at that key.

use std::rc::Rc;

use crate::common::tree_node::{Transformed, TransformedResult, TreeNode, TreeNodeRecursion};
use crate::common::{Column, HashSet, Result, ScalarValue};
use crate::expr::expr::ScalarFunction;
use crate::expr::logical_plan::vector_search::{
    VEC_COSINE_DISTANCE, VEC_INNER_PRODUCT, VEC_L2_DISTANCE, VectorIndex, VectorSearch,
    VectorSimilarity,
};
use crate::expr::utils::split_conjunction;
use crate::expr::{Expr, Extension, LogicalPlan, Sort};
use crate::optimizer::optimizer::{OptimizerConfig, OptimizerRule};
use teseladb_columns::datatypes::DataType;

/// The most candidates the search of a range takes, and so the most rows an order may keep and still search the index:
/// the largest `numCandidates` of 011.
pub const MAX_CANDIDATES: usize = 10_000;

/// The candidates the search of a range takes for each row the order keeps when the session sets none
/// (`vector_candidates`): ten.
pub const CANDIDATES_PER_ROW: usize = 10;

/// The rule. See the module.
#[derive(Debug, Default)]
pub struct VectorTopK;

impl VectorTopK {
    /// The rule.
    pub fn new() -> Self {
        Self
    }
}

impl OptimizerRule for VectorTopK {
    fn name(&self) -> &str {
        "vector_top_k"
    }

    fn rewrite(
        &self,
        plan: LogicalPlan,
        config: &dyn OptimizerConfig,
    ) -> Result<Transformed<LogicalPlan>> {
        if !has_top_k(&plan)? {
            return Ok(Transformed::no(plan));
        }
        let options = config.options();
        if !options.optimizer.vector_index_scan {
            return Ok(Transformed::no(plan));
        }
        let wanted = options.optimizer.vector_candidates;
        plan.transform_down_with_subqueries(|node| {
            let LogicalPlan::Sort(sort) = &node else { return Ok(Transformed::no(node)) };
            match searched(sort, wanted)? {
                Some(input) => Ok(Transformed::yes(LogicalPlan::Sort(Sort {
                    expr: sort.expr.clone(),
                    input: Rc::new(input),
                    fetch: sort.fetch,
                }))),
                None => Ok(Transformed::no(node)),
            }
        })
    }
}

/// Whether `plan`, or a subquery of it, has an order with a limit.
fn has_top_k(plan: &LogicalPlan) -> Result<bool> {
    let mut found = false;
    plan.apply_with_subqueries(|node| {
        if matches!(node, LogicalPlan::Sort(Sort { fetch: Some(_), .. })) {
            found = true;
            return Ok(TreeNodeRecursion::Stop);
        }
        Ok(TreeNodeRecursion::Continue)
    })?;
    Ok(found)
}

/// The candidates of each range's search for an order that keeps `rows` rows, when the session asks for `wanted` (0
/// for none): between `rows` and [`MAX_CANDIDATES`], as `numCandidates` is.
pub fn candidates_for(rows: usize, wanted: usize) -> usize {
    let asked = if wanted == 0 { rows.saturating_mul(CANDIDATES_PER_ROW) } else { wanted };
    asked.clamp(rows, MAX_CANDIDATES.max(rows))
}

/// The input of `sort` with a [`VectorSearch`] over its scan, when the order can search the index; `None` otherwise.
fn searched(sort: &Sort, wanted: usize) -> Result<Option<LogicalPlan>> {
    let Some(k) = sort.fetch else { return Ok(None) };
    let [key] = sort.expr.as_slice() else { return Ok(None) };
    if !key.asc || key.nulls_first || k > MAX_CANDIDATES {
        return Ok(None);
    }
    // The distance first, then the conditions met on the way down, each over the columns of the node reached; and
    // the nodes passed, to put back over the search.
    // The planner may name the key with an alias: the expression is under it.
    let mut exprs = vec![key.expr.clone().unalias_nested().data];
    let mut path: Vec<&LogicalPlan> = Vec::new();
    let mut node = sort.input.as_ref();
    let scan = loop {
        let below = match node {
            LogicalPlan::Projection(projection) => {
                let Some(under) = through(exprs, node, |index| {
                    projection.expr.get(index).map(|expr| expr.clone().unalias_nested().data)
                }) else {
                    return Ok(None);
                };
                exprs = under;
                projection.input.as_ref()
            }
            LogicalPlan::SubqueryAlias(alias) => {
                let columns = alias.input.schema().columns();
                let Some(under) =
                    through(exprs, node, |index| columns.get(index).cloned().map(Expr::Column))
                else {
                    return Ok(None);
                };
                exprs = under;
                alias.input.as_ref()
            }
            LogicalPlan::Filter(filter) => {
                exprs.extend(split_conjunction(&filter.predicate).into_iter().cloned());
                filter.input.as_ref()
            }
            LogicalPlan::TableScan(scan) => break scan,
            _ => return Ok(None),
        };
        path.push(node);
        node = below;
    };
    if scan.fetch.is_some() || scan.skip.is_some() {
        return Ok(None);
    }
    let indexes = scan.source.vector_indexes();
    if indexes.is_empty() {
        return Ok(None);
    }
    let mut exprs = exprs.into_iter();
    let Some(distance) = exprs.next() else { return Ok(None) };
    let Some((similarity, column, query)) = distance_of(&distance) else { return Ok(None) };
    let Some(index) =
        indexes.iter().find(|index| index.path == column.name && index.similarity == similarity)
    else {
        return Ok(None);
    };
    // A condition the scan was given is also in the filter over it when the table may let more through: once each.
    let mut prefilter: Vec<Expr> = exprs.collect();
    for condition in &scan.filters {
        if !prefilter.contains(condition) {
            prefilter.push(condition.clone());
        }
    }
    if !prefilter.iter().all(|condition| on_filter_fields(condition, index)) {
        return Ok(None);
    }
    let search = VectorSearch {
        input: Rc::new(LogicalPlan::TableScan(scan.clone())),
        index: index.clone(),
        distance,
        query,
        prefilter,
        k,
        candidates: candidates_for(k, wanted),
    };
    let mut plan = LogicalPlan::Extension(Extension { node: Rc::new(search) });
    for above in path.into_iter().rev() {
        plan = above.with_new_exprs(above.expressions(), vec![plan])?;
    }
    Ok(Some(plan))
}

/// `exprs`, over the columns of `node`, over the columns of its input: each column becomes what `below` gives for its
/// place in `node`'s schema. `None` when a column has no place or no expression.
fn through(
    exprs: Vec<Expr>,
    node: &LogicalPlan,
    below: impl Fn(usize) -> Option<Expr>,
) -> Option<Vec<Expr>> {
    let schema = node.schema();
    exprs
        .into_iter()
        .map(|expr| {
            expr.transform_up(|e| match e {
                Expr::Column(column) => {
                    let index = schema.index_of_column(&column)?;
                    match below(index) {
                        Some(expr) => Ok(Transformed::yes(expr)),
                        None => Err(crate::common::SqlError::Plan(format!(
                            "no expression gives {column}"
                        ))),
                    }
                }
                other => Ok(Transformed::no(other)),
            })
            .data()
            .ok()
        })
        .collect()
}

/// The similarity, the column and the query of a distance between a column and a constant vector, in either order;
/// `None` for any other expression.
fn distance_of(expr: &Expr) -> Option<(VectorSimilarity, Column, ScalarValue)> {
    let (similarity, function) = match expr {
        Expr::Negative(inner) => match inner.as_ref() {
            Expr::ScalarFunction(f) if f.func.name() == VEC_INNER_PRODUCT => {
                (VectorSimilarity::DotProduct, f)
            }
            _ => return None,
        },
        Expr::ScalarFunction(f) if f.func.name() == VEC_COSINE_DISTANCE => {
            (VectorSimilarity::Cosine, f)
        }
        Expr::ScalarFunction(f) if f.func.name() == VEC_L2_DISTANCE => {
            (VectorSimilarity::Euclidean, f)
        }
        _ => return None,
    };
    let (column, query) = column_and_constant(function)?;
    Some((similarity, column, query))
}

fn column_and_constant(function: &ScalarFunction) -> Option<(Column, ScalarValue)> {
    let (column, query) = match function.args.as_slice() {
        [Expr::Column(column), Expr::Literal(query, _)]
        | [Expr::Literal(query, _), Expr::Column(column)] => (column, query),
        _ => return None,
    };
    let vector = matches!(query.data_type(), DataType::FixedSizeList(..) | DataType::List(_));
    (vector && !query.is_null()).then(|| (column.clone(), query.clone()))
}

/// Whether `condition` may be a prefilter of `index`: it names only `filter` fields of the index, at least one, and
/// gives the same answer each time it is evaluated.
fn on_filter_fields(condition: &Expr, index: &VectorIndex) -> bool {
    let columns = condition.column_refs();
    let fields: HashSet<&str> = index.filters.iter().map(String::as_str).collect();
    !columns.is_empty()
        && !condition.is_volatile()
        && columns.iter().all(|column| fields.contains(column.name.as_str()))
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
