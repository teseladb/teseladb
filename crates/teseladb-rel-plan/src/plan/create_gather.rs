//! Translated from the parts of optimizer/plan/createplan.c of the reference (see NOTICE) about the plans with workers.

use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_rel_nodes::{Bitmapset, Gather, GatherMerge, Node, Plan};

use super::create::{EXACT, path_tlist, plan_of, recurse};
use super::create_sort::{Wanted, prepare};
use super::planner::special_param;
use crate::distributed::mode::given_params;
use crate::info::path::{Path, PathKind};
use crate::info::{Planner, RootId};

/// `create_gather_plan` and `create_gather_merge_plan`. The workers work out the columns of what comes out.
pub(super) fn gather_plan(p: &mut Planner<'_>, root: RootId, path: &Path) -> SqlResult<Node> {
    let tlist = path_tlist(p, root, path)?;
    p.st.glob.parallel_mode_needed = true;
    match path.kind {
        PathKind::Gather { subpath, single_copy, workers } => {
            let sub = recurse(p, root, subpath, EXACT)?;
            Ok(Gather {
                plan: Plan { lefttree: Some(sub), ..plan_of(path, tlist) },
                num_workers: workers,
                rescan_param: special_param(p.st),
                single_copy,
                ..Gather::default()
            }
            .into())
        }
        PathKind::GatherMerge { subpath, workers } => {
            let sub = recurse(p, root, subpath, EXACT)?;
            let rescan_param = special_param(p.st);
            let relids = p.st[p.st[subpath].parent].relids.clone();
            let (sub, by) = prepare(p, root, sub, Wanted::new(&path.pathkeys, &relids))?;
            Ok(GatherMerge {
                plan: Plan { lefttree: Some(sub), ..plan_of(path, tlist) },
                num_workers: workers,
                rescan_param,
                num_cols: by.num_cols,
                sort_col_idx: by.sort_col_idx,
                sort_operators: by.sort_operators,
                collations: by.collations,
                nulls_first: by.nulls_first,
                ..GatherMerge::default()
            }
            .into())
        }
        _ => Err(SqlError::internal("a path without workers")),
    }
}

/// The values of the initial plans that the workers of a node are given.
pub(super) fn given_by(p: &Planner<'_>, root: RootId, plan: &Plan) -> Bitmapset {
    let below = plan.lefttree.as_ref().and_then(Node::plan);
    below.map(|below| given_params(p.st, root, below)).unwrap_or_default()
}
