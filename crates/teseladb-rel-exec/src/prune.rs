//! The partitions a plan does not have to read, known when it starts or while it runs. Translated from the pruning of
//! executor/execPartition.c of the reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_core::{HashMap, Session, SqlError, SqlResult};
use teseladb_rel_nodes::explain::Purpose;
use teseladb_rel_nodes::partition::{
    PartitionDesc, PartitionKey, matching_partitions, need_partition_key, partition_desc,
};
use teseladb_rel_nodes::{Bitmapset, Node, PartitionPruneInfo, PartitionedRelPruneInfo};

use crate::expr::{Context, Env, Program};
use crate::state::EState;

/// A table with partitions.
struct Level {
    key: Rc<PartitionKey>,
    desc: Rc<PartitionDesc>,
    /// For each partition, the plan that reads it or the level it is.
    plans: Vec<Option<usize>>,
    levels: Vec<Option<usize>>,
    /// The number each partition with a plan has in the statement.
    numbers: Vec<Option<usize>>,
    present: Bitmapset,
    /// The conditions known when the statement starts, and those that change while it runs.
    initial: Vec<Node>,
    running: Vec<Node>,
    programs: HashMap<(i32, usize), Program>,
}

/// What says which plans to run.
pub(crate) struct Pruner {
    /// The tables of the statement, each with its partitions that have others.
    tables: Vec<Vec<Level>>,
    /// The plans of no partition.
    others: Bitmapset,
    /// The parameters the conditions read.
    pub params: Bitmapset,
}

impl Level {
    fn new(s: &mut Session, es: &Rc<EState>, n: &PartitionedRelPruneInfo) -> SqlResult<Level> {
        let table = es.relation(s, n.rtindex)?.oid;
        let (key, desc) = (need_partition_key(s, table)?, partition_desc(s, table, false)?);
        // A partition added after the plan was made has no plan.
        let place = |list: &[i32], oid| {
            let at = n.relid_map.iter().position(|r| *r == oid)?;
            usize::try_from(*list.get(at)?).ok()
        };
        let plans: Vec<_> = desc.oids.iter().map(|o| place(&n.subplan_map, *o)).collect();
        let levels = desc.oids.iter().map(|o| place(&n.subpart_map, *o)).collect::<Vec<_>>();
        let numbers = desc.oids.iter().map(|o| place(&n.leafpart_rti_map, *o)).collect();
        let present = if n.relid_map == desc.oids {
            n.present_parts.clone()
        } else {
            (0..desc.oids.len()).filter(|i| plans[*i].is_some() || levels[*i].is_some()).collect()
        };
        Ok(Level {
            key,
            desc,
            plans,
            levels,
            numbers,
            present,
            initial: n.initial_pruning_steps.clone(),
            running: n.exec_pruning_steps.clone(),
            programs: HashMap::default(),
        })
    }

    fn matching(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        starting: bool,
    ) -> SqlResult<Bitmapset> {
        let steps = if starting { &self.initial } else { &self.running };
        if steps.is_empty() {
            return Ok(self.present.clone());
        }
        let programs = &mut self.programs;
        matching_partitions(s, &self.key, &self.desc, steps, &mut |s, step, column, node| {
            let program = match programs.entry((step, column)) {
                std::collections::hash_map::Entry::Occupied(known) => known.into_mut(),
                std::collections::hash_map::Entry::Vacant(place) => {
                    place.insert(Program::new(s, &Env::new(es), node)?)
                }
            };
            program.eval(s, &Context::new(es))
        })
    }
}

impl Pruner {
    fn new(s: &mut Session, es: &Rc<EState>, info: &PartitionPruneInfo) -> SqlResult<Pruner> {
        let mut params = Bitmapset::new();
        let mut tables = Vec::with_capacity(info.prune_infos.len());
        for table in &info.prune_infos {
            let Node::List(levels) = table else {
                return Err(SqlError::internal("the pruning of a table is not a list"));
            };
            let mut built = Vec::with_capacity(levels.len());
            for level in levels {
                let Node::PartitionedRelPruneInfo(level) = level else {
                    return Err(SqlError::internal("the pruning of a table is not of partitions"));
                };
                params = params.union(&level.execparamids);
                built.push(Level::new(s, es, level)?);
            }
            tables.push(built);
        }
        Ok(Pruner { tables, others: info.other_subplans.clone(), params })
    }

