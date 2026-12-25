//! The triggers of the tables a statement changes. Translated from commands/trigger.c of the reference (see NOTICE).

mod constraints;
mod fire;
mod functions;
mod queue;
mod transition;

use std::rc::Rc;

use crate::instrument::firing;
use teseladb_rel_catalog::forms::{Form, PgTrigger};
use teseladb_rel_core::ids::{pg_class, pg_trigger as tg};
use teseladb_rel_core::trigger::{Trigger, TriggerData, TriggerOp, TriggerWhen};
use teseladb_rel_core::{
    FnCall, FnState, HashMap, Oid, Relation, Row, Session, SqlError, SqlResult, states,
};

pub use constraints::set_constraints;
pub use fire::truncating;
pub(crate) use fire::{Changed, Firing, Renumber};
pub(crate) use functions::FUNCTIONS;
pub(crate) use queue::{begin, end};
pub(crate) use transition::Capture;

/// `TRIGGER_TYPE_LEVEL_MASK` and `TRIGGER_TYPE_TIMING_MASK`.
const LEVEL_AND_TIME: i32 =
    tg::TRIGGER_TYPE_ROW | tg::TRIGGER_TYPE_BEFORE | tg::TRIGGER_TYPE_INSTEAD;

/// The triggers of a table, in the order they run.
#[derive(Debug, Default)]
pub(crate) struct Triggers(Vec<Rc<Trigger>>);

/// Those of the tables used lately.
#[derive(Default)]
struct Cache {
    version: u64,
    tables: HashMap<Oid, Rc<Triggers>>,
}

fn event_bit(op: TriggerOp) -> i32 {
    match op {
        TriggerOp::Insert => tg::TRIGGER_TYPE_INSERT,
        TriggerOp::Delete => tg::TRIGGER_TYPE_DELETE,
        TriggerOp::Update => tg::TRIGGER_TYPE_UPDATE,
        TriggerOp::Truncate => tg::TRIGGER_TYPE_TRUNCATE,
    }
}

/// `TRIGGER_TYPE_MATCHES`.
fn matches(trigger: &Trigger, for_row: bool, when: TriggerWhen, op: TriggerOp) -> bool {
    let level = if for_row { tg::TRIGGER_TYPE_ROW } else { tg::TRIGGER_TYPE_STATEMENT };
    let time = match when {
        TriggerWhen::Before => tg::TRIGGER_TYPE_BEFORE,
        TriggerWhen::After => tg::TRIGGER_TYPE_AFTER,
        TriggerWhen::InsteadOf => tg::TRIGGER_TYPE_INSTEAD,
    };
    let event = event_bit(op);
    i32::from(trigger.kind) & (LEVEL_AND_TIME | event) == level | time | event
}

/// The arguments, each one ended by a zero.
fn arguments(row: &PgTrigger) -> SqlResult<Vec<String>> {
    if row.tgnargs <= 0 {
        return Ok(Vec::new());
    }
    let missing = || {
        let message = format!("tgargs is null in trigger for relation \"{}\"", row.tgrelid);
        SqlError::internal(message)
    };
    let bytes = row.tgargs.as_ref().ok_or_else(missing)?.as_bytes()?;
    let parts = bytes.split(|b| *b == 0).take(row.tgnargs as usize);
    Ok(parts.map(|p| String::from_utf8_lossy(p).into_owned()).collect())
}

fn trigger_of(row: &Row) -> SqlResult<Trigger> {
    let row = PgTrigger::of(row)?;
    Ok(Trigger {
        oid: row.oid,
        function: row.tgfoid,
        kind: row.tgtype,
        enabled: row.tgenabled,
        internal: row.tgisinternal,
        is_clone: row.tgparentid.is_valid(),
        constraint_relation: row.tgconstrrelid,
        constraint_index: row.tgconstrindid,
        constraint: row.tgconstraint,
        deferrable: row.tgdeferrable,
        initially_deferred: row.tginitdeferred,
        arguments: arguments(&row)?,
        name: row.tgname,
        columns: row.tgattr.0,
        condition: row.tgqual,
        old_table: row.tgoldtable,
        new_table: row.tgnewtable,
    })
}

