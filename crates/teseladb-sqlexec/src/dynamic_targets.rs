//! Where the dynamic filters of the coordinator's operators go (025 FR-052): the leaves whose fragments may drop the
//! rows a filter rules out.
//!
//! A top-k whose first key puts nulls last wants, once its heap is full, the rows worse than its worst row dropped
//! (a hash join sends its build side's bounds to the leaf of its probe side directly, [`crate::leaf`]). It wants a
//! column of its input, which is followed down through the operators the coordinator runs, as the original pushes its
//! dynamic filters down through its plan, to the leaves and keyed stages it comes from:
//!
//! - a filter and a sort without a limit keep the column where it is; a projection keeps the column it names alone;
//! - an aggregation keeps a key of its groups that is a column (a group ruled out gives no row);
//! - a join of any kind keeps the column on the side it comes from (a row ruled out on that side gives only rows
//!   with that value, or rows with a null there, which no join drops less than the original and no top-k with
//!   nulls last takes);
//! - a union keeps it in every input, and the scalar subqueries in their last input;
//! - a leaf whose rows the coordinator gathers whole, or the final half of an aggregation over a leaf by a group key,
//!   gives the filter to the leaf's fragments, on the column of what they send; a keyed stage gives it to the
//!   fragments of the input the column comes from.
//!
//! Anything else (a limit, a top-k, a window, an expansion of grouping sets, an expression that is not a column, a
//! column whose name repeats in what the fragments send) stops it: the filter then reaches fewer rows, never more.

use std::rc::Rc;

use teseladb_columns::datatypes::Schema;
use teseladb_columns::schema::SortOptions;

use crate::join::{BoundsSink, JoinType, KeyBounds};
use crate::keyed::{KeyedCut, KeyedInput};
use crate::leaf::LeafCut;
use crate::physical_expr::PhysicalExpr;
use crate::physical_expr::expressions::Column;
use crate::physical_planner::{OperatorSpec, PhysicalPlan};

/// A column of a node's output whose rows an operator above it wants a dynamic filter to drop: `tag` names the
/// filter (a key of a hash join, the first key of a top-k), `column` is the column at this node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Want {
    /// The filter.
    pub tag: usize,
    /// The column at this node.
    pub column: usize,
}

/// Where a filter reaches: the fragments behind `sink`, on the column `column` of what they send.
#[derive(Debug, Clone)]
pub struct Target {
    /// The filter.
    pub tag: usize,
    /// The column of what the fragments send.
    pub column: String,
    /// Where its bounds go.
    pub sink: BoundsSink,
}

/// The column `expr` is, when it is one alone.
pub fn column_index(expr: &Rc<dyn PhysicalExpr>) -> Option<usize> {
    expr.downcast_ref::<Column>().map(Column::index)
}

/// The name of column `column` of `schema`, when no other column has it: the fragments find a filter's column by
/// its name.
pub fn unique_name(schema: &Schema, column: usize) -> Option<String> {
    let name = schema.fields().get(column)?.name().clone();
    (schema.index_of(&name).ok()? == column).then_some(name)
}

/// The input of a join of `kind` whose left side has `left_columns` columns that the join's column `column` comes
/// from, with its place there: semi and anti joins give the left columns alone.
pub fn join_side(kind: JoinType, left_columns: usize, column: usize) -> (usize, usize) {
    if matches!(kind, JoinType::Semi | JoinType::Anti) || column < left_columns {
        (0, column)
    } else {
        (1, column - left_columns)
    }
}

