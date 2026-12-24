//! Translated from the sorts of optimizer/plan/createplan.c of the reference (see NOTICE): which columns the rows are sorted by.

use teseladb_rel_core::{Oid, Session, SqlError, SqlResult};
use teseladb_rel_nodes::{CompareType, IncrementalSort, Node, Plan, Sort, Unique};

use super::create::{base, inject_projection, plan_can_project, plan_of, targetlist};
use super::params::replace_params;
use crate::info::clause::PathKey;
use crate::info::path::Path;
use crate::info::target::{entry, make_entry};
use crate::info::{EcId, EmId, Planner, Relids, RootId};
use crate::path::cost::{cost_incremental_sort, cost_sort};
use crate::path::equivclass::members_for;
use crate::util::opfamily::{EQUAL, GREATER, LESS};
use crate::util::typcache::opfamily_member;
use crate::util::var::{Pull, PullFlags, pull_var_clauses};

/// `make_unique_from_pathkeys`: the rows are in order, so that those that are equal in the first keys go together.
pub(super) fn unique_plan(
    p: &mut Planner<'_>,
    path: &Path,
    sub: Node,
    numkeys: usize,
) -> SqlResult<Node> {
    let tlist = targetlist(&sub);
    let mut unique = Unique {
        plan: Plan { lefttree: Some(sub), ..plan_of(path, tlist.clone()) },
        num_cols: numkeys as i32,
        ..Unique::default()
    };
    let relids = p.st[path.parent].relids.clone();
    for key in path.pathkeys.iter().take(numkeys) {
        let (column, of) = sort_column(p, key, &tlist, &relids)?.ok_or_else(missing)?;
        let op = key_operator(p.s, key, of, EQUAL)?;
        unique.uniq_col_idx.push(column);
        unique.uniq_operators.push(op);
        unique.uniq_collations.push(p.st[key.ec].collation);
    }
    Ok(unique.into())
}

fn missing() -> SqlError {
    SqlError::internal("could not find pathkey item to sort")
}

/// The operator of the family of a key that compares two values of a type.
pub(super) fn key_operator(
    s: &mut Session,
    key: &PathKey,
    of: Oid,
    strategy: i16,
) -> SqlResult<Oid> {
    let op = opfamily_member(s, key.opfamily, of, of, strategy)?;
    if op.is_valid() {
        return Ok(op);
    }
    Err(SqlError::internal(format!(
        "missing operator {strategy}({of},{of}) in opfamily {}",
        key.opfamily
    )))
}

/// `find_ec_member_matching_expr`: the member of a class an expression is.
pub(crate) fn member_of(p: &Planner<'_>, ec: EcId, expr: &Node, relids: &Relids) -> Option<EmId> {
    fn bare(mut node: &Node) -> &Node {
        while let Node::RelabelType(e) = node {
            let Some(arg) = &e.arg else { break };
            node = arg;
        }
        node
    }
    members_for(p, ec, relids).into_iter().find(|em| {
        let em = &p.st[*em];
        !em.is_const
            && (!em.is_child || em.relids.is_subset(relids))
            && bare(&em.expr) == bare(expr)
    })
}

/// The column of a target list with the value of a key, and the type it is compared as.
fn sort_column(
    p: &Planner<'_>,
    key: &PathKey,
    tlist: &[Node],
    relids: &Relids,
) -> SqlResult<Option<(i16, Oid)>> {
    let ec = &p.st[key.ec];
    if ec.has_volatile {
        // It has to be the same value that is given.
        let mut entries = tlist.iter().filter_map(entry);
        let found = entries.find(|e| e.ressortgroupref == ec.sortref && ec.sortref != 0);
        let member = ec.members.first().ok_or_else(missing)?;
        return Ok(Some((found.ok_or_else(missing)?.resno, p.st[*member].datatype)));
    }
    Ok(tlist.iter().filter_map(entry).find_map(|e| {
        let member = member_of(p, key.ec, e.expr.as_ref()?, relids)?;
        Some((e.resno, p.st[member].datatype))
    }))
}

/// `find_computable_ec_member`: a member of a class that can be worked out from the columns a node gives.
/// With some relations it has to be of them.
pub fn computable_member(
    p: &Planner<'_>,
    ec: EcId,
    exprs: &[Node],
    relids: &Relids,
) -> SqlResult<Option<EmId>> {
    Ok(computable_members(p, ec, exprs, relids)?.first().copied())
}

/// All of them.
pub fn computable_members(
    p: &Planner<'_>,
    ec: EcId,
    exprs: &[Node],
    relids: &Relids,
) -> SqlResult<Vec<EmId>> {
    const ALL: PullFlags = PullFlags {
        aggregates: Pull::Include,
        windows: Pull::Include,
        placeholders: Pull::Include,
    };
    let given = pull_var_clauses(exprs, ALL)?;
    let mut found = Vec::new();
    for em in members_for(p, ec, relids) {
        let member = &p.st[em];
        let is_out = (member.is_child || !relids.is_empty()) && !member.relids.is_subset(relids);
        if member.is_const || is_out {
            continue;
        }
        let needed = pull_var_clauses(std::slice::from_ref(&member.expr), ALL)?;
        if needed.iter().all(|var| given.contains(var)) {
            found.push(em);
        }
    }
    Ok(found)
}

/// What the columns of a sort are looked for in.
#[derive(Clone, Copy)]
pub(super) struct Wanted<'a> {
    pub keys: &'a [PathKey],
    /// The relations whose members of the classes are used, besides those that are of no child.
    pub relids: &'a Relids,
    /// Where each column is in the node above, which has to be the same here.
    pub required: Option<&'a [i16]>,
    /// Whether the node below takes any column, though it works out none.
    pub in_place: bool,
}

