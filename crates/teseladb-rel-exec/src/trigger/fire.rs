//! When the triggers of a table run. Translated from `TriggerEnabled` and the `Exec…Triggers` of commands/trigger.c of the
//! reference (see NOTICE).

use std::cell::RefCell;
use std::ops::ControlFlow;
use std::rc::Rc;

use teseladb_rel_core::functions::F_UNIQUE_KEY_RECHECK;
use teseladb_rel_core::ids::pg_class;
use teseladb_rel_core::sites::{RowSite, TriggerSites};
use teseladb_rel_core::trigger::{
    KeyChanges, KeySide, Trigger, TriggerData, TriggerOp, TriggerWhen,
};
use teseladb_rel_core::{HashMap, Oid, Relation, Session, SqlError, SqlResult};
use teseladb_rel_nodes::pipeline::Pipeline;
use teseladb_rel_nodes::{Bitmapset, Flow, INNER_VAR, Node, OUTER_VAR, VisitorMut};

use super::queue::{self, Event};
use super::transition::Capture;
use super::{Triggers, call, protocol};
use crate::expr::{Context, Env, Program, passes};
use crate::modify::{VIRTUAL, condition, expand, schema_of, tree};
use crate::sites::site_of;
use crate::state::{EState, Slot, SlotData};

/// `PRS2_OLD_VARNO` and `PRS2_NEW_VARNO`.
const OLD: i32 = 1;
const NEW: i32 = 2;

/// `TRIGGER_FIRES_ON_ORIGIN`, `TRIGGER_FIRES_ON_REPLICA` and `TRIGGER_DISABLED`.
const ON_ORIGIN: u8 = b'O';
const ON_REPLICA: u8 = b'R';
const DISABLED: u8 = b'D';

/// The number of the lowest system column, for the sets of columns.
const FIRST_COLUMN: i32 = 7;

/// The triggers of a table of a statement.
pub(crate) struct Firing {
    rel: Rc<Relation>,
    pub triggers: Rc<Triggers>,
    /// Their conditions, compiled the first time they are needed.
    conditions: HashMap<Oid, Option<Program>>,
}

/// What a statement did to a row or to a table, for the triggers after it.
#[derive(Clone, Copy)]
pub(crate) struct Changed<'a> {
    pub op: TriggerOp,
    pub old: Option<&'a Slot>,
    pub new: Option<&'a Slot>,
    pub columns: &'a Bitmapset,
    /// The indexes whose keys are looked at again.
    pub recheck: &'a [Oid],
    pub capture: Option<&'a Capture>,
    /// Whether it is part of the way of a row from one partition to another.
    pub moves: bool,
}

/// Gives another number to the table of some columns.
pub(crate) struct Renumber(pub i32, pub i32);

impl VisitorMut for Renumber {
    fn node(&mut self, node: &mut Node) -> Flow {
        match node {
            Node::Var(var) => {
                if var.varno == self.0 {
                    var.varno = self.1;
                }
                ControlFlow::Continue(())
            }
            node => node.visit_children_mut(self),
        }
    }
}

/// Whether the session applies the changes of another one.
fn is_replica(s: &Session) -> bool {
    s.guc.get("session_replication_role").is_some_and(|r| r.eq_ignore_ascii_case("replica"))
}

impl Firing {
    pub fn new(s: &mut Session, rel: Rc<Relation>) -> SqlResult<Firing> {
        let triggers = Triggers::of(s, &rel)?;
        Ok(Firing { rel, triggers, conditions: HashMap::default() })
    }

    pub fn any(&self, when: TriggerWhen, op: TriggerOp) -> bool {
        self.triggers.any(true, when, op)
    }

    pub fn is_empty(&self) -> bool {
        self.triggers.is_empty()
    }

    /// The indexes whose keys some trigger after a row looks at again.
    pub fn deferred_indexes(&self, op: TriggerOp) -> Vec<Oid> {
        let all = self.triggers.at(true, TriggerWhen::After, op).into_iter();
        let all = all.filter(|t| t.function == F_UNIQUE_KEY_RECHECK);
        all.map(|t| t.constraint_index).collect()
    }

    /// Whether a trigger runs for a change (`TriggerEnabled`).
    fn is_enabled(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        trigger: &Trigger,
        (op, columns): (TriggerOp, &Bitmapset),
        (old, new): (Option<&SlotData>, Option<&SlotData>),
    ) -> SqlResult<bool> {
        let quiet = if is_replica(s) { ON_ORIGIN } else { ON_REPLICA };
        if trigger.enabled == quiet || trigger.enabled == DISABLED {
            return Ok(false);
        }
        let changes = |c: &i16| columns.contains((i32::from(*c) + FIRST_COLUMN) as usize);
        if op == TriggerOp::Update
            && !trigger.columns.is_empty()
            && !trigger.columns.iter().any(changes)
        {
            return Ok(false);
        }
        let Some(text) = &trigger.condition else { return Ok(true) };
        if !self.conditions.contains_key(&trigger.oid) {
            let mut node = tree(text)?;
            for (from, to) in [(OLD, INNER_VAR), (NEW, OUTER_VAR)] {
                expand(s, &self.rel, &mut node, from)?;
                let _ = Renumber(from, to).node(&mut node);
            }
            let desc = Some(self.rel.desc.clone());
            let env = Env { inner: desc.clone(), outer: desc, ..Env::new(es) };
            let prepare = s.slot::<Pipeline>().prepare;
            let node = prepare(s, node)?;
            let program = condition(s, &env, Some(&node))?;
            self.conditions.insert(trigger.oid, program);
        }
        let cx = Context::new(es).joined(new, old);
        match self.conditions.get_mut(&trigger.oid) {
            Some(program) => passes(program, s, &cx),
            None => Ok(true),
        }
    }

