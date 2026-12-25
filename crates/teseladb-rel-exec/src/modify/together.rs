//! New rows that wait to be written together. Translated from `CopyMultiInsertInfo` of commands/copyfrom.c of the reference (see
//! NOTICE), which does it for `COPY`; here an `INSERT` does it too, because each write waits for the log.

use std::ops::ControlFlow;
use std::rc::Rc;

use teseladb_rel_core::ids::{pg_language, pg_proc};
use teseladb_rel_core::services::{Isolation, RowId, WriteOutcome};
use teseladb_rel_core::trigger::{TriggerOp, TriggerWhen};
use teseladb_rel_core::{CacheId, Datum, Oid, Row, Session, SqlError, SqlResult};
use teseladb_rel_nodes::pipeline::MOST_WAITING;
use teseladb_rel_nodes::{CmdType, Flow, ModifyTable, Node, OnConflictAction, Visitor, WCOKind};

use super::changes::{Does, Origin, Ready, Settled};
use super::target::Target;
use super::write::Writer;
use crate::lookup::operator_function;
use crate::state::{EState, Slot, SlotData, System};

/// About how many bytes the rows that wait may have.
pub(super) const MOST_BYTES: usize = 1 << 20;

/// The functions whose result changes from a call to the next one and that read no table: they do not tell whether the rows
/// before are written.
const BLIND: [&str; 16] = [
    "clock_timestamp",
    "currval",
    "gen_random_bytes",
    "gen_random_uuid",
    "lastval",
    "nextval",
    "pg_sleep",
    "random",
    "random_normal",
    "setseed",
    "setval",
    "timeofday",
    "uuid_generate_v1",
    "uuid_generate_v4",
    "uuidv4",
    "uuidv7",
];

/// A row that waits, with its number among those that came and whether it came through the table with partitions.
struct Waiting {
    /// The row of the plan, for who has to do something else when the key is there.
    plan: Option<Slot>,
    row: SlotData,
    number: u64,
    routed: bool,
}

/// The rows that wait, by their table.
#[derive(Default)]
pub(super) struct Together {
    /// Whether rows may wait: nothing looks at the table while the statement runs.
    pub allowed: bool,
    tables: Vec<(usize, Vec<Waiting>)>,
    rows: usize,
    bytes: usize,
    /// How many rows came.
    came: u64,
    /// The number of the row that could not be written.
    failed: Option<u64>,
}

impl Together {
    pub fn new(allowed: bool) -> Together {
        Together { allowed, ..Together::default() }
    }

    /// Notes that another row came.
    pub fn arrives(&mut self) {
        self.came += 1;
    }

    /// How many rows came after the one that could not be written.
    pub fn behind(&self) -> Option<u64> {
        self.failed.map(|number| self.came - number)
    }

    pub fn is_empty(&self) -> bool {
        self.rows == 0
    }
}

/// Whether an error ends the statement whatever the rows before it have: it was cancelled, there is no room, or the transaction
/// has to begin again.
fn stops(error: &SqlError) -> bool {
    ["40", "53", "57"].iter().any(|class| error.code.as_str().starts_with(class))
}

/// About how many bytes a row has.
pub(super) fn size(row: &Row) -> usize {
    let of = |value: &Option<Datum>| match value {
        Some(Datum::Bytes(bytes)) => bytes.len(),
        Some(_) => size_of::<Datum>(),
        None => 1,
    };
    row.0.iter().map(of).sum()
}

impl Target {
    /// Whether its new rows can be written some at a time: nothing runs, checks or gives each of them once it is written.
    fn takes_together(&mut self) -> bool {
        if let Some(known) = self.together {
            return known;
        }
        let on_insert = |when| self.fires(when, TriggerOp::Insert);
        let each = self.foreign.is_some()
            || self.is_view()
            || self.returning.is_some()
            || self.conflict.as_ref().is_some_and(|conflict| match conflict.action {
                OnConflictAction::OnconflictUpdate => {
                    self.fires(TriggerWhen::Before, TriggerOp::Update)
                }
                action => action != OnConflictAction::OnconflictNothing,
            })
            || self.reads_system
            || on_insert(TriggerWhen::Before)
            || on_insert(TriggerWhen::InsteadOf)
            || self.checks_see
            || self.options.iter().any(|(option, _)| option.kind == WCOKind::WcoViewCheck);
        self.together = Some(!each);
        !each
    }
}