impl<'a> Wanted<'a> {
    pub(super) fn new(keys: &'a [PathKey], relids: &'a Relids) -> Wanted<'a> {
        Wanted { keys, relids, required: None, in_place: false }
    }
}

/// `prepare_sort_from_pathkeys`: the columns of a sort. One that is not among those of the node below is added to them.
pub(super) fn prepare(
    p: &mut Planner<'_>,
    root: RootId,
    mut sub: Node,
    wanted: Wanted<'_>,
) -> SqlResult<(Node, Sort)> {
    let Wanted { keys, relids, required, in_place } = wanted;
    let mut sort = Sort { num_cols: keys.len() as i32, ..Sort::default() };
    let mut tlist = targetlist(&sub);
    let given = tlist.len();
    for (i, key) in keys.iter().enumerate() {
        // Only the column at the place the node above has it, when it has one.
        let among = match required {
            Some(places) => {
                let at = usize::try_from(places[i]).ok().and_then(|n| n.checked_sub(1));
                at.and_then(|at| tlist.get(at)).map(std::slice::from_ref).unwrap_or_default()
            }
            None => &tlist[..],
        };
        let found = match sort_column(p, key, among, relids)? {
            Some(found) => found,
            None => {
                let em = computable_member(p, key.ec, &tlist, relids)?.ok_or_else(missing)?;
                let mut expr = [p.st[em].expr.clone()];
                replace_params(p, root, &mut expr)?;
                let [expr] = expr;
                let resno = tlist.len() + 1;
                tlist.push(make_entry(expr, resno, None, true).into());
                (resno as i16, p.st[em].datatype)
            }
        };
        let strategy = if key.cmptype == CompareType::CompareGt { GREATER } else { LESS };
        let op = key_operator(p.s, key, found.1, strategy)?;
        sort.sort_col_idx.push(found.0);
        sort.sort_operators.push(op);
        sort.collations.push(p.st[key.ec].collation);
        sort.nulls_first.push(key.nulls_first);
    }
    if tlist.len() > given {
        if in_place || plan_can_project(&sub) {
            base(&mut sub)?.targetlist = tlist.clone();
        } else {
            sub = inject_projection(sub, tlist.clone())?;
        }
    }
    sort.plan.targetlist = tlist;
    Ok((sub, sort))
}

/// `create_sort_plan`.
pub(super) fn sort_plan(
    p: &mut Planner<'_>,
    root: RootId,
    plan: Plan,
    sub: Node,
    (keys, relids): (&[PathKey], &Relids),
) -> SqlResult<Node> {
    let (sub, mut sort) = prepare(p, root, sub, Wanted::new(keys, relids))?;
    let targetlist = std::mem::take(&mut sort.plan.targetlist);
    sort.plan = Plan { targetlist, lefttree: Some(sub), ..plan };
    Ok(sort.into())
}

/// `create_incrementalsort_plan`.
pub(super) fn incremental_sort_plan(
    p: &mut Planner<'_>,
    root: RootId,
    plan: Plan,
    sub: Node,
    (keys, presorted): (&[PathKey], usize),
    relids: &Relids,
) -> SqlResult<Node> {
    let (sub, mut sort) = prepare(p, root, sub, Wanted::new(keys, relids))?;
    let targetlist = std::mem::take(&mut sort.plan.targetlist);
    sort.plan = Plan { targetlist, lefttree: Some(sub), ..plan };
    Ok(IncrementalSort { sort, n_presorted_cols: presorted as i32 }.into())
}

/// The sort a merge join needs over one of its sides.
pub(super) fn sort_for_merge(
    p: &mut Planner<'_>,
    root: RootId,
    sub: Node,
    (keys, presorted): (&[PathKey], usize),
    relids: &Relids,
) -> SqlResult<Node> {
    let (sub, sort) = prepare(p, root, sub, Wanted::new(keys, relids))?;
    sort_prepared(p, root, sub, sort, (keys, presorted), -1.0)
}

/// A sort whose columns are known, over a node that has no path for it, with `label_sort_with_costsize` and
/// `label_incrementalsort_with_costsize`.
pub(super) fn sort_prepared(
    p: &mut Planner<'_>,
    root: RootId,
    mut sub: Node,
    mut sort: Sort,
    (keys, presorted): (&[PathKey], usize),
    limit: f64,
) -> SqlResult<Node> {
    let below = base(&mut sub)?;
    let (rows, width, disabled) = (below.plan_rows, below.plan_width, below.disabled_nodes);
    let input = (below.startup_cost, below.total_cost);
    let mut plan = Plan {
        plan_rows: rows,
        plan_width: width,
        parallel_safe: below.parallel_safe,
        targetlist: std::mem::take(&mut sort.plan.targetlist),
        lefttree: Some(sub),
        ..Plan::default()
    };
    if presorted > 0 && p.s.guc.on("enable_incremental_sort", true) {
        (plan.startup_cost, plan.total_cost) =
            cost_incremental_sort(p, root, &keys[..presorted], input, rows, width, limit)?;
        sort.plan = plan;
        return Ok(IncrementalSort { sort, n_presorted_cols: presorted as i32 }.into());
    }
    plan.disabled_nodes = disabled + i32::from(!p.s.guc.on("enable_sort", true));
    (plan.startup_cost, plan.total_cost) = cost_sort(p.s, input.1, rows, width, limit);
    sort.plan = plan;
    Ok(sort.into())
}
