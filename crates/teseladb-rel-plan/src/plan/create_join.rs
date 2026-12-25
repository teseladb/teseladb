//! Translated from the joins of optimizer/plan/createplan.c of the reference (see NOTICE): the nodes that join the rows of two
//! others.

use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_rel_nodes::{
    CompareType, Exchange, Hash, HashJoin, Join, LookupJoin, Material, Memoize, MergeJoin,
    NestLoop, Node, OpExpr, Plan, RTEKind, TargetEntry,
};

use super::create::{
    SMALL, base, costs_of, gating_plan, inject_projection, path_tlist, plan_can_project, plan_of,
    recurse, targetlist,
};
use super::create_scan::{gating_quals, order_quals};
use super::create_sort::sort_for_merge;
use super::params::{replace_params, take_params_of};
use super::reparam::by_child;
use crate::distributed::{network, partial};
use crate::info::clause::PathKey;
use crate::info::path::{JoinPath, Path, PathKind};
use crate::info::target::{entry, make_entry};
use crate::info::{Planner, Relids, RinfoId, RootId, State};
use crate::path::cost_join::is_outer_join;
use crate::util::clauses::{commute, exec_params};
use crate::util::cost::cpu_operator_cost;
use crate::util::expr::expr_collation;
use crate::util::restrict::{extract_actual_clauses, extract_actual_join_clauses};

/// `create_join_plan`.
pub(super) fn join_plan(
    p: &mut Planner<'_>,
    root: RootId,
    path: &Path,
    join: &JoinPath,
) -> SqlResult<Node> {
    let node = match &path.kind {
        PathKind::Nest(_) => nestloop_plan(p, root, path, join)?,
        PathKind::Merge { .. } => mergejoin_plan(p, root, path, join)?,
        _ => hashjoin_plan(p, root, path, join)?,
    };
    let quals = order_quals(p, root, join.restrictinfo.clone())?;
    let gating = gating_quals(p.st, root, &quals);
    if gating.is_empty() { Ok(node) } else { gating_plan(p, root, path, node, gating) }
}

/// The node of a join without its sides, but for the conditions its own node looks at.
fn join_of(
    p: &mut Planner<'_>,
    root: RootId,
    path: &Path,
    join: &JoinPath,
    (tlist, own): (Vec<Node>, &[RinfoId]),
) -> SqlResult<Join> {
    let quals = order_quals(p, root, join.restrictinfo.clone())?;
    let (mut joinqual, mut others) = if is_outer_join(join.jointype) {
        extract_actual_join_clauses(p.st, &quals, &p.st[path.parent].relids)
    } else {
        (extract_actual_clauses(p.st, &quals, false), Vec::new())
    };
    joinqual.retain(|clause| own.iter().all(|r| p.st[*r].clause != *clause));
    if path.param_info.is_some() {
        replace_params(p, root, &mut joinqual)?;
        replace_params(p, root, &mut others)?;
    }
    Ok(Join {
        plan: Plan { qual: others, ..plan_of(path, tlist) },
        jointype: join.jointype,
        inner_unique: join.inner_unique,
        joinqual,
    })
}

fn with_sides(mut join: Join, outer: Node, inner: Node) -> Join {
    join.plan.lefttree = Some(outer);
    join.plan.righttree = Some(inner);
    join
}