impl Triggers {
    /// Those of a relation (`RelationBuildTriggers`).
    pub fn of(s: &mut Session, rel: &Relation) -> SqlResult<Rc<Triggers>> {
        if !rel.row.bool(pg_class::RELHASTRIGGERS)? {
            return Ok(Rc::default());
        }
        let version = s.catalog().version(s);
        let cache = s.slot::<Cache>();
        if cache.version != version {
            *cache = Cache { version, tables: HashMap::default() };
        }
        if let Some(found) = cache.tables.get(&rel.oid) {
            return Ok(found.clone());
        }
        let filter = [(tg::TGRELID, rel.oid.into())];
        let rows = s.catalog().known(s, PgTrigger::CATALOG, &filter)?;
        let all = rows.iter().map(|r| trigger_of(r).map(Rc::new));
        let mut all = all.collect::<SqlResult<Vec<_>>>()?;
        all.sort_by(|a, b| a.name.cmp(&b.name));
        let found = Rc::new(Triggers(all));
        s.slot::<Cache>().tables.insert(rel.oid, found.clone());
        Ok(found)
    }

    /// Those that run at a moment.
    fn at(&self, for_row: bool, when: TriggerWhen, op: TriggerOp) -> Vec<Rc<Trigger>> {
        self.0.iter().filter(|t| matches(t, for_row, when, op)).cloned().collect()
    }

    /// The one with an identifier.
    fn find(&self, oid: Oid) -> Option<Rc<Trigger>> {
        self.0.iter().find(|t| t.oid == oid).cloned()
    }

    fn all(&self) -> impl Iterator<Item = &Rc<Trigger>> {
        self.0.iter()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn any(&self, for_row: bool, when: TriggerWhen, op: TriggerOp) -> bool {
        self.0.iter().any(|t| matches(t, for_row, when, op))
    }

    /// Whether some of them names the rows an event takes away, and the ones it leaves.
    fn names_rows(&self, op: TriggerOp) -> (bool, bool) {
        let event = event_bit(op);
        let of = || self.0.iter().filter(|t| i32::from(t.kind) & event != 0);
        (of().any(|t| t.old_table.is_some()), of().any(|t| t.new_table.is_some()))
    }
}

/// How many triggers are running one inside another.
#[derive(Default)]
struct Depth(i32);

/// Calls the function of a trigger. Gives the row it does (`ExecCallTriggerFunc`).
fn call(s: &mut Session, data: TriggerData) -> SqlResult<Option<Row>> {
    s.check_stack()?;
    let info = s.function(data.trigger.function)?;
    let data = Rc::new(data);
    let mut state = FnState { context: Some(data.clone()), ..FnState::default() };
    let mut call = FnCall { args: &[], collation: Oid::INVALID, info: &info, state: &mut state };
    s.slot::<Depth>().0 += 1;
    let done = firing(s, data.relation.oid, &data.trigger, |s| s.invoke(&mut call));
    s.slot::<Depth>().0 -= 1;
    done?;
    Ok(data.result.borrow_mut().take())
}

/// The error of a function that does not do what its trigger needs.
#[cold]
fn protocol(message: impl Into<String>) -> SqlError {
    SqlError::new(states::E_R_I_E_TRIGGER_PROTOCOL_VIOLATED, message.into())
}

/// `has_row_triggers`: whether something runs here for each row of a table that is changed.
pub fn has_row_triggers(s: &mut Session, table: &Rc<Relation>, op: TriggerOp) -> SqlResult<bool> {
    let firing = Firing::new(s, table.clone())?;
    Ok(firing.any(TriggerWhen::Before, op) || firing.any(TriggerWhen::After, op))
}
