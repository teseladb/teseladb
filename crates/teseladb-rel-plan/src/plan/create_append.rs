//! Translated from `create_append_plan` and `create_merge_append_plan` of optimizer/plan/createplan.c of the reference (see
//! NOTICE): the nodes that put together the rows of several others.

use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_rel_nodes::{Append, MergeAppend, Node, Sort};

use super::create::{EXACT, SMALL, base, inject_projection, path_tlist, plan_of, recurse};
use super::create_sort::{Wanted, prepare, sort_prepared};
use super::params::replace_params;
use super::refs::scans::is_trivial;
use crate::foreign;
use crate::info::path::{Path, PathKind};
use crate::info::{PathId, Planner, Relids, RootId};
use crate::path::keys::pathkeys_count_contained_in;
use crate::util::partprune::make_prune_info;
use crate::util::restrict::extract_actual_clauses;

/// A node above some others, the same for the two kinds while it is not known where the parts go.
struct Above<'a> {
    path: &'a Path,
    subpaths: &'a [PathId],
    limit: f64,
    name: &'static str,
}

impl Above<'_> {
    /// The columns the rows are in order by, added to those of the node if they are not there.
    fn prepare(&self, p: &mut Planner<'_>, root: RootId, node: Node) -> SqlResult<(Node, Sort)> {
        let relids = p.st[self.path.parent].relids.clone();
        let wanted =
            Wanted { keys: &self.path.pathkeys, relids: &relids, required: None, in_place: true };
        prepare(p, root, node, wanted)
    }

    /// The nodes below, each one with the columns of the order in the places of those above and in that order.
    fn parts(
        &self,
        p: &mut Planner<'_>,
        root: RootId,
        sort: Option<&Sort>,
    ) -> SqlResult<Vec<Node>> {
        let mut parts = Vec::with_capacity(self.subpaths.len());
        for subpath in self.subpaths {
            let mut part = recurse(p, root, *subpath, EXACT)?;
            if let Some(above) = sort {
                part = self.in_order(p, root, *subpath, part, above)?;
            }
            parts.push(part);
        }
        Ok(parts)
    }

    fn in_order(
        &self,
        p: &mut Planner<'_>,
        root: RootId,
        subpath: PathId,
        part: Node,
        above: &Sort,
    ) -> SqlResult<Node> {
        let keys = &self.path.pathkeys;
        let relids = p.st[p.st[subpath].parent].relids.clone();
        let required = Some(&above.sort_col_idx[..]);
        let wanted = Wanted { keys, relids: &relids, required, in_place: false };
        let (part, sort) = prepare(p, root, part, wanted)?;
        if sort.sort_col_idx != above.sort_col_idx {
            let name = self.name;
            let text = format!("{name} child's targetlist doesn't match {name}");
            return Err(SqlError::internal(text));
        }
        let presorted = pathkeys_count_contained_in(keys, &p.st[subpath].pathkeys);
        if presorted == keys.len() {
            return Ok(part);
        }
        sort_prepared(p, root, part, sort, (keys, presorted), self.limit)
    }

    /// How the executor leaves out some of the partitions: its place among those of the query, or -1.
    fn prune_index(&self, p: &mut Planner<'_>, root: RootId) -> SqlResult<i32> {
        if !p.s.guc.on("enable_partition_pruning", true) {
            return Ok(-1);
        }
        let rel = self.path.parent;
        let mut quals = extract_actual_clauses(p.st, &p.st[rel].baserestrictinfo, false);
        if let Some(info) = &self.path.param_info {
            let mut of_others = extract_actual_clauses(p.st, &info.clauses, false);
            replace_params(p, root, &mut of_others)?;
            quals.extend(of_others);
        }
        if quals.is_empty() {
            return Ok(-1);
        }
        let place = make_prune_info(p, root, rel, self.subpaths, &quals)?;
        Ok(place.map_or(-1, |place| place as i32))
    }

    /// The node, without the columns added for the order when whoever asks wants only its own.
    fn finish(&self, mut node: Node, own: usize, flags: u32) -> SqlResult<Node> {
        let tlist = &base(&mut node)?.targetlist;
        if tlist.len() == own || flags & (EXACT | SMALL) == 0 {
            return Ok(node);
        }
        let tlist = tlist[..own].to_vec();
        inject_projection(node, tlist)
    }
}

