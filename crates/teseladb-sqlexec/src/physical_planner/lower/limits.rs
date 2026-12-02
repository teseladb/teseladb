//! A limit's rows carried down the plan it reads: under the projections, into a `DISTINCT` aggregation, into a
//! sort's top-k aggregation, and past the windows that need only rows before the limit.
//!
//! These run on the plan the lowering just built, where a projection and a window always read one input (`node`
//! with `vec![input]`), so each steps to that input.

use super::*;

/// The first node under the projections from `plan`, which keep its rows.
fn under_projections(mut plan: &mut PhysicalPlan) -> &mut PhysicalPlan {
    while matches!(plan.op, OperatorSpec::Projection { .. }) {
        plan = &mut plan.inputs[0];
    }
    plan
}

/// The original's `LimitedDistinctAggregation`: an aggregation with groups and no aggregate under a limit that reads
/// `rows` rows, with only projections between, gives any `rows` of its groups and stops.
pub(super) fn limited_distinct(plan: &mut PhysicalPlan, rows: usize) {
    let plan = under_projections(plan);
    if let OperatorSpec::Aggregate(spec) = &mut plan.op
        && rows > 0
        && spec.aggregates.is_empty()
        && !spec.group_by.is_empty()
        && spec.mode == AggregateMode::Single
        && spec.limit.is_none()
    {
        spec.limit = Some(AggregateLimit::Distinct(rows));
        plan.rows = plan.rows.min(rows as u64);
    }
}

/// The original's `TopKAggregation`: a sort by one column that keeps `limit` rows, over projections that only rename
/// it, over an aggregation by one key whose single aggregate is that column, a `min` in ascending or a `max` in
/// descending order (or with no aggregate, a sort by the key), keeps `limit` groups. A `NULLS FIRST` order over an
/// argument with nulls is left alone: a group's first null would place it before the others.
pub(super) fn topk_aggregation(plan: &mut PhysicalPlan, exprs: &[PhysicalSortExpr], limit: usize) {
    let [sort] = exprs else { return };
    if limit == 0 || limit > TOP_K_MAX_ROWS {
        return;
    }
    let Some(column) = sort.expr.downcast_ref::<Column>() else { return };
    let mut index = column.index();
    let mut plan = plan;
    while let OperatorSpec::Projection { exprs } = &plan.op {
        let Some(source) = exprs.get(index).and_then(|(expr, _)| expr.downcast_ref::<Column>())
        else {
            return;
        };
        index = source.index();
        plan = &mut plan.inputs[0];
    }
    let OperatorSpec::Aggregate(spec) = &mut plan.op else { return };
    if spec.mode != AggregateMode::Single
        || spec.limit.is_some()
        || spec.group_by.len() != 1
        || spec.filters.iter().any(Option::is_some)
    {
        return;
    }
    let ordered = match spec.aggregates.as_slice() {
        [] => index == 0,
        [aggregate] => {
            let arguments = aggregate.expressions();
            let [argument] = arguments.as_slice() else { return };
            let fits = aggregate.get_minmax_desc().is_some_and(|(field, descending)| {
                descending == sort.options.descending
                    && argument
                        .data_type(&spec.input_schema)
                        .is_ok_and(|data_type| &data_type == field.data_type())
            }) && aggregate.order_bys().is_empty()
                // The partial half keeps the value as its state: one field of the same type.
                && aggregate.state_fields().is_ok_and(|fields| {
                    matches!(fields.as_slice(), [state] if state.data_type() == aggregate.field().data_type())
                })
                && !(sort.options.nulls_first
                    && argument.nullable(&spec.input_schema).unwrap_or(true));
            index == 1 && fits
        }
        _ => false,
    };
    if ordered {
        spec.limit = Some(AggregateLimit::TopK { limit, options: sort.options });
        plan.rows = plan.rows.min(limit as u64);
    }
}

