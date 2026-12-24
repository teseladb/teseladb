//! The steps above the joins that are done in the other server: `GetForeignUpperPaths`.

use teseladb_rel_core::SqlResult;
use teseladb_rel_core::ids::pg_opfamily;
use teseladb_rel_nodes::{CmdType, JoinType, LimitOption, Node};
use teseladb_rel_plan::foreign::{ForeignCosts, ForeignPath, UpperExtra, foreign_path};
use teseladb_rel_plan::info::path::PathKind;
use teseladb_rel_plan::info::rel::{RelKind, UpperRel};
use teseladb_rel_plan::info::target::make_entry;
use teseladb_rel_plan::info::{Planner, RelId, Relids, RootId};
use teseladb_rel_plan::path::clausesel::{Within, clauselist_selectivity};
use teseladb_rel_plan::path::make::offer_in;
use teseladb_rel_plan::util::restrict::{RestrictPlace, make_restrictinfo, rinfos_cost};
use teseladb_rel_plan::util::var::{Pull, PullFlags, pull_var_clause};

use super::super::deparse::add_to_flat_tlist;
use super::super::deparse::{find_member_of_target, is_param, is_safe};
use super::super::info::{Info, Sides, change, info, keep, known};
use super::cost::{Extra, estimate};
use super::join::merge;

/// `GetForeignUpperPaths`
pub fn paths(
    p: &mut Planner<'_>,
    root: RootId,
    stage: UpperRel,
    (input, output): (RelId, RelId),
    extra: &UpperExtra,
) -> SqlResult<()> {
    let Some(below) = known(p, input).filter(|below| below.is_safe) else { return Ok(()) };
    if known(p, output).is_some() {
        return Ok(());
    }
    // It has one input, which is both of its sides.
    let sides =
        Sides { outer: input, inner: input, kind: JoinType::JoinInner, subquery: (false, false) };
    let mut kept = Info {
        stage: Some(stage),
        sides: Some(sides),
        table: below.table.clone(),
        server: below.server.clone(),
        user: below.user.clone(),
        ..Info::default()
    };
    merge(&mut kept, &below, None);
    keep(p, output, kept);
    match (stage, extra) {
        (UpperRel::GroupAgg, UpperExtra::Group(having)) => group(p, root, (input, output), having),
        (UpperRel::GroupAgg, _) => group(p, root, (input, output), &[]),
        (UpperRel::Ordered, _) => order(p, root, (input, output), &below),
        (UpperRel::Final, UpperExtra::Final { limit_needed, limit_tuples, count, offset }) => {
            let extra = Extra {
                has_limit: *limit_needed,
                limit_tuples: *limit_tuples,
                count: *count,
                offset: *offset,
                ..Extra::default()
            };
            last(p, root, (input, output), extra)
        }
        _ => Ok(()),
    }
}

/// `add_foreign_grouping_paths`
fn group(
    p: &mut Planner<'_>,
    root: RootId,
    (input, output): (RelId, RelId),
    having: &[Node],
) -> SqlResult<()> {
    let r = &p.st[root];
    let q = &r.parse;
    let has_groups = !q.group_clause.is_empty() || !q.grouping_sets.is_empty();
    if !has_groups && !q.has_aggs && !r.has_having_qual {
        return Ok(());
    }
    if !can_group(p, root, (input, output), having)? {
        return Ok(());
    }
    let kept = info(p, output)?;
    let local_conds_sel = clauselist_selectivity(p, root, &kept.local_conds, Within::SCAN)?;
    let local_conds_cost = rinfos_cost(p, root, &kept.local_conds)?;
    change(p, output, |info| {
        (info.local_conds_sel, info.local_conds_cost) = (local_conds_sel, local_conds_cost);
    })?;
    let e = estimate(p, root, output, &[], &[], None)?;
    change(p, output, |info| e.keep(info))?;
    let (costs, kept) = (e.costs(Vec::new()), ForeignPath::default());
    let path = foreign_path(p, root, output, None, costs, &Relids::new(), kept)?;
    offer_in(p.st, output, path);
    Ok(())
}