/// The wants of each input of `plan`, an operator the coordinator runs, from the wants `wants` of its output.
pub fn wants_of_inputs(plan: &PhysicalPlan, wants: &[Want]) -> Vec<Vec<Want>> {
    let mut below: Vec<Vec<Want>> = vec![Vec::new(); plan.inputs.len()];
    if wants.is_empty() || below.is_empty() {
        return below;
    }
    let mut each = |input: usize, want: Want, column: Option<usize>| {
        if let (Some(slot), Some(column)) = (below.get_mut(input), column) {
            slot.push(Want { tag: want.tag, column });
        }
    };
    for &want in wants {
        match &plan.op {
            OperatorSpec::Filter { .. } | OperatorSpec::Sort { fetch: None, .. } => {
                each(0, want, Some(want.column));
            }
            OperatorSpec::Projection { exprs } => {
                each(0, want, exprs.get(want.column).and_then(|(expr, _)| column_index(expr)));
            }
            OperatorSpec::Aggregate(spec) if spec.limit.is_none() => {
                each(
                    0,
                    want,
                    spec.group_by.get(want.column).and_then(|(expr, _)| column_index(expr)),
                );
            }
            OperatorSpec::HashJoin(spec) => {
                let left = plan.inputs[0].schema.fields().len();
                let (input, column) = join_side(spec.kind, left, want.column);
                each(input, want, Some(column));
            }
            OperatorSpec::NestedLoopJoin { kind, .. } => {
                let left = plan.inputs[0].schema.fields().len();
                let (input, column) = join_side(*kind, left, want.column);
                each(input, want, Some(column));
            }
            OperatorSpec::Union => {
                for input in 0..plan.inputs.len() {
                    each(input, want, Some(want.column));
                }
            }
            OperatorSpec::ScalarSubqueries { .. } => {
                each(plan.inputs.len() - 1, want, Some(want.column));
            }
            _ => {}
        }
    }
    below
}

/// The filters of `wants` the fragments of the leaf `cut` may apply to what they send, by tag and column name: those
/// of a leaf gathered whole, and those on a group key of the final half of an aggregation over it.
pub fn leaf_targets(cut: &LeafCut, wants: &[Want]) -> Vec<(usize, String)> {
    wants
        .iter()
        .filter_map(|want| {
            let column = match &cut.above {
                None => want.column,
                Some(OperatorSpec::Aggregate(spec)) if spec.limit.is_none() => {
                    column_index(&spec.group_by.get(want.column)?.0)?
                }
                Some(_) => return None,
            };
            Some((want.tag, unique_name(&cut.schema, column)?))
        })
        .collect()
}

/// The filters of `wants` the fragments of the inputs of the keyed stage `cut` may apply to what they send, by input,
/// tag and column name. The wants name columns of what the stage's partitions send: those of its operator only when
/// no chain of steps runs after it (a projection there reorders or computes the columns), so a stage with a chain
/// gives none.
pub fn keyed_targets(cut: &KeyedCut, wants: &[Want]) -> Vec<(usize, usize, String)> {
    if !cut.stage.post.is_empty() {
        return Vec::new();
    }
    wants
        .iter()
        .filter_map(|want| {
            let (input, column) = match &cut.operator {
                OperatorSpec::Aggregate(spec) if spec.limit.is_none() => {
                    (0, column_index(&spec.group_by.get(want.column)?.0)?)
                }
                OperatorSpec::HashJoin(spec) => {
                    let left = match cut.inputs.first()? {
                        KeyedInput::Leaf(leaf) => leaf.schema.fields().len(),
                        KeyedInput::Stage(stage) => stage.schema.fields().len(),
                    };
                    join_side(spec.kind, left, want.column)
                }
                _ => return None,
            };
            // Only a leaf's fragments take filters: an input another keyed stage feeds gets none.
            let KeyedInput::Leaf(leaf) = cut.inputs.get(input)? else { return None };
            Some((input, want.tag, unique_name(&leaf.schema, column)?))
        })
        .collect()
}

/// The column a top-k by `exprs` sends its threshold on, and whether it orders it descending: its first key, when it
/// is a column and puts nulls last (a row with a null key then never enters a full heap). With nulls first a null
/// row could still enter, and a bound would drop it.
pub fn top_k_column(
    exprs: &[teseladb_sqlplan::physical_common::sort_expr::PhysicalSortExpr],
) -> Option<(usize, bool)> {
    let first = exprs.first()?;
    let SortOptions { descending, nulls_first } = first.options;
    if nulls_first {
        return None;
    }
    Some((column_index(&first.expr)?, descending))
}

