//! A limit's rows carried down the plan it reads: under the projections, into a `DISTINCT` aggregation, into a
//! sort's top-k aggregation, and past the windows that need only rows before the limit.

use super::*;

/// The first node under the projections from `plan`, which keep its rows.
fn under_projections(mut plan: &mut PhysicalPlan) -> &mut PhysicalPlan {
    while matches!(plan.op, OperatorSpec::Projection { .. }) && plan.inputs.len() == 1 {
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
        if plan.inputs.len() != 1 {
            return;
        }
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
        if plan.inputs.len() != 1 {
            return;
        }
        plan = &mut plan.inputs[0];
    }
}
