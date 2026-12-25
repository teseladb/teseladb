//! Translated from the part of optimizer/plan/setrefs.c of the reference (see NOTICE) for the nodes that put rows together
//! and for those that give no rows of a table.

use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_rel_nodes::{Bitmapset, ElidedNode, Node, Plan, ROWID_VAR};
use teseladb_rel_parse::analyze::build::null_const;

use super::{At, Vars, fix_list, set_refs};
use crate::info::Planner;
use crate::plan::create::{base, label};
use crate::plan::subplans::{are_safe, init_plans_cost};
use crate::util::walk::{Mutate, mutate_children};

/// A column of a node that gives no rows of a table: which row of an inherited table it was has no value, and a column of a
/// set operation is one of its first query (`fix_dummy_setop_vars_mutator`).
pub(super) fn fix_no_rows(
    p: &mut Planner<'_>,
    node: &mut Node,
    first: Option<usize>,
) -> SqlResult<()> {
    struct OfSetOperation(i32);
    impl Mutate for OfSetOperation {
        fn node(&mut self, node: &mut Node) -> SqlResult<()> {
            let Node::Var(var) = node else { return mutate_children(node, self) };
            if var.varno == 0 {
                var.varno = self.0;
                var.varnosyn = self.0 as u32;
                var.varattnosyn = var.varattno;
            }
            Ok(())
        }
    }
    let Node::TargetEntry(entry) = node else { return Ok(()) };
    let Some(expr) = &mut entry.expr else { return Ok(()) };
    if let Node::Var(var) = &*expr
        && var.varno == ROWID_VAR
    {
        *expr = null_const(p.s, var.vartype, var.vartypmod, var.varcollid)?.into();
        return Ok(());
    }
    match first {
        Some(first) if first > 0 => OfSetOperation(first as i32).node(expr),
        _ => Ok(()),
    }
}

/// `offset_relid_set`.
pub(super) fn moved_set(relids: &Bitmapset, offset: i32) -> Bitmapset {
    relids.iter().map(|r| r + offset as usize).collect()
}

/// `offset_relid_set_list`.
pub(super) fn moved_sets(sets: &[Node], offset: i32) -> Vec<Node> {
    fn moved(node: &Node, offset: i32) -> Node {
        match node {
            Node::List(set) => Node::List(moved_sets(set, offset)),
            Node::IntItem(relid) => Node::IntItem(relid + offset),
            other => other.clone(),
        }
    }
    sets.iter().map(|set| moved(set, offset)).collect()
}

/// The parts of a node that puts rows together: with only one, it takes the place of the node.
pub(super) enum Parts {
    Only(Node),
    All(Vec<Node>),
}

/// The common part of `set_append_references` and `set_mergeappend_references`.
pub(super) fn set_parts(
    p: &mut Planner<'_>,
    above: &mut Plan,
    mut parts: Vec<Node>,
    (relids, sets): (&Bitmapset, &[Node]),
    at: At,
) -> SqlResult<Parts> {
    for part in &mut parts {
        set_refs(p, part, at)?;
    }
    let is_noop =
        |part: &Node| part.plan().is_some_and(|plan| plan.parallel_aware == above.parallel_aware);
    if parts.len() != 1 || !is_noop(&parts[0]) {
        return Ok(Parts::All(parts));
    }
    let Some(mut only) = parts.pop() else { return Ok(Parts::All(parts)) };
    let below = base(&mut only)?;
    take_place(above, below)?;
    let gone = ElidedNode {
        plan_node_id: below.plan_node_id,
        relids: moved_set(relids, at.offset),
        child_append_relid_sets: moved_sets(sets, at.offset),
    };
    p.st.glob.elided_nodes.push(gone.into());
    Ok(Parts::Only(only))
}

/// `register_partpruneinfo`: the way to leave out parts as one of the whole statement. Gives its new place.
pub(super) fn register_prune_info(p: &mut Planner<'_>, place: i32, at: At) -> SqlResult<i32> {
    let Ok(place) = usize::try_from(place) else { return Ok(-1) };
    let info = p.st[at.root].part_prune_infos.get(place).cloned();
    let mut info = info.ok_or_else(|| SqlError::internal("no such partition pruning"))?;
    info.relids = moved_set(&info.relids, at.offset);
    for tree in &mut info.prune_infos {
        let Node::List(tables) = tree else { continue };
        for table in tables {
            let Node::PartitionedRelPruneInfo(table) = table else { continue };
            table.rtindex += at.offset as u32;
            fix_list(p, &mut table.initial_pruning_steps, at.once(), Vars::Scan)?;
            fix_list(p, &mut table.exec_pruning_steps, at.once(), Vars::Scan)?;
            for leaf in table.leafpart_rti_map.iter_mut().filter(|leaf| **leaf != 0) {
                *leaf += at.offset;
                if !table.initial_pruning_steps.is_empty() {
                    p.st.glob.prunable_relids.insert(*leaf as usize);
                }
            }
        }
    }
    p.st.glob.part_prune_infos.push(info.into());
    Ok(p.st.glob.part_prune_infos.len() as i32 - 1)
}

/// `clean_up_removed_plan_level`: the node below takes the place of the one above.
pub(super) fn take_place(above: &mut Plan, below: &mut Plan) -> SqlResult<()> {
    if !above.init_plan.is_empty() {
        let cost = init_plans_cost(&above.init_plan);
        below.startup_cost += cost;
        below.total_cost += cost;
        below.parallel_safe &= are_safe(&above.init_plan);
        let own = std::mem::take(&mut below.init_plan);
        below.init_plan = std::mem::take(&mut above.init_plan);
        below.init_plan.extend(own);
        below.ext_param = below.ext_param.union(&above.ext_param);
        below.all_param = below.all_param.union(&above.all_param);
    }
    label(below, &above.targetlist)
}