/// The sink of an operator whose filter number `key` (a key of its join, 0 for a top-k) reaches each target of
/// `targets`, given as (key, target): each target gets the bounds of its key, named by its own column.
pub fn fan_out(targets: Vec<(usize, Target)>) -> BoundsSink {
    BoundsSink(Rc::new(move |bounds: &[KeyBounds]| {
        for (key, target) in &targets {
            let Some(each) = bounds.get(*key) else { continue };
            let named = KeyBounds { column: target.column.clone(), ..each.clone() };
            (target.sink.0)(std::slice::from_ref(&named));
        }
    }))
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use std::cell::RefCell;

    use teseladb_columns::datatypes::{DataType, Field};
    use teseladb_sqlplan::common::ScalarValue;

    use super::*;

    #[test]
    fn a_column_of_a_join_comes_from_the_side_it_names() {
        assert_eq!(join_side(JoinType::Inner, 3, 1), (0, 1));
        assert_eq!(join_side(JoinType::Inner, 3, 4), (1, 1));
        assert_eq!(join_side(JoinType::Full, 2, 2), (1, 0));
        assert_eq!(join_side(JoinType::Semi, 3, 2), (0, 2));
        assert_eq!(join_side(JoinType::Anti, 3, 1), (0, 1));
    }

    #[test]
    fn a_name_that_repeats_names_no_column_a_filter_can_find() {
        let schema = Schema::new(vec![
            Field::new("k", DataType::Int64, true),
            Field::new("v", DataType::Int64, true),
            Field::new("k", DataType::Int64, true),
        ]);
        assert_eq!(unique_name(&schema, 1), Some("v".to_owned()));
        assert_eq!(unique_name(&schema, 0), Some("k".to_owned()));
        assert_eq!(unique_name(&schema, 2), None);
        assert_eq!(unique_name(&schema, 3), None);
    }

    #[test]
    fn each_target_gets_the_bounds_of_its_key_by_its_own_column() {
        let got: Rc<RefCell<Vec<KeyBounds>>> = Rc::default();
        let sink = |into: Rc<RefCell<Vec<KeyBounds>>>| {
            BoundsSink(Rc::new(move |bounds: &[KeyBounds]| {
                into.borrow_mut().extend_from_slice(bounds)
            }))
        };
        let target =
            |tag, column: &str| Target { tag, column: column.into(), sink: sink(Rc::clone(&got)) };
        let all = fan_out(vec![
            (1, target(7, "l_partkey")),
            (0, target(6, "o_orderkey")),
            (2, target(8, "x")),
        ]);
        let bounds = |column: &str, low: i64, high: i64| KeyBounds {
            column: column.into(),
            low: Some(ScalarValue::Int64(Some(low))),
            high: Some(ScalarValue::Int64(Some(high))),
            values: None,
        };
        (all.0)(&[bounds("a", 1, 2), bounds("b", 3, 4)]);
        assert_eq!(*got.borrow(), vec![bounds("l_partkey", 3, 4), bounds("o_orderkey", 1, 2)]);
    }

    #[test]
    fn a_top_k_sends_its_threshold_only_on_a_first_key_that_puts_nulls_last() {
        use teseladb_sqlplan::physical_common::sort_expr::PhysicalSortExpr;
        let schema = Schema::new(vec![Field::new("a", DataType::Int64, true)]);
        let by = |descending, nulls_first| {
            vec![PhysicalSortExpr {
                expr: crate::physical_expr::expressions::col("a", &schema).expect("a"),
                options: SortOptions { descending, nulls_first },
            }]
        };
        assert_eq!(top_k_column(&by(false, false)), Some((0, false)));
        assert_eq!(top_k_column(&by(true, false)), Some((0, true)));
        assert_eq!(top_k_column(&by(true, true)), None);
        assert_eq!(top_k_column(&by(false, true)), None);
        assert_eq!(top_k_column(&[]), None);
    }
}