    fn data(&self, trigger: &Rc<Trigger>, when: TriggerWhen, op: TriggerOp) -> TriggerData {
        TriggerData {
            op,
            when,
            for_each_row: false,
            relation: self.rel.clone(),
            row: None,
            new_row: None,
            trigger: trigger.clone(),
            old_rows: None,
            new_rows: None,
            result: RefCell::default(),
        }
    }

    /// Runs those before the statement, once for all its parts (`ExecBS…Triggers`).
    pub fn before_statement(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        op: TriggerOp,
        columns: &Bitmapset,
    ) -> SqlResult<()> {
        let all = self.triggers.at(false, TriggerWhen::Before, op);
        if all.is_empty() {
            return Ok(());
        }
        if op != TriggerOp::Truncate
            && queue::table_of(s, self.rel.oid, op)?.before_done.replace(true)
        {
            return Ok(());
        }
        for trigger in all {
            if !self.is_enabled(s, es, &trigger, (op, columns), (None, None))? {
                continue;
            }
            if call(s, self.data(&trigger, TriggerWhen::Before, op))?.is_some() {
                return Err(protocol("BEFORE STATEMENT trigger cannot return a value"));
            }
        }
        Ok(())
    }

    /// Leaves those after the statement for its end (`ExecAS…Triggers`).
    pub fn after_statement(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        change: Changed<'_>,
    ) -> SqlResult<()> {
        if !self.triggers.any(false, TriggerWhen::After, change.op) {
            return Ok(());
        }
        if change.op != TriggerOp::Truncate {
            queue::cancel_statement(s, self.rel.oid, change.op)?;
        }
        self.add(s, es, false, change)
    }

    /// Runs those before or in place of a new row or of the change of one, which can give another row. `false` when one of
    /// them leaves it out. `in_partition` says whether a row is of the partition the table is.
    pub fn on_new_row(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        when: TriggerWhen,
        columns: &Bitmapset,
        (old, new): (Option<&SlotData>, &mut SlotData),
        in_partition: &mut dyn FnMut(&mut Session, &SlotData) -> SqlResult<bool>,
    ) -> SqlResult<bool> {
        let op = if old.is_some() { TriggerOp::Update } else { TriggerOp::Insert };
        for trigger in self.triggers.at(true, when, op) {
            if !self.is_enabled(s, es, &trigger, (op, columns), (old, Some(new)))? {
                continue;
            }
            let mut data = TriggerData { for_each_row: true, ..self.data(&trigger, when, op) };
            match old {
                Some(old) => {
                    (data.row, data.new_row) = (Some(old.row.clone()), Some(new.row.clone()));
                }
                None => data.row = Some(new.row.clone()),
            }
            let sites = match old {
                Some(old) => TriggerSites { row: site_of(old), new_row: RowSite::Formed },
                None => TriggerSites { row: RowSite::Formed, ..TriggerSites::default() },
            };
            *s.slot::<TriggerSites>() = sites;
            let Some(mut row) = call(s, data)? else { return Ok(false) };
            if row == new.row {
                continue;
            }
            if when == TriggerWhen::Before {
                for (value, column) in row.0.iter_mut().zip(&self.rel.desc.attributes) {
                    if column.generated == VIRTUAL {
                        *value = None;
                    }
                }
            }
            new.row = row;
            if op == TriggerOp::Insert
                && when == TriggerWhen::Before
                && trigger.is_clone
                && !in_partition(s, new)?
            {
                return Err(self.moved(s, &trigger)?);
            }
        }
        Ok(true)
    }

    #[cold]
    fn moved(&self, s: &mut Session, trigger: &Trigger) -> SqlResult<SqlError> {
        let schema = schema_of(s, &self.rel)?;
        let message =
            "moving row to another partition during a BEFORE FOR EACH ROW trigger is not supported";
        Ok(SqlError::unsupported(message).detail(format!(
            "Before executing trigger \"{}\", the row was to be in partition \"{schema}.{}\".",
            trigger.name, self.rel.name
        )))
    }

