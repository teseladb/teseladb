//! Translated from `create_setop_plan` and `create_recursiveunion_plan` of optimizer/plan/createplan.c of the reference (see
//! NOTICE).

use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_rel_nodes::{Node, Plan, RecursiveUnion, SetOp, SetOpStrategy};

use super::create::{EXACT, LABEL, group_columns, path_tlist, plan_of, recurse};
use crate::info::path::{Path, PathKind};
use crate::info::{Planner, RootId};
use crate::path::keys::group_clause;

/// The node of `INTERSECT`, of `EXCEPT` or of a recursive query.
pub(super) fn set_operation_plan(
    p: &mut Planner<'_>,
    root: RootId,
    path: &Path,
    flags: u32,
) -> SqlResult<Node> {
    let flags = if matches!(path.kind, PathKind::SetOp { .. }) { flags | LABEL } else { EXACT };
    let (PathKind::SetOp { left, right, .. } | PathKind::RecursiveUnion { left, right, .. }) =
        path.kind
    else {
        return Err(SqlError::internal("a path that is no set operation"));
    };
    let lefttree = Some(recurse(p, root, left, flags)?);
    let righttree = Some(recurse(p, root, right, flags)?);
    let targetlist = path_tlist(p, root, path)?;
    let plan = Plan { lefttree, righttree, ..plan_of(path, targetlist) };
    match &path.kind {
        PathKind::SetOp { cmd, strategy, group_list, num_groups, .. } => {
            let by = group_columns(&plan.targetlist, group_list)?;
            let mut operators = by.operators;
            let mut nulls_first = Vec::with_capacity(group_list.len());
            for (operator, clause) in operators.iter_mut().zip(group_list) {
                let clause = group_clause(clause)?;
                if *strategy == SetOpStrategy::SetopSorted {
                    *operator = clause.sortop;
                }
                nulls_first.push(clause.nulls_first);
            }
            Ok(SetOp {
                plan,
                cmd: *cmd,
                strategy: *strategy,
                num_cols: by.columns.len() as i32,
                cmp_col_idx: by.columns,
                cmp_operators: operators,
                cmp_collations: by.collations,
                cmp_nulls_first: nulls_first,
                num_groups: *num_groups,
            }
            .into())
        }
        PathKind::RecursiveUnion { distinct_list, wt_param, num_groups, .. } => {
            let by = group_columns(&plan.targetlist, distinct_list)?;
            Ok(RecursiveUnion {
                plan,
                wt_param: *wt_param,
                num_cols: by.columns.len() as i32,
                dup_col_idx: by.columns,
                dup_operators: by.operators,
                dup_collations: by.collations,
                num_groups: *num_groups,
            }
            .into())
        }
        _ => Err(SqlError::internal("a path that is no set operation")),
    }
}