/// `create_nestloop_plan`. Until the last pass a parameter is an entry with its number as reference, because what is given can
/// be a placeholder.
fn nestloop_plan(
    p: &mut Planner<'_>,
    root: RootId,
    path: &Path,
    join: &JoinPath,
) -> SqlResult<Node> {
    let tlist = path_tlist(p, root, path)?;
    let outer_rel = p.st[join.outer].parent;
    let inner = by_child(p, root, join.inner, outer_rel)?;
    let mut outer = recurse(p, root, join.outer, 0)?;
    // The inner side has the columns of the partition, and the placeholders say the whole tables they are worked out in.
    let left = p.st[outer_rel].known_as();
    let outside = p.st[root].cur_outer_rels.clone();
    p.st[root].cur_outer_rels = outside.union(&left);
    let inner = recurse(p, root, inner, 0)?;
    p.st[root].cur_outer_rels = outside.clone();
    let node = join_of(p, root, path, join, (tlist, &[]))?;
    let mut req_outer = path.req_outer();
    for relid in path.req_outer().iter() {
        if let Some(rel) = p.st[root].base_rel_opt(relid as i32) {
            req_outer = req_outer.union(&p.st[rel].top_parent_relids);
        }
    }
    let req_outer = req_outer.union(&outside.intersect(&p.st[root].outer_join_rels));
    let params = take_params_of(p, root, &left, &req_outer)?;
    let mut tlist = targetlist(&outer);
    let given = tlist.len();
    let mut is_safe = base(&mut outer)?.parallel_safe;
    let mut nest_params = Vec::with_capacity(params.len());
    for mut param in params {
        let there = |e: &TargetEntry| e.expr.as_ref() == Some(&param.paramval);
        let is_placeholder = matches!(param.paramval, Node::PlaceHolderVar(_));
        if is_placeholder && !tlist.iter().filter_map(entry).any(there) {
            if let Node::PlaceHolderVar(phv) = &mut param.paramval
                && let Some(expr) = &mut phv.phexpr
            {
                replace_params(p, root, std::slice::from_mut(expr))?;
            }
            is_safe = is_safe && partial::is_safe(p, root, std::slice::from_ref(&param.paramval))?;
            let resno = tlist.len() + 1;
            tlist.push(make_entry(param.paramval.clone(), resno, None, true).into());
        }
        let entry = TargetEntry {
            expr: Some(param.paramval),
            ressortgroupref: param.paramno as u32,
            ..TargetEntry::default()
        };
        nest_params.push(entry.into());
    }
    if tlist.len() > given {
        outer = change_targetlist(outer, tlist, is_safe)?;
    }
    let nest = NestLoop { join: with_sides(node, outer, inner), nest_params };
    if network::is_lookup(p.st, join.inner) {
        return Ok(LookupJoin { nest, batchrows: network::LOOKUP_ROWS }.into());
    }
    Ok(nest.into())
}

/// `change_plan_targetlist`. `is_safe` is whether a worker can work out the new columns.
fn change_targetlist(mut plan: Node, tlist: Vec<Node>, is_safe: bool) -> SqlResult<Node> {
    if !plan_can_project(&plan) {
        plan = inject_projection(plan, tlist)?;
    } else {
        base(&mut plan)?.targetlist = tlist;
    }
    base(&mut plan)?.parallel_safe &= is_safe;
    Ok(plan)
}

/// `get_switched_clauses`: the conditions with the outer side on the left.
fn switched(p: &mut Planner<'_>, clauses: &[RinfoId], outer: &Relids) -> SqlResult<Vec<OpExpr>> {
    let mut found = Vec::with_capacity(clauses.len());
    for rinfo in clauses.iter().copied() {
        let r = &mut p.st[rinfo];
        let Node::OpExpr(op) = &r.clause else {
            return Err(SqlError::internal("a condition of a join that is not an operator"));
        };
        let mut op = (**op).clone();
        r.outer_is_left = !r.right_relids.is_subset(outer);
        if !r.outer_is_left {
            commute(p.s, &mut op)?;
        }
        found.push(op);
    }
    Ok(found)
}

