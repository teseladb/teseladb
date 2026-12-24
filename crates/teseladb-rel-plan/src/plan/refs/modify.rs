//! Translated from the part of optimizer/plan/setrefs.c of the reference (see NOTICE) for the node that writes to the tables.

use teseladb_rel_core::SqlResult;
use teseladb_rel_nodes::{INNER_VAR, ModifyTable, Node, OUTER_VAR, OnConflictAction};

use super::{At, Fix, Vars, fix_list, move_marks, tlist_below};
use crate::info::Planner;
use crate::util::walk::mutate;

/// The part of `set_plan_refs` for `ModifyTable`.
pub(super) fn fix_modify(p: &mut Planner<'_>, n: &mut ModifyTable, at: At) -> SqlResult<()> {
    fix_list(p, &mut n.with_check_option_lists, at.once(), Vars::Scan)?;
    let tlist = tlist_below(&n.plan);
    let given = n.plan.lefttree.as_ref().and_then(Node::plan);
    let each = at.tlist(given.map_or(0.0, |plan| plan.plan_rows));
    for (list, relation) in n.returning_lists.iter_mut().zip(&n.result_relations) {
        let Node::IntItem(relation) = relation else { continue };
        let vars = Vars::Written { tlist: &tlist, varno: OUTER_VAR, relation: *relation };
        mutate(list, &mut Fix { p, at: each, vars })?;
    }
    if let Some(Node::List(first)) = n.returning_lists.first() {
        n.plan.targetlist = first.clone();
    }
    let writes =
        |a| matches!(a, OnConflictAction::OnconflictUpdate | OnConflictAction::OnconflictSelect);
    if writes(n.on_conflict_action) {
        // `EXCLUDED` is the row that was not written.
        let tlist = n.excl_rel_tlist.clone();
        let relation = match n.result_relations.first() {
            Some(Node::IntItem(relation)) => *relation,
            _ => 0,
        };
        let vars = Vars::Written { tlist: &tlist, varno: INNER_VAR, relation };
        fix_list(p, &mut n.on_conflict_set, at, vars)?;
        if let Some(condition) = &mut n.on_conflict_where {
            mutate(condition, &mut Fix { p, at, vars })?;
        }
        fix_list(p, &mut n.excl_rel_tlist, at.once(), Vars::Scan)?;
    }
    // The columns of the source are those of the plan below.
    let all = n.plan.plan_rows;
    let conditions = n.merge_join_conditions.iter_mut();
    let each = n.merge_action_lists.iter_mut().zip(conditions).zip(&n.result_relations);
    for ((actions, condition), relation) in each {
        let (Node::List(actions), Node::IntItem(relation)) = (actions, relation) else { continue };
        let vars = Vars::Written { tlist: &tlist, varno: INNER_VAR, relation: *relation };
        for node in actions {
            let Node::MergeAction(action) = node else { continue };
            fix_list(p, &mut action.target_list, at.tlist(all), vars)?;
            if let Some(condition) = &mut action.qual {
                mutate(condition, &mut Fix { p, at, vars })?;
            }
        }
        mutate(condition, &mut Fix { p, at, vars })?;
    }
    let up = at.offset as u32;
    n.nominal_relation += up;
    if n.root_relation != 0 {
        n.root_relation += up;
        p.st.glob.result_relations.push(n.root_relation as i32);
    }
    n.excl_rel_rti += up;
    for relation in &mut n.result_relations {
        if let Node::IntItem(relation) = relation {
            *relation += at.offset;
            p.st.glob.result_relations.push(*relation);
        }
    }
    move_marks(&mut n.row_marks, up);
    Ok(())
}