/// How far past a limit the windows `exprs` read their input, as the original's `window_lookahead`: the rows the
/// limit must at least read and the rows past them; `None` when a frame or a function does not bound it.
fn window_lookahead(exprs: &[Rc<dyn WindowExpr>]) -> Option<(usize, usize)> {
    let (mut min_rows, mut relative, mut frame_end) = (0usize, 0usize, 0usize);
    for expr in exprs {
        let any = expr.as_any();
        if !any.is::<PlainAggregateWindowExpr>() && !any.is::<SlidingAggregateWindowExpr>() {
            let standard = any.downcast_ref::<StandardWindowExpr>()?;
            match standard.get_standard_func_expr().limit_effect() {
                LimitEffect::None => {}
                LimitEffect::Unknown => return None,
                LimitEffect::Relative(rows) => relative = relative.max(rows),
                LimitEffect::Absolute(rows) => min_rows = min_rows.max(rows),
            }
        }
        // Only a `ROWS` frame with a literal end bounds what a row reads ahead.
        let frame = expr.get_window_frame();
        if frame.units != WindowFrameUnits::Rows {
            return None;
        }
        let end = match &frame.end_bound {
            WindowFrameBound::Preceding(_) | WindowFrameBound::CurrentRow => 0,
            WindowFrameBound::Following(ScalarValue::UInt64(Some(rows))) => {
                usize::try_from(*rows).ok()?
            }
            _ => return None,
        };
        frame_end = frame_end.max(end);
    }
    Some((min_rows, frame_end.saturating_add(relative)))
}

