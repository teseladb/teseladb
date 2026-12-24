//! Translated from the part of partitioning/partprune.c of the reference (see NOTICE) that the planner uses: the partitions
//! that can have rows the query wants, left out here when the values are known and by the executor when they are not.

mod key;
mod steps;

use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_rel_nodes::partition::matching_partitions;
use teseladb_rel_nodes::{Node, PartitionPruneInfo, PartitionedRelPruneInfo};

pub use key::{Boolean, match_boolean};
use steps::{Target, generate};

use super::appendinfo::{adjust_all, adjust_attrs_multilevel, find_appinfos};
use super::clauses::exec_params;
use crate::info::rel::RelKind;
use crate::info::{PathId, Planner, RelId, Relids, RootId, State};

/// `prune_append_rel_partitions`: the partitions left with the conditions whose values are known.
pub fn plan_time_partitions(p: &mut Planner<'_>, rel: RelId) -> SqlResult<Relids> {
    let Some(part) = p.st[rel].part.clone() else { return Ok(Relids::new()) };
    let all: Relids = (0..part.desc.oids.len()).collect();
    let conditions = &p.st[rel].baserestrictinfo;
    if conditions.is_empty() || !p.s.guc.on("enable_partition_pruning", true) {
        return Ok(all);
    }
    let clauses: Vec<Node> = conditions.iter().map(|r| p.st[*r].clause.clone()).collect();
    let found = generate(p.s, &part, &clauses, Target::Planner)?;
    if found.contradictory {
        return Ok(Relids::new());
    }
    if found.steps.is_empty() {
        return Ok(all);
    }
    matching_partitions(p.s, &part.key, &part.desc, &found.steps, &mut |_, _, _, _| {
        Err(SqlError::internal("a value that is not known while planning"))
    })
}

/// The partitioned tables a part of an `Append` is under, up to the relation of the `Append`.
fn partitioned_above(st: &State, root: RootId, mut rel: RelId, top: RelId) -> SqlResult<Relids> {
    let mut found = Relids::new();
    while st[rel].kind == RelKind::OtherMember {
        let info = st[root].append_rels.get(st[rel].relid as usize).and_then(Option::as_ref);
        let Some(info) = info else { break };
        rel = st[root].base_rel(info.parent_relid as i32)?;
        if !st[rel].is_partitioned() {
            break;
        }
        found.insert(st[rel].relid as usize);
        if rel == top {
            break;
        }
    }
    Ok(found)
}

/// `make_partition_pruneinfo`: how the executor leaves out parts of an `Append`. Gives its place, or `None` when the
/// conditions say nothing the executor could use.
pub fn make_prune_info(
    p: &mut Planner<'_>,
    root: RootId,
    parent: RelId,
    subpaths: &[PathId],
    quals: &[Node],
) -> SqlResult<Option<usize>> {
    // The place of the plan of each relation, and the partitioned tables of each tree.
    let mut plans = vec![None; p.st[root].simple_rels.len()];
    let mut trees: Vec<Relids> = Vec::new();
    for (i, path) in subpaths.iter().enumerate() {
        let rel = p.st[*path].parent;
        let above = partitioned_above(p.st, root, rel, parent)?;
        let Some(top) = above.iter().next() else { continue };
        match trees.iter_mut().find(|t| t.iter().next() == Some(top)) {
            Some(tree) => *tree = tree.union(&above),
            None => trees.push(above),
        }
        plans[p.st[rel].relid as usize] = Some(i);
    }
    let mut infos = Vec::new();
    let mut matched = Relids::new();
    for tree in trees {
        if let Some(info) = tree_info(p, root, parent, quals, (&tree, &plans), &mut matched)? {
            infos.push(Node::List(info));
        }
    }
    if infos.is_empty() {
        return Ok(None);
    }
    let all: Relids = (0..subpaths.len()).collect();
    let info = PartitionPruneInfo {
        relids: p.st[parent].relids.clone(),
        prune_infos: infos,
        other_subplans: all.difference(&matched),
    };
    p.st[root].part_prune_infos.push(info);
    Ok(Some(p.st[root].part_prune_infos.len() - 1))
}

