//! The partition each new row goes to. Translated from the routing of rows of executor/execPartition.c of the reference (see
//! NOTICE).

use std::collections::hash_map::Entry;
use std::rc::Rc;

use teseladb_rel_catalog::lock::ROW_EXCLUSIVE;
use teseladb_rel_core::ids::pg_class;
use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::{Datum, HashMap, Oid, Relation, Row, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::partition::{
    AttributeMap, PartitionDesc, PartitionKey, map_by_name, map_by_name_if_needed, map_variables,
    need_partition_key, partition_ancestors, partition_desc,
};
use teseladb_rel_nodes::{CmdType, Node, OnConflictAction};

use super::conflict::{Conflict, OnConflict};
use super::describe::{key_of_partitions, of_table};
use super::recheck::one_snapshot;
use super::replica::check_command_identity;
use super::target::{Target, check_relation, mapped};
use super::write::Writer;
use crate::expr::{Context, Env, Program};
use crate::state::{EState, SlotData};

/// A table with partitions on the way of a row.
struct Dispatch {
    rel: Rc<Relation>,
    key: Rc<PartitionKey>,
    desc: Rc<PartitionDesc>,
    /// The expressions of its key; `None` for a column.
    programs: Vec<Option<Program>>,
    /// How its columns are found in a row of the table above it.
    from_parent: Option<AttributeMap>,
    /// For the constraint of a partition by default that has others.
    target: Option<Target>,
}

/// What the statement says of its first table, for the partitions it does not name.
pub(super) struct Template {
    pub rel: Rc<Relation>,
    pub rti: u32,
    pub options: Vec<Node>,
    pub returning: Vec<Node>,
    pub conflict: Option<OnConflict>,
    /// The columns of the plan.
    pub source: Rc<teseladb_rel_core::TupleDesc>,
}

/// Where the rows of a statement go.
#[derive(Default)]
pub(super) struct Routes {
    dispatch: HashMap<Oid, Dispatch>,
    /// The tables ready to take rows, by their place among those of the statement.
    leaves: HashMap<Oid, usize>,
}

/// Opens a partition that the statement did not name, to write in it. Nothing is read of it before the lock: whoever had it
/// may have changed which rows it takes.
fn opened(s: &mut Session, table: Oid) -> SqlResult<Rc<Relation>> {
    s.txn().lock_table(s, table, ROW_EXCLUSIVE, WaitPolicy::Block)?;
    s.relation(table)
}

impl Dispatch {
    fn new(
        s: &mut Session,
        es: &Rc<EState>,
        rel: Rc<Relation>,
        above: Option<(&Relation, &Target)>,
    ) -> SqlResult<Dispatch> {
        let key = need_partition_key(s, rel.oid)?;
        // A transaction with one snapshot can still use a partition that is being detached.
        let omits_detached = !one_snapshot(s);
        let desc = partition_desc(s, rel.oid, omits_detached)?;
        let env = Env { scan: Some(rel.desc.clone()), ..Env::new(es) };
        let mut programs = Vec::with_capacity(key.columns.len());
        for column in &key.columns {
            let expr = column.expr.clone();
            programs.push(expr.map(|e| Program::prepared(s, &env, e)).transpose()?);
        }
        let (mut from_parent, mut target) = (None, None);
        if let Some((parent, root)) = above {
            from_parent = map_by_name_if_needed(s, &parent.desc, &rel.desc, false)?;
            target = Some(Target::child(s, rel.clone(), 0, root)?);
        }
        Ok(Dispatch { rel, key, desc, programs, from_parent, target })
    }

    /// The key of a row (`FormPartitionKeyDatum`).
    fn values(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        row: &SlotData,
    ) -> SqlResult<Vec<Option<Datum>>> {
        let cx = Context::new(es).scan(row);
        let mut values = Vec::with_capacity(self.programs.len());
        for (column, program) in self.key.columns.iter().zip(&mut self.programs) {
            values.push(match program {
                Some(program) => program.eval(s, &cx)?,
                None => row.row.get(column.attribute).cloned(),
            });
        }
        Ok(values)
    }
}

impl Writer {
    /// The table a row for the target `root` goes to, and the row as one of that table (`ExecFindPartition`).
    pub fn route(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        root: usize,
        row: Row,
    ) -> SqlResult<(usize, Row)> {
        let whole = SlotData { row, system: None };
        let target = &mut self.targets[root];
        if !target.in_partition(s, es, &whole)? {
            return Err(target.partition_error(s, &whole)?);
        }
        let mut table = target.rel.oid;
        if let Entry::Vacant(first) = self.routes.dispatch.entry(table) {
            first.insert(Dispatch::new(s, es, target.rel.clone(), None)?);
        }
        let mut slot = whole.clone();
        loop {
            s.check()?;
            let missing = || SqlError::internal("a table with partitions is not ready");
            let dispatch = self.routes.dispatch.get_mut(&table).ok_or_else(missing)?;
            let values = dispatch.values(s, es, &slot)?;
            let Some(place) = dispatch.desc.find(s, &dispatch.key, &values)? else {
                return Err(no_partition(s, &dispatch.rel, &dispatch.key, &values)?);
            };
            let next = dispatch.desc.oids[place];
            let by_default =
                dispatch.desc.bounds.as_ref().is_some_and(|b| b.default_index == Some(place));
            if dispatch.desc.is_leaf[place] {
                let at = match self.routes.leaves.get(&next) {
                    Some(at) => *at,
                    None => self.add_leaf(s, es, root, next)?,
                };
                let target = &mut self.targets[at];
                let row = target.row_from_root(whole.row);
                if by_default {
                    let row = SlotData { row: row.clone(), system: None };
                    if !target.in_partition(s, es, &row)? {
                        return Err(target.partition_error(s, &row)?);
                    }
                }
                return Ok((at, row));
            }
            if !self.routes.dispatch.contains_key(&next) {
                let (above, rel) = (self.routes.dispatch[&table].rel.clone(), opened(s, next)?);
                let below = Dispatch::new(s, es, rel, Some((&above, &self.targets[root])))?;
                self.routes.dispatch.insert(next, below);
            }
            let below = self.routes.dispatch.get_mut(&next).ok_or_else(missing)?;
            slot.row = mapped(below.from_parent.as_ref(), slot.row);
            if by_default
                && let Some(target) = &mut below.target
                && !target.in_partition(s, es, &slot)?
            {
                return Err(target.partition_error(s, &slot)?);
            }
            table = next;
        }
    }

    /// Makes a partition ready to take rows (`ExecInitPartitionInfo`).
    fn add_leaf(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        root: usize,
        table: Oid,
    ) -> SqlResult<usize> {
        let conflict = self.template.as_ref().and_then(|t| t.conflict.as_ref());
        let updates = conflict.is_some_and(|c| c.action == OnConflictAction::OnconflictUpdate);
        // It may be one of those the statement changes.
        let changed = self.targets.iter().position(|t| t.rel.oid == table && t.root.is_some());
        let at = match changed {
            Some(at) => {
                if self.targets[at].foreign.is_none() {
                    check_relation(s, &mut self.targets[at], CmdType::CmdInsert, &[])?;
                    check_updated(s, &self.targets[at].rel, updates)?;
                }
                at
            }
            None => {
                let rel = opened(s, table)?;
                let mut target = Target::child(s, rel, 0, &self.targets[root])?;
                target.load_triggers(s, es)?;
                check_relation(s, &mut target, CmdType::CmdInsert, &[])?;
                check_updated(s, &target.rel, updates)?;
                if let Some(template) = &self.template {
                    template.fill(s, es, &mut target, false)?;
                }
                self.targets.push(target);
                self.targets.len() - 1
            }
        };
        let template = self.template.take();
        let opened = self.open_inserts(s, es, at, template.as_ref());
        self.template = template;
        opened?;
        self.routes.leaves.insert(table, at);
        Ok(at)
    }
}

impl Template {
    /// The checks of the views and what `RETURNING` gives.
    pub fn lists(&self) -> (&[Node], &[Node]) {
        (&self.options, &self.returning)
    }

    /// Gives to a table what the statement says of its first one.
    pub fn fill(
        &self,
        s: &mut Session,
        es: &Rc<EState>,
        target: &mut Target,
        missing_ok: bool,
    ) -> SqlResult<()> {
        let map = map_by_name(s, &target.rel.desc, &self.rel.desc, missing_ok)?;
        let row_type = target.rel.row.oid(pg_class::RELTYPE)?;
        let first = self.rti as i32;
        let env = Env { outer: Some(self.source.clone()), ..super::returning_env(target, es) };
        let mut options = self.options.clone();
        map_variables(&mut options, first, &map, row_type)?;
        target.check_options(s, &env, &options)?;
        if !self.returning.is_empty() {
            let mut returning = self.returning.clone();
            map_variables(&mut returning, first, &map, row_type)?;
            target.returns(s, &env, &returning)?;
        }
        if let Some(conflict) = &self.conflict {
            let conflict = conflict.for_partition(first, &map, row_type)?;
            let arbiters = arbiters_of(s, &target.rel, &conflict.arbiters)?;
            target.conflict = Some(Conflict::new(s, es, &conflict, arbiters, target)?);
        }
        Ok(())
    }
}

/// Fails for a partition that cannot take the updates of an `INSERT` that finds its key.
fn check_updated(s: &mut Session, rel: &Rc<Relation>, updates: bool) -> SqlResult<()> {
    if !updates || rel.kind != pg_class::RELKIND_RELATION {
        return Ok(());
    }
    check_command_identity(s, rel, CmdType::CmdUpdate)
}

/// The indexes of a partition that are parts of some indexes of a table above it.
fn arbiters_of(s: &mut Session, rel: &Relation, above: &[Oid]) -> SqlResult<Vec<Oid>> {
    let mut arbiters = Vec::new();
    if above.is_empty() {
        return Ok(arbiters);
    }
    for index in &rel.indexes {
        let ancestors = partition_ancestors(s, *index)?;
        if ancestors.iter().any(|a| above.contains(a)) {
            arbiters.push(*index);
        }
    }
    if arbiters.len() != above.len() {
        return Err(SqlError::internal("invalid arbiter index list"));
    }
    Ok(arbiters)
}

#[cold]
fn no_partition(
    s: &mut Session,
    rel: &Relation,
    key: &PartitionKey,
    values: &[Option<Datum>],
) -> SqlResult<SqlError> {
    let message = format!("no partition of relation \"{}\" found for row", rel.name);
    let error = SqlError::new(states::CHECK_VIOLATION, message);
    let error = match key_of_partitions(s, rel, key, values)? {
        Some(text) => error.detail(format!("Partition key of the failing row contains {text}.")),
        None => error,
    };
    Ok(of_table(s, rel, error))
}