/// `create_mergejoin_plan`.
fn mergejoin_plan(
    p: &mut Planner<'_>,
    root: RootId,
    path: &Path,
    join: &JoinPath,
) -> SqlResult<Node> {
    let PathKind::Merge {
        clauses,
        outersortkeys,
        innersortkeys,
        outer_presorted_keys,
        skip_mark_restore,
        materialize_inner,
        ..
    } = &path.kind
    else {
        return Err(SqlError::internal("a path that is not of a merge join"));
    };
    let tlist = path_tlist(p, root, path)?;
    let small = |keys: &[PathKey]| if keys.is_empty() { 0 } else { SMALL };
    let mut outer = recurse(p, root, join.outer, small(outersortkeys))?;
    let mut inner = recurse(p, root, join.inner, small(innersortkeys))?;
    let node = join_of(p, root, path, join, (tlist, clauses))?;
    let left = p.st[p.st[join.outer].parent].relids.clone();
    let right = p.st[p.st[join.inner].parent].relids.clone();
    let switched = switched(p, clauses, &left)?;
    let mut outer_keys = p.st[join.outer].pathkeys.clone();
    if !outersortkeys.is_empty() {
        outer = sort_for_merge(p, root, outer, (outersortkeys, *outer_presorted_keys), &left)?;
        outer_keys.clone_from(outersortkeys);
    }
    let mut inner_keys = p.st[join.inner].pathkeys.clone();
    if !innersortkeys.is_empty() {
        inner = sort_for_merge(p, root, inner, (innersortkeys, 0), &right)?;
        inner_keys.clone_from(innersortkeys);
    }
    if *materialize_inner {
        let below = base(&mut inner)?;
        let mut plan = costs_of(below);
        plan.targetlist.clone_from(&below.targetlist);
        plan.total_cost += cpu_operator_cost(p.s) * plan.plan_rows;
        inner = Material { plan: Plan { lefttree: Some(inner), ..plan } }.into();
    }
    let mut merge = MergeJoin {
        join: with_sides(node, outer, inner),
        skip_mark_restore: *skip_mark_restore,
        mergeclauses: switched.into_iter().map(Node::from).collect(),
        ..MergeJoin::default()
    };
    for key in merge_keys(p.st, clauses, &outer_keys, &inner_keys)? {
        merge.merge_families.push(key.opfamily);
        merge.merge_collations.push(p.st[key.ec].collation);
        merge.merge_reversals.push(key.cmptype == CompareType::CompareGt);
        merge.merge_nulls_first.push(key.nulls_first);
    }
    Ok(merge.into())
}

/// The key of the outer side each condition of a merge goes with, once it is looked at that the inner side agrees.
fn merge_keys(
    st: &State,
    clauses: &[RinfoId],
    outer: &[PathKey],
    inner: &[PathKey],
) -> SqlResult<Vec<PathKey>> {
    let wrong =
        |side: &str| SqlError::internal(format!("{side} pathkeys do not match mergeclauses"));
    let mismatch = || SqlError::internal("left and right pathkeys do not match in mergejoin");
    let (mut next_outer, mut next_inner) = (outer.iter(), 0);
    let mut current: Option<&PathKey> = None;
    let mut found = Vec::with_capacity(clauses.len());
    for r in clauses.iter().map(|r| &st[*r]) {
        let classes =
            if r.outer_is_left { (r.left_ec, r.right_ec) } else { (r.right_ec, r.left_ec) };
        let same = |key: &PathKey, class| Some(key.ec) == class;
        if !current.is_some_and(|key| same(key, classes.0)) {
            current = next_outer.next();
        }
        let key = current.filter(|key| same(key, classes.0)).ok_or_else(|| wrong("outer"))?;
        let first = inner.get(next_inner).filter(|key| same(key, classes.1));
        let other = match first {
            Some(other) => {
                next_inner += 1;
                other
            }
            // It can be one that was used already.
            None => inner[..next_inner.min(inner.len())]
                .iter()
                .find(|key| same(key, classes.1))
                .ok_or_else(|| wrong("inner"))?,
        };
        let alike = key.opfamily == other.opfamily
            && st[key.ec].collation == st[other.ec].collation
            && (first.is_none()
                || (key.cmptype, key.nulls_first) == (other.cmptype, other.nulls_first));
        if !alike {
            return Err(mismatch());
        }
        found.push(*key);
    }
    Ok(found)
}

/// `create_hashjoin_plan`.
fn hashjoin_plan(
    p: &mut Planner<'_>,
    root: RootId,
    path: &Path,
    join: &JoinPath,
) -> SqlResult<Node> {
    let PathKind::Hash { clauses, num_batches, inner_rows_total, .. } = &path.kind else {
        return Err(SqlError::internal("a path that is not of a hash join"));
    };
    let tlist = path_tlist(p, root, path)?;
    let mut outer = recurse(p, root, join.outer, if *num_batches > 1 { SMALL } else { 0 })?;
    let mut inner = recurse(p, root, join.inner, SMALL)?;
    let node = join_of(p, root, path, join, (tlist, clauses))?;
    let left = p.st[p.st[join.outer].parent].relids.clone();
    let switched = switched(p, clauses, &left)?;
    // The rows of other nodes go to the workers by their keys, and each one makes the table of its own.
    let by_keys = path.parallel_aware && p.st.glob.network.is_there();
    if by_keys {
        outer = exchange(outer, &switched, false)?;
        inner = exchange(inner, &switched, true)?;
    }
    let below = base(&mut inner)?;
    let mut plan = costs_of(below);
    plan.targetlist.clone_from(&below.targetlist);
    plan.startup_cost = plan.total_cost;
    let mut hash = Hash { plan: Plan { lefttree: Some(inner), ..plan }, ..Hash::default() };
    if path.parallel_aware && !by_keys {
        hash.plan.parallel_aware = true;
        hash.rows_total = *inner_rows_total;
    }
    let mut hashjoin = HashJoin::default();
    if let [only] = &switched[..] {
        note_skew(p.st, root, only, &mut hash)?;
    }
    for op in &switched {
        let [left, right] = &op.args[..] else {
            return Err(SqlError::internal("a condition of a hash join without two sides"));
        };
        hashjoin.hashoperators.push(Node::OidItem(op.opno));
        hashjoin.hashcollations.push(Node::OidItem(op.inputcollid));
        hashjoin.hashkeys.push(left.clone());
        hash.hashkeys.push(right.clone());
    }
    hashjoin.hashclauses = switched.into_iter().map(Node::from).collect();
    hashjoin.join = with_sides(node, outer, hash.into());
    hashjoin.join.plan.parallel_aware &= !by_keys;
    Ok(hashjoin.into())
}