/// `make_partitionedrel_pruneinfo`: the same of a partitioned table and of those of its partitions that are partitioned.
fn tree_info(
    p: &mut Planner<'_>,
    root: RootId,
    parent: RelId,
    quals: &[Node],
    (tree, plans): (&Relids, &[Option<usize>]),
    matched: &mut Relids,
) -> SqlResult<Option<Vec<Node>>> {
    let mut infos: Vec<PartitionedRelPruneInfo> = Vec::new();
    let mut top: Option<(RelId, Vec<Node>)> = None;
    let mut useful = false;
    for rti in tree.iter() {
        let rel = p.st[root].base_rel(rti as i32)?;
        let quals = match &top {
            None => {
                let relids = p.st[rel].relids.clone();
                let quals = if p.st[parent].relids == relids {
                    quals.to_vec()
                } else {
                    let appinfos = find_appinfos(p.st, root, &relids)?;
                    adjust_all(p, root, &appinfos, quals)?
                };
                top = Some((rel, quals.clone()));
                quals
            }
            Some((of, quals)) => {
                let mut quals = quals.clone();
                for qual in &mut quals {
                    adjust_attrs_multilevel(p, root, qual, rel, *of)?;
                }
                quals
            }
        };
        let Some(part) = p.st[rel].part.clone() else { continue };
        let found = generate(p.s, &part, &quals, Target::Initial)?;
        if found.contradictory {
            // It was not seen while planning, so it is left to the conditions of the scans.
            return Ok(None);
        }
        let mut info = PartitionedRelPruneInfo { rtindex: rti as u32, ..Default::default() };
        if found.mutable {
            info.initial_pruning_steps = found.steps;
        }
        if found.exec_param {
            let found = generate(p.s, &part, &quals, Target::Exec)?;
            if found.contradictory {
                return Ok(None);
            }
            info.execparamids = step_params(&found.steps)?;
            if !info.execparamids.is_empty() {
                info.exec_pruning_steps = found.steps;
            }
        }
        useful |= !info.initial_pruning_steps.is_empty() || !info.exec_pruning_steps.is_empty();
        infos.push(info);
    }
    if !useful {
        return Ok(None);
    }
    for info in &mut infos {
        let rel = p.st[root].base_rel(info.rtindex as i32)?;
        let count = p.st[rel].part_rels.len();
        info.nparts = count as i32;
        info.subplan_map = vec![-1; count];
        info.subpart_map = vec![-1; count];
        info.leafpart_rti_map = vec![0; count];
        info.relid_map = vec![Default::default(); count];
        for i in p.st[rel].live_parts.iter() {
            let Some(child) = p.st[rel].part_rels[i] else { continue };
            let relid = p.st[child].relid;
            info.relid_map[i] = p.st[root].rte(relid)?.relid;
            let subplan = plans[relid as usize];
            let subpart = tree.iter().position(|t| t == relid as usize);
            info.subplan_map[i] = subplan.map_or(-1, |n| n as i32);
            info.subpart_map[i] = subpart.map_or(-1, |n| n as i32);
            if let Some(subplan) = subplan {
                info.present_parts.insert(i);
                matched.insert(subplan);
                if p.st[child].part.is_none() {
                    info.leafpart_rti_map[i] = relid;
                }
            } else if subpart.is_some() {
                info.present_parts.insert(i);
            }
        }
    }
    Ok(Some(infos.into_iter().map(Node::from).collect()))
}

/// `get_partkey_exec_paramids`: the parameters the steps look at that the plan sets while it runs.
fn step_params(steps: &[Node]) -> SqlResult<Relids> {
    let mut found = Relids::new();
    for step in steps {
        if let Node::PartitionPruneStepOp(op) = step {
            found = found.union(&params_of(&op.exprs)?);
        }
    }
    Ok(found)
}

/// `pull_exec_paramids`.
fn params_of(exprs: &[Node]) -> SqlResult<Relids> {
    Ok(exec_params(exprs)?.iter().map(|p| p.paramid as usize).collect())
}
