//! What the planner asks of the tables of another server.

pub mod base;
pub mod cost;
pub mod join;
pub mod modify;
pub mod node;
pub mod upper;

use teseladb_rel_core::{Oid, Relation, SqlResult};
use teseladb_rel_nodes::{ForeignScan, ModifyTable, Node};
use teseladb_rel_plan::foreign::{ForeignJoin, ForeignPlanCall, ForeignPlanner, UpperExtra};
use teseladb_rel_plan::info::path::Path;
use teseladb_rel_plan::info::rel::UpperRel;
use teseladb_rel_plan::info::{Planner, RelId, RootId};

use super::ForeignDb;

impl ForeignPlanner for ForeignDb {
    fn size(&self, p: &mut Planner<'_>, root: RootId, rel: RelId, table: Oid) -> SqlResult<()> {
        base::size(p, root, rel, table)
    }

    fn paths(&self, p: &mut Planner<'_>, root: RootId, rel: RelId, _: Oid) -> SqlResult<()> {
        base::paths(p, root, rel)
    }

    fn plan(
        &self,
        p: &mut Planner<'_>,
        root: RootId,
        call: ForeignPlanCall<'_>,
    ) -> SqlResult<ForeignScan> {
        node::plan(p, root, call)
    }

    /// `IsForeignPathAsyncCapable`
    fn can_be_async(&self, p: &Planner<'_>, path: &Path) -> bool {
        super::info::known(p, path.parent).is_some_and(|info| info.async_capable)
    }

    fn join_paths(
        &self,
        p: &mut Planner<'_>,
        root: RootId,
        join: &ForeignJoin<'_>,
    ) -> SqlResult<()> {
        join::paths(p, root, join)
    }

    fn upper_paths(
        &self,
        p: &mut Planner<'_>,
        root: RootId,
        stage: UpperRel,
        rels: (RelId, RelId),
        extra: &UpperExtra,
    ) -> SqlResult<()> {
        upper::paths(p, root, stage, rels, extra)
    }

    fn row_identity(
        &self,
        _: &mut Planner<'_>,
        _: RootId,
        varno: i32,
        _: &Relation,
    ) -> SqlResult<Vec<(Node, String)>> {
        Ok(modify::row_identity(varno))
    }

    fn modify(
        &self,
        p: &mut Planner<'_>,
        root: RootId,
        plan: &ModifyTable,
        target: (i32, usize),
    ) -> SqlResult<Vec<Node>> {
        modify::modify(p, root, plan, target)
    }

    fn modify_there(
        &self,
        p: &mut Planner<'_>,
        root: RootId,
        plan: &mut ModifyTable,
        target: (i32, usize),
    ) -> SqlResult<bool> {
        modify::modify_there(p, root, plan, target)
    }
}