    /// The pruning `at` of the statement: what is left to do while the plan runs, if anything, and the plans that were not
    /// left out when it started.
    pub fn of(
        s: &mut Session,
        es: &Rc<EState>,
        at: usize,
        relids: &Bitmapset,
        plans: usize,
    ) -> SqlResult<(Option<Pruner>, Bitmapset)> {
        let stmt = es.stmt.clone();
        let Some(Node::PartitionPruneInfo(info)) = stmt.part_prune_infos.get(at) else {
            return Err(SqlError::internal(format!("there is no partition pruning {at}")));
        };
        if info.relids != *relids {
            let list = |set: &Bitmapset| {
                let members: Vec<_> = set.iter().map(|m| format!(" {m}")).collect();
                format!("(b{})", members.concat())
            };
            return Err(SqlError::internal(format!(
                "wrong pruneinfo with relids={} found at part_prune_index={at} contained in plan node \
                 with relids={}",
                list(&info.relids),
                list(relids)
            )));
        }
        if es.purpose == Purpose::ShowGeneric {
            // The parameters have no values, so every plan is shown.
            return Ok((None, (0..plans).collect()));
        }
        let mut pruner = Pruner::new(s, es, info)?;
        let starts = pruner.tables.iter().flatten().any(|l| !l.initial.is_empty());
        let known = es.pruned.borrow().get(&at).cloned();
        let initial = match known {
            Some(known) => known,
            None if starts => pruner.find(s, es, true)?,
            None => (0..plans).collect(),
        };
        // The steps of each moment have their own numbers.
        for level in pruner.tables.iter_mut().flatten() {
            level.programs.clear();
        }
        let runs = pruner.tables.iter().flatten().any(|l| !l.running.is_empty());
        Ok((runs.then_some(pruner), initial))
    }

    /// Prunes what can be when the statement starts (`ExecDoInitialPruning`).
    pub fn start(s: &mut Session, es: &Rc<EState>) -> SqlResult<()> {
        if es.purpose == Purpose::ShowGeneric {
            return Ok(());
        }
        let stmt = es.stmt.clone();
        for (at, info) in stmt.part_prune_infos.iter().enumerate() {
            let Node::PartitionPruneInfo(info) = info else {
                return Err(SqlError::internal(format!("there is no partition pruning {at}")));
            };
            let mut pruner = Pruner::new(s, es, info)?;
            if pruner.tables.iter().flatten().all(|l| l.initial.is_empty()) {
                continue;
            }
            let plans = pruner.find(s, es, true)?;
            for level in pruner.tables.iter().flatten() {
                for (plan, number) in level.plans.iter().zip(&level.numbers) {
                    let (Some(plan), Some(number)) = (plan, number) else { continue };
                    if *number > 0 && !plans.contains(*plan) {
                        es.left_out.borrow_mut().insert(*number);
                    }
                }
            }
            es.pruned.borrow_mut().insert(at, plans);
        }
        Ok(())
    }

    /// The plans that can have rows with the parameters as they are now.
    pub fn matching(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<Bitmapset> {
        self.find(s, es, false)
    }

    fn find(&mut self, s: &mut Session, es: &Rc<EState>, starting: bool) -> SqlResult<Bitmapset> {
        let mut plans = self.others.clone();
        for table in &mut self.tables {
            let mut left = vec![0];
            while let Some(at) = left.pop() {
                let Some(level) = table.get_mut(at) else { continue };
                for part in level.matching(s, es, starting)?.iter() {
                    if let Some(plan) = level.plans[part] {
                        plans.insert(plan);
                    } else {
                        left.extend(level.levels[part]);
                    }
                }
            }
        }
        Ok(plans)
    }
}