impl Writer {
    /// Leaves a row that is checked to be written with others. Gives it back when it has to go by itself.
    pub fn leave(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        at: usize,
        plan: &Slot,
        (row, routed): (SlotData, bool),
    ) -> SqlResult<Option<SlotData>> {
        if !self.together.allowed || !self.targets[at].takes_together() {
            // The rows go in the order they came.
            self.write_waiting(s, es)?;
            return Ok(Some(row));
        }
        self.targets[at].check_overlaps(s, &row.row)?;
        let plan = self.targets[at].conflict.is_some().then(|| plan.clone());
        if plan.is_none() {
            self.count(es);
        }
        let waits = &mut self.together;
        waits.rows += 1;
        waits.bytes += size(&row.row);
        let waiting = Waiting { plan, row, number: waits.came, routed };
        match waits.tables.iter_mut().find(|(table, _)| *table == at) {
            Some((_, rows)) => rows.push(waiting),
            None => waits.tables.push((at, vec![waiting])),
        }
        if self.together.rows >= MOST_WAITING || self.together.bytes >= MOST_BYTES {
            self.write_waiting(s, es)?;
        }
        Ok(None)
    }

    /// The error of a statement once the rows before the one that failed are written: theirs goes first, as if each had been
    /// written when it came.
    pub fn first_error(&mut self, s: &mut Session, es: &Rc<EState>, error: SqlError) -> SqlError {
        if (self.together.is_empty() && self.changes.is_empty()) || stops(&error) {
            return error;
        }
        self.write_waiting(s, es).err().unwrap_or(error)
    }

    /// Writes the rows that wait, and leaves the triggers after each of them for the end of the statement.
    pub fn write_waiting(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<()> {
        self.write_changes(s, es)?;
        (self.together.rows, self.together.bytes) = (0, 0);
        for (at, waiting) in std::mem::take(&mut self.together.tables) {
            if self.targets[at].conflict.is_some() {
                self.write_or_conflict(s, es, at, waiting)?;
                continue;
            }
            let values: Vec<Row> = waiting.iter().map(|w| w.row.row.clone()).collect();
            let rel = self.targets[at].rel.clone();
            let ids = match s.store().insert_all(s, &rel, &values)? {
                Ok(ids) => ids,
                Err((place, outcome)) => {
                    self.together.failed = waiting.get(place).map(|w| w.number);
                    let WriteOutcome::Duplicate { index, existing } = outcome else {
                        return Err(SqlError::internal("a new row was already there"));
                    };
                    let row = values.get(place).cloned().unwrap_or_default();
                    return Err(self.repeated(s, at, index, &row, existing)?);
                }
            };
            for (id, Waiting { row, number, routed, .. }) in ids.into_iter().zip(waiting) {
                self.note(es, at, &id, Some(&id));
                let row = self.written(s, at, &id, row)?;
                let row = self.as_routed(at, row, routed);
                let fired = self.after_insert(s, es, at, &row);
                if fired.is_err() {
                    self.together.failed = Some(number);
                }
                fired?;
            }
        }
        Ok(())
    }
}

impl Writer {
    /// Writes new rows whose key may be there: those that have it change or are left out, as the statement says.
    fn write_or_conflict(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        at: usize,
        waiting: Vec<Waiting>,
    ) -> SqlResult<()> {
        let rel = self.targets[at].rel.clone();
        let Some(conflict) = &mut self.targets[at].conflict else {
            return Err(SqlError::internal("a table without its ON CONFLICT"));
        };
        let updates = conflict.action == OnConflictAction::OnconflictUpdate;
        let indexes = conflict.refusing(s, &rel)?;
        let mut holders = None;
        // A key that is looked for is not one the transaction read, and there every read of a snapshot is noted as one.
        if waiting.len() > 1 && s.txn().isolation(s) != Isolation::Serializable {
            let rows: Vec<Row> = waiting.iter().map(|w| w.row.row.clone()).collect();
            holders = s.store().holders(s, &rel, &rows, &indexes)?;
        }
        let is_known = holders.is_some();
        let holders = holders.unwrap_or_else(|| vec![None; waiting.len()]);
        let ids: Vec<RowId> = holders.iter().flatten().cloned().collect();
        let mut olds = if updates { self.seen(s, at, &ids)? } else { Vec::new() }.into_iter();
        let mut ready = Vec::with_capacity(waiting.len());
        for (Waiting { plan, row, routed, .. }, holder) in waiting.into_iter().zip(holders) {
            s.check()?;
            let plan = plan.ok_or_else(|| SqlError::internal("a new row without its plan"))?;
            let settled = match holder {
                None if is_known => Settled::Does(Does::Add(row.clone(), routed)),
                None => Settled::Alone,
                Some(id) if updates => {
                    let old = olds.next().flatten();
                    match self.settle_conflict(s, es, at, &row, (id, old)) {
                        // It is said again by the row as it is now.
                        Err(error) if !stops(&error) => Settled::Alone,
                        settled => settled?,
                    }
                }
                // Whoever has the key may be going, or have another one by now: a row by itself waits to know.
                Some(id) if s.store().stays(s, &rel, &id)? => Settled::Nothing,
                Some(_) => Settled::Alone,
            };
            match settled {
                Settled::Nothing => self.counts.conflicts += 1,
                Settled::Does(does) => {
                    let from = match does {
                        Does::Add(..) => Origin::Done,
                        _ => Origin::Conflict(row, routed),
                    };
                    ready.push(Ready { plan, from, does });
                }
                Settled::Alone => {
                    self.make(s, es, at, std::mem::take(&mut ready))?;
                    self.add_one(s, es, at, &plan, (row, routed))?;
                }
            }
        }
        self.make(s, es, at, ready)
    }