/// Some sets of relations as the plan keeps them, each one a list of numbers.
fn as_nodes(sets: &[Relids]) -> Vec<Node> {
    let list = |set: &Relids| Node::List(set.iter().map(|r| Node::IntItem(r as i32)).collect());
    sets.iter().map(list).collect()
}

fn wrong() -> SqlError {
    SqlError::internal("a path that does not put rows together")
}

/// `mark_async_capable_plan`: whether the rows of a node can be asked for before they are needed, which the node is told.
fn mark_async(p: &Planner<'_>, node: &mut Node, path: PathId) -> SqlResult<bool> {
    // A node that does what is worked out once would have to be done first.
    if matches!(node, Node::ResultPlan(_)) {
        return Ok(false);
    }
    let path = &p.st[path];
    let can = match (&path.kind, &mut *node) {
        (PathKind::SubqueryScan { subpath }, Node::SubqueryScan(scan)) => {
            let Some(mut subplan) = scan.subplan.take() else { return Ok(false) };
            let can =
                is_trivial(scan, base(&mut subplan)?) && mark_async(p, &mut subplan, *subpath)?;
            scan.subplan = Some(subplan);
            can
        }
        (PathKind::Foreign(_), _) => foreign::can_be_async(p, path),
        (PathKind::Projection { subpath, .. }, _) => return mark_async(p, node, *subpath),
        _ => false,
    };
    base(node)?.async_capable |= can;
    Ok(can)
}

/// `create_append_plan`, with something to append.
pub(super) fn append_plan(
    p: &mut Planner<'_>,
    root: RootId,
    path: &Path,
    flags: u32,
) -> SqlResult<Node> {
    let PathKind::Append { subpaths, first_partial, limit_tuples, sets } = &path.kind else {
        return Err(wrong());
    };
    let above = Above { path, subpaths, limit: *limit_tuples, name: "Append" };
    let tlist = path_tlist(p, root, path)?;
    let own = tlist.len();
    let mut node: Node = Append {
        plan: plan_of(path, tlist),
        apprelids: p.st[path.parent].relids.clone(),
        child_append_relid_sets: as_nodes(sets),
        first_partial_plan: *first_partial as i32,
        ..Append::default()
    }
    .into();
    let mut sort = None;
    if !path.pathkeys.is_empty() {
        let (same, columns) = above.prepare(p, root, node)?;
        node = same;
        sort = Some(columns);
    }
    let mut parts = above.parts(p, root, sort.as_ref())?;
    let part_prune_index = above.prune_index(p, root)?;
    let waits = p.s.guc.on("enable_async_append", true)
        && sort.is_none()
        && !path.parallel_safe
        && parts.len() > 1;
    let mut nasyncplans = 0;
    if waits {
        for (part, subpath) in parts.iter_mut().zip(subpaths) {
            nasyncplans += i32::from(mark_async(p, part, *subpath)?);
        }
    }
    if let Node::Append(append) = &mut node {
        append.nasyncplans = nasyncplans;
        append.appendplans = parts;
        append.part_prune_index = part_prune_index;
    }
    above.finish(node, own, flags)
}

/// `create_merge_append_plan`.
pub(super) fn merge_append_plan(
    p: &mut Planner<'_>,
    root: RootId,
    path: &Path,
    flags: u32,
) -> SqlResult<Node> {
    let PathKind::MergeAppend { subpaths, limit_tuples, sets } = &path.kind else {
        return Err(wrong());
    };
    let above = Above { path, subpaths, limit: *limit_tuples, name: "MergeAppend" };
    let tlist = path_tlist(p, root, path)?;
    let own = tlist.len();
    let node = MergeAppend {
        plan: plan_of(path, tlist),
        apprelids: p.st[path.parent].relids.clone(),
        child_append_relid_sets: as_nodes(sets),
        ..MergeAppend::default()
    };
    let (mut node, sort) = above.prepare(p, root, node.into())?;
    let parts = above.parts(p, root, Some(&sort))?;
    let part_prune_index = above.prune_index(p, root)?;
    if let Node::MergeAppend(merge) = &mut node {
        merge.mergeplans = parts;
        merge.num_cols = sort.num_cols;
        merge.sort_col_idx = sort.sort_col_idx;
        merge.sort_operators = sort.sort_operators;
        merge.collations = sort.collations;
        merge.nulls_first = sort.nulls_first;
        merge.part_prune_index = part_prune_index;
    }
    above.finish(node, own, flags)
}