/// Whether an expression can be a column of what comes: what is sent as a parameter would be taken for it.
fn can_come(p: &mut Planner<'_>, rel: RelId, expr: &Node) -> SqlResult<bool> {
    Ok(is_safe(p, rel, expr)? && !is_param(p, rel, expr)?)
}

const WITH_AGGREGATES: PullFlags =
    PullFlags { aggregates: Pull::Include, windows: Pull::Refuse, placeholders: Pull::Refuse };

/// `foreign_grouping_ok`: whether the groups can be made there. It keeps what has to come of them.
fn can_group(
    p: &mut Planner<'_>,
    root: RootId,
    (input, output): (RelId, RelId),
    having: &[Node],
) -> SqlResult<bool> {
    let below = info(p, input)?;
    if !p.st[root].parse.grouping_sets.is_empty() || !below.local_conds.is_empty() {
        return Ok(false);
    }
    let clauses: Vec<u32> = p.st[root]
        .parse
        .group_clause
        .iter()
        .filter_map(|c| match c {
            Node::SortGroupClause(c) => Some(c.tle_sort_group_ref),
            _ => None,
        })
        .collect();
    let target = p.st[output].reltarget.clone();
    let mut tlist = Vec::new();
    for (at, expr) in target.exprs.iter().enumerate() {
        let of = target.sortgroupref(at);
        if of != 0 && clauses.contains(&of) {
            if !can_come(p, output, expr)? {
                return Ok(false);
            }
            // Two groups by the same expression are two columns.
            let mut entry = make_entry(expr.clone(), tlist.len() + 1, None, false);
            entry.ressortgroupref = of;
            tlist.push(entry.into());
        } else if can_come(p, output, expr)? {
            add_to_flat_tlist(&mut tlist, [expr.clone()]);
        } else {
            let found = pull_var_clause(expr, WITH_AGGREGATES)?;
            if !is_safe(p, output, &Node::List(found.clone()))? {
                return Ok(false);
            }
            // A column outside of an aggregate is of some group, and is already there.
            add_to_flat_tlist(&mut tlist, found.into_iter().filter(is_aggregate));
        }
    }
    let (mut there, mut here) = (Vec::new(), Vec::new());
    let place = RestrictPlace {
        is_pushed_down: true,
        security_level: p.st[root].qual_security_level,
        required_relids: Some(p.st[output].relids.clone()),
        ..RestrictPlace::default()
    };
    for expr in having {
        let rinfo = make_restrictinfo(p, root, expr.clone(), &place)?;
        if is_safe(p, output, expr)? {
            there.push(rinfo);
            continue;
        }
        here.push(rinfo);
    }
    for rinfo in &here {
        let found = pull_var_clause(&p.st[*rinfo].clause, WITH_AGGREGATES)?;
        for expr in found.into_iter().filter(is_aggregate) {
            if !is_safe(p, output, &expr)? {
                return Ok(false);
            }
            add_to_flat_tlist(&mut tlist, [expr]);
        }
    }
    change(p, output, |info| {
        (info.remote_conds, info.local_conds, info.grouped_tlist) = (there, here, tlist);
        info.is_safe = true;
        (info.retrieved_rows, info.rel_startup_cost, info.rel_total_cost) = (-1.0, -1.0, -1.0);
        info.name = format!("Aggregate on ({})", below.name);
    })?;
    Ok(true)
}

fn is_aggregate(expr: &Node) -> bool {
    matches!(expr, Node::Aggref(_))
}

/// `add_foreign_ordered_paths`
fn order(
    p: &mut Planner<'_>,
    root: RootId,
    (input, output): (RelId, RelId),
    below: &Info,
) -> SqlResult<()> {
    if p.st[root].parse.has_target_sr_fs {
        return Ok(());
    }
    if p.st[input].kind != RelKind::Upper {
        // The paths of the relation have already the order of the query.
        return change(p, output, |info| info.is_safe = below.order_is_safe);
    }
    let pathkeys = p.st[root].sort_pathkeys.clone();
    let kept = info(p, output)?;
    for key in &pathkeys {
        if p.st[key.ec].has_volatile
            || !kept.shippable.has(p.s, pg_opfamily::OPERATOR_FAMILY_RELATION_ID, key.opfamily)?
            || find_member_of_target(p, root, key.ec, input)?.is_none()
        {
            return Ok(());
        }
    }
    change(p, output, |info| info.is_safe = true)?;
    let target = p.st[root].upper_targets[UpperRel::Ordered as usize].clone();
    let extra = Extra { target: target.clone(), has_final_sort: true, ..Extra::default() };
    let e = estimate(p, root, input, &[], &pathkeys, Some(&extra))?;
    let kept = private(true, false);
    let path = foreign_path(p, root, input, target, e.costs(pathkeys), &Relids::new(), kept)?;
    offer_in(p.st, output, path);
    Ok(())
}