/// The node that sends the rows of a side of a join to the workers by its keys.
fn exchange(mut side: Node, clauses: &[OpExpr], isinner: bool) -> SqlResult<Node> {
    let below = base(&mut side)?;
    let targetlist = below.targetlist.clone();
    let plan = Plan { targetlist, ..costs_of(below) };
    let mut node = Exchange { plan, isinner, ..Exchange::default() };
    node.plan.lefttree = Some(side);
    for op in clauses {
        let key = op.args.get(usize::from(isinner));
        let missing = || SqlError::internal("a condition of a hash join without two sides");
        node.hashkeys.push(key.cloned().ok_or_else(missing)?);
        node.hashoperators.push(Node::OidItem(op.opno));
        node.hashcollations.push(Node::OidItem(op.inputcollid));
    }
    Ok(node.into())
}

/// The column whose most common values go apart, when there is one column alone and it is of a table.
fn note_skew(st: &State, root: RootId, op: &OpExpr, hash: &mut Hash) -> SqlResult<()> {
    let column = match op.args.first() {
        Some(Node::RelabelType(e)) => e.arg.as_ref(),
        column => column,
    };
    let Some(Node::Var(var)) = column else { return Ok(()) };
    let rte = st[root].rte(var.varno)?;
    if rte.rtekind == RTEKind::RteRelation {
        hash.skew_table = rte.relid;
        hash.skew_column = var.varattno;
        hash.skew_inherit = rte.inh;
    }
    Ok(())
}

/// `create_memoize_plan`.
pub(super) fn memoize_plan(
    p: &mut Planner<'_>,
    root: RootId,
    path: &Path,
    sub: Node,
) -> SqlResult<Node> {
    let PathKind::Memoize {
        hash_operators,
        param_exprs,
        singlerow,
        binary_mode,
        est_entries,
        est_calls,
        est_unique_keys,
        est_hit_ratio,
        ..
    } = &path.kind
    else {
        return Err(SqlError::internal("a path that is not of a memoize"));
    };
    let mut exprs = param_exprs.clone();
    replace_params(p, root, &mut exprs)?;
    let ids = |nodes: &[Node]| -> SqlResult<Relids> {
        Ok(exec_params(nodes)?.iter().map(|param| param.paramid as usize).collect())
    };
    let mut keyparamids = ids(&exprs)?.difference(&ids(param_exprs)?);
    if *binary_mode {
        for expr in param_exprs {
            if let Node::Param(_) = expr {
                keyparamids = keyparamids.union(&ids(std::slice::from_ref(expr))?);
            }
        }
    }
    let tlist = targetlist(&sub);
    Ok(Memoize {
        plan: Plan { lefttree: Some(sub), ..plan_of(path, tlist) },
        num_keys: exprs.len() as i32,
        hash_operators: hash_operators.clone(),
        collations: exprs.iter().map(expr_collation).collect::<SqlResult<_>>()?,
        param_exprs: exprs,
        singlerow: *singlerow,
        binary_mode: *binary_mode,
        est_entries: *est_entries,
        keyparamids,
        est_calls: *est_calls,
        est_unique_keys: *est_unique_keys,
        est_hit_ratio: *est_hit_ratio,
    }
    .into())
}
