//! Translated from the parts of optimizer/plan/planner.c and optimizer/plan/setrefs.c of the reference (see NOTICE) about the
//! whole of a statement with workers: whether it may have them, and what each step after the `FROM` does with the partial paths.

use teseladb_rel_core::ids::pg_proc::PROPARALLEL_UNSAFE;
use teseladb_rel_core::{Session, SqlResult};
use teseladb_rel_nodes::{Bitmapset, CURSOR_OPT_PARALLEL_OK, CmdType, Gather, Node, Plan, Query};

use super::gather::{generate_useful, setup_cost, tuple_cost};
use super::partial::{is_safe, offer_in};
use crate::info::target::PathTarget;
use crate::info::{Planner, RelId, RootId, State};
use crate::path::make::projection;
use crate::plan::create::{base, targetlist};
use crate::plan::subplans::init_plans_cost;
use crate::util::parallel::max_parallel_hazard;

/// `debug_parallel_query`, when it asks for workers where they are not needed.
pub fn forced(s: &Session) -> Option<&str> {
    s.guc.get("debug_parallel_query").filter(|value| *value != "off")
}

/// The worst that a statement does for its workers, and whether it may have them.
pub fn hazard(s: &mut Session, query: &Query, options: i32) -> SqlResult<(u8, bool)> {
    let may = options & CURSOR_OPT_PARALLEL_OK != 0
        && query.command_type == CmdType::CmdSelect
        && !query.has_modifying_cte
        && s.guc.int("max_parallel_workers_per_gather", 2) > 0;
    if !may {
        return Ok((PROPARALLEL_UNSAFE, false));
    }
    let worst = max_parallel_hazard(s, query)?;
    Ok((worst, worst != PROPARALLEL_UNSAFE))
}

/// Whether the workers can do the only row of a query without a `FROM`: it is of use in a subquery.
pub fn is_row_safe(p: &mut Planner<'_>, root: RootId, quals: &[Node]) -> SqlResult<bool> {
    let wanted = p.st[root].query_level > 1 || forced(p.s).is_some();
    Ok(p.st.glob.parallel_mode_ok && wanted && is_safe(p, root, quals)?)
}

/// The whole plan in a worker, for who asks for it with `debug_parallel_query`.
pub fn whole_in_worker(p: &mut Planner<'_>, mut top: Node) -> SqlResult<Node> {
    let Some(mode) = forced(p.s) else { return Ok(top) };
    let invisible = mode == "regress";
    let below = base(&mut top)?;
    if !p.st.glob.parallel_mode_ok
        || !below.parallel_safe
        || (!below.init_plan.is_empty() && invisible)
    {
        return Ok(top);
    }
    let init_plan = std::mem::take(&mut below.init_plan);
    let (setup, rows) = (setup_cost(p.s), below.plan_rows);
    let mut plan = Plan {
        startup_cost: below.startup_cost + setup,
        total_cost: below.total_cost + setup + tuple_cost(p.s) * rows,
        plan_rows: rows,
        plan_width: below.plan_width,
        ..Plan::default()
    };
    let cost = init_plans_cost(&init_plan);
    below.startup_cost -= cost;
    below.total_cost -= cost;
    plan.init_plan = init_plan;
    plan.targetlist = targetlist(&top);
    plan.lefttree = Some(top);
    p.st.glob.parallel_mode_needed = true;
    let gather = Gather {
        plan,
        num_workers: 1,
        rescan_param: -1,
        single_copy: true,
        invisible,
        ..Gather::default()
    };
    Ok(gather.into())
}

/// Which of the targets of the steps the workers can work out.
pub fn safe_targets<const N: usize>(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    targets: [&PathTarget; N],
) -> SqlResult<[bool; N]> {
    let mut safe = [false; N];
    if p.st[rel].consider_parallel {
        for (safe, target) in safe.iter_mut().zip(targets) {
            *safe = is_safe(p, root, &target.exprs)?;
        }
    }
    Ok(safe)
}

/// The part of `apply_scanjoin_target_to_paths` before the target: when the workers cannot work it out this is the last time
/// that the partial paths are of use.
pub fn leave_if_unsafe(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    is_safe: bool,
) -> SqlResult<()> {
    if is_safe {
        return Ok(());
    }
    generate_useful(p, root, rel, false)?;
    p.st[rel].partial_pathlist.clear();
    p.st[rel].consider_parallel = false;
    Ok(())
}

/// The same target for the partial paths of a relation. `same` is whether only the marks of its expressions are others.
pub fn apply_target(p: &mut Planner<'_>, rel: RelId, target: &std::rc::Rc<PathTarget>, same: bool) {
    for i in 0..p.st[rel].partial_pathlist.len() {
        let id = p.st[rel].partial_pathlist[i];
        if same {
            let own = std::rc::Rc::make_mut(&mut p.st[id].target);
            own.sortgrouprefs = target.sortgrouprefs.clone();
        } else {
            let path = projection(p, rel, id, target.clone());
            p.st[rel].partial_pathlist[i] = p.st.add_path_node(path);
        }
    }
}

/// What a query inside another leaves for the workers of that one.
pub fn finish(
    p: &mut Planner<'_>,
    root: RootId,
    (from, last): (RelId, RelId),
    (limited, limit): (bool, &[Node]),
) -> SqlResult<()> {
    p.st[last].consider_parallel = p.st[from].consider_parallel && is_safe(p, root, limit)?;
    if p.st[last].consider_parallel && p.st[root].query_level > 1 && !limited {
        for id in p.st[from].partial_pathlist.clone() {
            let path = p.st[id].clone();
            offer_in(p.st, last, path);
        }
    }
    Ok(())
}

/// `set_param_references`: the values of the initial plans that a worker has to be given.
pub fn given_params(st: &State, root: RootId, below: &Plan) -> Bitmapset {
    let mut made = Bitmapset::new();
    let mut level = Some(root);
    while let Some(root) = level {
        for plan in &st[root].init_plans {
            let Node::SubPlan(plan) = plan else { continue };
            for param in &plan.set_param {
                if let Node::IntItem(id) = param {
                    made.insert(*id as usize);
                }
            }
        }
        level = st[root].parent_root;
    }
    below.ext_param.intersect(&made)
}