/// What the plan reads of the path: whether it has the order and the limit of the query.
fn private(has_final_sort: bool, has_limit: bool) -> ForeignPath {
    let private = vec![Node::Boolean(has_final_sort), Node::Boolean(has_limit)];
    ForeignPath { private, ..ForeignPath::default() }
}

/// The path of the input that already does all, when only the locks of its rows were left: it does not need to look at a row
/// again.
fn locked(p: &mut Planner<'_>, root: RootId, (input, output): (RelId, RelId)) -> SqlResult<()> {
    let found = p.st[input].pathlist.iter().copied().find(|id| {
        let path = &p.st[*id];
        let below = match path.kind {
            PathKind::Projection { subpath, .. } => &p.st[subpath],
            _ => path,
        };
        matches!(below.kind, PathKind::Foreign(_))
    });
    let Some(found) = found else { return Ok(()) };
    let path = p.st[found].clone();
    let costs = ForeignCosts {
        rows: path.rows,
        disabled_nodes: path.disabled_nodes,
        startup_cost: path.startup_cost,
        total_cost: path.total_cost,
        pathkeys: path.pathkeys,
    };
    let (target, kept) = (Some(path.target), ForeignPath::default());
    let path = foreign_path(p, root, path.parent, target, costs, &Relids::new(), kept)?;
    offer_in(p.st, output, path);
    change(p, output, |info| info.is_safe = true)
}

/// `add_foreign_final_paths`
fn last(
    p: &mut Planner<'_>,
    root: RootId,
    (mut input, output): (RelId, RelId),
    mut extra: Extra,
) -> SqlResult<()> {
    let q = &p.st[root].parse;
    if q.command_type != CmdType::CmdSelect
        || (q.row_marks.is_empty() && !extra.has_limit)
        || q.has_target_sr_fs
    {
        return Ok(());
    }
    if !extra.has_limit {
        return locked(p, root, (input, output));
    }
    let mut below = info(p, input)?;
    let mut pathkeys = Vec::new();
    if p.st[input].kind == RelKind::Upper && below.stage == Some(UpperRel::Ordered) {
        input = below.outer()?;
        below = info(p, input)?;
        extra.has_final_sort = true;
        pathkeys = p.st[root].sort_pathkeys.clone();
    }
    let q = &p.st[root].parse;
    // An older server does not know `WITH TIES`, and its version is not known here.
    if !below.local_conds.is_empty() || q.limit_option == LimitOption::LimitOptionWithTies {
        return Ok(());
    }
    let limits = [q.limit_offset.clone(), q.limit_count.clone()];
    for expr in limits.iter().flatten() {
        if !is_safe(p, input, expr)? {
            return Ok(());
        }
    }
    change(p, output, |info| info.is_safe = true)?;
    extra.target = p.st[root].upper_targets[UpperRel::Final as usize].clone();
    // Without a sort, what is known of the input is enough, and asking costs a round trip.
    let asks = below.use_remote_estimate;
    change(p, input, |info| info.use_remote_estimate = asks && extra.has_final_sort)?;
    let e = estimate(p, root, input, &[], &pathkeys, Some(&extra));
    change(p, input, |info| info.use_remote_estimate = asks)?;
    let (costs, kept) = (e?.costs(pathkeys), private(extra.has_final_sort, true));
    let path = foreign_path(p, root, input, extra.target, costs, &Relids::new(), kept)?;
    offer_in(p.st, output, path);
    Ok(())
}