/// The original's `LimitPushPastWindows`: a limit that reads `rows` rows over windows (with projections between)
/// needs of the sort under them only its first rows, those plus the rows the windows read ahead, so that sort keeps
/// only them. The window's input is sorted by its partitions and its order, so each output row depends only on the
/// rows before it and the few its frame and functions read ahead.
pub(super) fn limit_past_windows(plan: &mut PhysicalPlan, rows: usize) {
    let (mut limit, mut ahead, mut through_window) = (rows, 0usize, false);
    let mut plan = plan;
    loop {
        match &mut plan.op {
            OperatorSpec::Projection { .. } => {}
            OperatorSpec::Window(spec) => {
                let Some((min_rows, more)) = window_lookahead(&spec.exprs) else { return };
                limit = limit.max(min_rows);
                ahead = ahead.saturating_add(more);
                through_window = true;
            }
            OperatorSpec::Sort { fetch, .. } if through_window => {
                let wanted = limit.saturating_add(ahead);
                let kept = fetch.map_or(wanted, |existing| existing.min(wanted));
                *fetch = Some(kept);
                plan.rows = plan.rows.min(kept as u64);
                return;
            }
            _ => return,
        }
        plan = &mut plan.inputs[0];
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_columns::array::{ArrayRef, Int64Array};
    use teseladb_columns::compute::SortOptions;
    use teseladb_columns::datatypes::{DataType, Field, Schema};
    use teseladb_columns::record_batch::RecordBatch;

    use super::*;
    use crate::memory::MemoryCatalogue;
    use crate::stage::RangeInfo;

    fn catalogue() -> MemoryCatalogue {
        let schema = Rc::new(Schema::new(vec![
            Field::new("k", DataType::Int64, false),
            Field::new("v", DataType::Int64, true),
        ]));
        let k: ArrayRef = Rc::new(Int64Array::from_iter_values((0..40).map(|i| i % 7)));
        let v: ArrayRef =
            Rc::new(Int64Array::from_iter((0..40).map(|i| (i % 5 != 0).then_some(i))));
        let batch = RecordBatch::try_new(Rc::clone(&schema), vec![k, v]).expect("a batch");
        MemoryCatalogue::new().with_table(
            "t",
            schema,
            vec![batch],
            vec![RangeInfo { id: 1, node: 0, rows: 40 }],
        )
    }

    /// The plan of `sql` and the first aggregation in it.
    fn plan_of(sql: &str) -> PhysicalPlan {
        catalogue().physical(sql).unwrap_or_else(|e| panic!("{sql}: {e}"))
    }

    fn aggregate(plan: &mut PhysicalPlan) -> &mut PhysicalPlan {
        if matches!(plan.op, OperatorSpec::Aggregate(_)) {
            return plan;
        }
        aggregate(plan.inputs.first_mut().expect("an aggregation below"))
    }

    fn spec(plan: &mut PhysicalPlan) -> &mut AggregateSpec {
        match &mut aggregate(plan).op {
            OperatorSpec::Aggregate(spec) => spec,
            _ => unreachable!("an aggregation"),
        }
    }

    #[test]
    fn a_distinct_limit_bounds_only_a_single_aggregation_of_groups_without_aggregates_or_bound() {
        let groups = || plan_of("SELECT DISTINCT k FROM t");
        let mut plan = groups();
        limited_distinct(&mut plan, 3);
        assert_eq!(spec(&mut plan).limit, Some(AggregateLimit::Distinct(3)));
        // No rows, a partial half or a bound already there leave it as it is.
        let mut none = groups();
        limited_distinct(&mut none, 0);
        assert_eq!(spec(&mut none).limit, None);
        let mut partial = groups();
        spec(&mut partial).mode = AggregateMode::Partial;
        limited_distinct(&mut partial, 3);
        assert_eq!(spec(&mut partial).limit, None);
        let mut bounded = groups();
        spec(&mut bounded).limit = Some(AggregateLimit::Distinct(9));
        limited_distinct(&mut bounded, 3);
        assert_eq!(spec(&mut bounded).limit, Some(AggregateLimit::Distinct(9)));
        // Neither aggregates nor groups: a single row, not bounded by groups.
        let mut no_groups = groups();
        spec(&mut no_groups).group_by.clear();
        limited_distinct(&mut no_groups, 3);
        assert_eq!(spec(&mut no_groups).limit, None);
        // With an aggregate.
        let mut counted = plan_of("SELECT k, count(*) FROM t GROUP BY k");
        limited_distinct(&mut counted, 3);
        assert_eq!(spec(&mut counted).limit, None);
    }

    #[test]
    fn a_top_k_bounds_only_a_single_unbounded_aggregation_of_one_min_or_max() {
        let sort = |index: usize, descending: bool| PhysicalSortExpr {
            expr: Rc::new(Column::new("m", index)),
            options: SortOptions { descending, nulls_first: false },
        };
        let maximum = || plan_of("SELECT k, max(v) FROM t GROUP BY k");
        let bounded = |plan: &mut PhysicalPlan| spec(plan).limit.is_some();

        let mut plan = maximum();
        topk_aggregation(aggregate(&mut plan), &[sort(1, true)], 3);
        assert!(bounded(&mut plan));
        // No rows, or more than a top-k keeps.
        for limit in [0, TOP_K_MAX_ROWS + 1] {
            let mut plan = maximum();
            topk_aggregation(aggregate(&mut plan), &[sort(1, true)], limit);
            assert!(!bounded(&mut plan), "{limit}");
        }
        // A partial half, or a bound already there.
        let mut partial = maximum();
        spec(&mut partial).mode = AggregateMode::Partial;
        topk_aggregation(aggregate(&mut partial), &[sort(1, true)], 3);
        assert!(!bounded(&mut partial));
        let mut twice = maximum();
        spec(&mut twice).limit = Some(AggregateLimit::Distinct(9));
        topk_aggregation(aggregate(&mut twice), &[sort(1, true)], 3);
        assert_eq!(spec(&mut twice).limit, Some(AggregateLimit::Distinct(9)));
        // An aggregate of two arguments.
        let mut two = plan_of("SELECT k, corr(v, k) FROM t GROUP BY k");
        topk_aggregation(aggregate(&mut two), &[sort(1, true)], 3);
        assert!(!bounded(&mut two));
        // The order within a group means nothing to a maximum: it is dropped, and the top-k applies.
        let mut ordered = plan_of("SELECT k, max(v ORDER BY k) FROM t GROUP BY k");
        topk_aggregation(aggregate(&mut ordered), &[sort(1, true)], 3);
        assert!(bounded(&mut ordered));
        // NULLS FIRST over a value that may be null.
        let mut nulls_first = maximum();
        let first = PhysicalSortExpr {
            expr: Rc::new(Column::new("m", 1)),
            options: SortOptions { descending: true, nulls_first: true },
        };
        topk_aggregation(aggregate(&mut nulls_first), &[first], 3);
        assert!(!bounded(&mut nulls_first));
    }

    #[test]
    fn a_limit_past_windows_reaches_no_sort_through_another_operator() {
        // A limit over a filter of a window does not bound the sort under it.
        let sql = "SELECT * FROM (SELECT k, sum(v) OVER (ORDER BY k ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) AS s \
                   FROM t) WHERE s > 3";
        let mut plan = plan_of(sql);
        let before = plan.to_string();
        limit_past_windows(&mut plan, 2);
        assert_eq!(plan.to_string(), before);
    }
}