    /// A row of the partitioned table goes as it is to a partition with the same columns.
    pub fn as_routed(&self, at: usize, row: Slot, routed: bool) -> Slot {
        match &row.system {
            Some(system) if routed && !self.targets[at].is_mapped() => {
                Slot::with_system(row.row.clone(), System { bare: true, ..system.clone() })
            }
            _ => row,
        }
    }
}

/// Whether nothing a statement works out can see whether the rows before are written.
pub(super) fn is_blind(s: &mut Session, es: &EState, n: &ModifyTable) -> SqlResult<bool> {
    if n.on_conflict_action == OnConflictAction::OnconflictSelect
        || es.stmt.has_modifying_cte
        || es.crosscheck.is_some()
    {
        return Ok(false);
    }
    let mut look = Look { s, strict: false, error: None };
    let mut sees = n.plan.lefttree.as_ref().is_some_and(|below| look.node(below).is_break());
    // What the plan calls apart, and its settings are not of it.
    sees = sees || es.stmt.subplans.iter().any(|plan| look.node(plan).is_break());
    let actions = n.merge_action_lists.iter().filter_map(|list| match list {
        Node::List(list) => Some(list),
        _ => None,
    });
    for action in actions.flatten() {
        let Node::MergeAction(action) = action else { continue };
        let adds = action.command_type == CmdType::CmdInsert;
        sees = sees || action.target_list.iter().any(|node| look.finds(node, !adds));
        sees = sees || action.qual.iter().any(|node| look.finds(node, true));
    }
    // What a change says is worked out again when it goes by itself: it has to say the same.
    let again =
        n.merge_join_conditions.iter().chain(&n.on_conflict_set).chain(&n.on_conflict_where);
    sees = sees || again.into_iter().any(|node| look.finds(node, true));
    look.error.map_or(Ok(!sees), Err)
}

/// Whether an expression can see whether the rows before are written.
pub fn sees_rows(s: &mut Session, node: &Node) -> SqlResult<bool> {
    let mut look = Look { s, strict: false, error: None };
    let sees = look.node(node).is_break();
    look.error.map_or(Ok(sees), Err)
}

/// Looks for a function that may read a table as it is in that moment.
struct Look<'a> {
    s: &'a mut Session,
    /// Whether it looks for any function whose result changes too.
    strict: bool,
    error: Option<SqlError>,
}

impl Visitor for Look<'_> {
    fn node(&mut self, node: &Node) -> Flow {
        match self.reads(node) {
            Ok(false) => node.visit_children(self),
            Ok(true) => ControlFlow::Break(()),
            Err(error) => {
                self.error = Some(error);
                ControlFlow::Break(())
            }
        }
    }
}

impl Look<'_> {
    fn finds(&mut self, node: &Node, strict: bool) -> bool {
        self.strict = strict;
        self.node(node).is_break()
    }

    fn reads(&mut self, node: &Node) -> SqlResult<bool> {
        match node {
            Node::FuncExpr(n) => self.function(n.funcid),
            Node::Aggref(n) => self.function(n.aggfnoid),
            Node::WindowFunc(n) => self.function(n.winfnoid),
            Node::OpExpr(n) => self.operator(n.opno, n.opfuncid),
            Node::DistinctExpr(n) => self.operator(n.opno, n.opfuncid),
            Node::NullIfExpr(n) => self.operator(n.opno, n.opfuncid),
            Node::ScalarArrayOpExpr(n) => self.operator(n.opno, n.opfuncid),
            _ => Ok(false),
        }
    }

    fn operator(&mut self, operator: Oid, function: Oid) -> SqlResult<bool> {
        let function =
            if function.is_valid() { function } else { operator_function(self.s, operator)? };
        self.function(function)
    }

    fn function(&mut self, function: Oid) -> SqlResult<bool> {
        let row = self.s.need(CacheId::Procoid, &[function.into()])?;
        if row.char(pg_proc::PROVOLATILE)? != pg_proc::PROVOLATILE_VOLATILE {
            return Ok(false);
        }
        if self.strict {
            return Ok(true);
        }
        // One that a user wrote may have the same name.
        let ours = [pg_language::INTERNALLANGUAGE_ID, pg_language::CLANGUAGE_ID];
        let is_ours = ours.contains(&row.oid(pg_proc::PROLANG)?);
        Ok(!is_ours || !BLIND.contains(&row.str(pg_proc::PRONAME)?))
    }
}