    /// Runs those before or in place of taking a row away. `false` when one of them leaves it where it is.
    pub fn on_old_row(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        when: TriggerWhen,
        old: &SlotData,
    ) -> SqlResult<bool> {
        let (op, columns) = (TriggerOp::Delete, Bitmapset::default());
        for trigger in self.triggers.at(true, when, op) {
            if !self.is_enabled(s, es, &trigger, (op, &columns), (Some(old), None))? {
                continue;
            }
            let row = Some(old.row.clone());
            let data = TriggerData { for_each_row: true, row, ..self.data(&trigger, when, op) };
            *s.slot::<TriggerSites>() = TriggerSites { row: site_of(old), ..Default::default() };
            if call(s, data)?.is_none() {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Leaves those after the change of a row for the end of the statement (`ExecAR…Triggers`).
    pub fn after_row(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        change: Changed<'_>,
    ) -> SqlResult<()> {
        if self.any(TriggerWhen::After, change.op) { self.add(s, es, true, change) } else { Ok(()) }
    }

    /// Whether the triggers of some foreign key to the table are its own and not those of a table above it.
    pub fn is_referenced_itself(&self) -> bool {
        let is =
            |t: &Rc<Trigger>| !t.is_clone && KeySide::of(t.function) == Some(KeySide::Referenced);
        self.any(TriggerWhen::After, TriggerOp::Update) && self.triggers.all().any(is)
    }

    /// Whether the change of a row or its end is of interest to a trigger: a foreign key is only looked at when it can fail.
    fn matters(
        &self,
        s: &mut Session,
        trigger: &Trigger,
        for_row: bool,
        change: &Changed<'_>,
    ) -> SqlResult<bool> {
        let has_partitions = self.rel.kind == pg_class::RELKIND_PARTITIONED_TABLE;
        let (old, new) = (change.old, change.new);
        match (KeySide::of(trigger.function), old) {
            // The change of the row in the table with the partitions does what the key asks for.
            (Some(KeySide::Referenced), _)
                if change.moves && change.op == TriggerOp::Delete && trigger.is_clone =>
            {
                Ok(false)
            }
            (Some(KeySide::Referenced), Some(old)) => {
                let needs = s.slot::<KeyChanges>().referenced;
                needs(s, trigger, &self.rel, &old.row, new.map(|r| &r.row))
            }
            // The row added to the other partition is looked at there.
            (Some(KeySide::Referencing), _) if has_partitions => Ok(false),
            (Some(KeySide::Referencing), Some(old)) => {
                let Some(new) = new else {
                    return Err(SqlError::internal("a foreign key looks at a row that is gone"));
                };
                let ours = match &old.system {
                    Some(system) => system.xmin == s.txn().xid(s)?,
                    None => false,
                };
                let needs = s.slot::<KeyChanges>().referencing;
                needs(s, trigger, &self.rel, &old.row, &new.row, ours)
            }
            // The triggers of the partitions already see the row go and come.
            _ => Ok(!(for_row && has_partitions)),
        }
    }

    /// `AfterTriggerSaveEvent`.
    fn add(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        for_row: bool,
        change: Changed<'_>,
    ) -> SqlResult<()> {
        let Changed { op, old, new, columns, recheck, capture, .. } = change;
        let rows = (old.map(|r| &**r), new.map(|r| &**r));
        for trigger in self.triggers.at(for_row, TriggerWhen::After, op) {
            if !self.is_enabled(s, es, &trigger, (op, columns), rows)? {
                continue;
            }
            if matches!(op, TriggerOp::Update | TriggerOp::Delete)
                && !self.matters(s, &trigger, for_row, &change)?
            {
                continue;
            }
            if trigger.function == F_UNIQUE_KEY_RECHECK
                && !recheck.contains(&trigger.constraint_index)
            {
                continue;
            }
            let names = trigger.old_table.is_some() || trigger.new_table.is_some();
            let table = capture.filter(|_| names).and_then(|c| c.table(op));
            let event = Event {
                op,
                for_row,
                rel: self.rel.clone(),
                trigger,
                user: s.user,
                old: old.cloned(),
                new: new.cloned(),
                table,
            };
            queue::add(s, event)?;
        }
        Ok(())
    }
}

/// Empties some tables with their triggers before and after it (`ExecBSTruncateTriggers` and `ExecASTruncateTriggers`).
/// `work` is what empties them.
pub fn truncating(
    s: &mut Session,
    tables: &[Rc<Relation>],
    work: &mut dyn FnMut(&mut Session) -> SqlResult<()>,
) -> SqlResult<()> {
    let es = Rc::new(EState::new(Rc::default(), Rc::new([])));
    let query = queue::begin(s)?;
    let columns = Bitmapset::default();
    let mut all = Vec::with_capacity(tables.len());
    for table in tables {
        all.push(Firing::new(s, table.clone())?);
    }
    for firing in &mut all {
        firing.before_statement(s, &es, TriggerOp::Truncate, &columns)?;
    }
    work(s)?;
    for firing in &mut all {
        let change = Changed {
            op: TriggerOp::Truncate,
            old: None,
            new: None,
            columns: &columns,
            recheck: &[],
            capture: None,
            moves: false,
        };
        firing.after_statement(s, &es, change)?;
    }
    queue::end(s, query)
}
