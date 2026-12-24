//! The triggers that wait for the end of a statement or of the transaction. Translated from the queue of events of
//! commands/trigger.c of the reference (see NOTICE).
//!
//! An event keeps the rows it is of: the store finds only the last version of a row.

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_rel_core::security::{SecurityContext, as_user};
use teseladb_rel_core::sites::{RowSite, TriggerSites};
use teseladb_rel_core::table_use::TablesInUse;
use teseladb_rel_core::trigger::{Trigger, TriggerData, TriggerOp, TriggerPlaces, TriggerWhen};
use teseladb_rel_core::{Oid, Relation, Session, SqlError, SqlResult, states};

use super::Triggers;
use super::transition::TableData;
use crate::sites::site_of;
use crate::state::Slot;

/// A trigger to run.
pub(super) struct Event {
    pub op: TriggerOp,
    pub for_row: bool,
    pub rel: Rc<Relation>,
    pub trigger: Rc<Trigger>,
    /// Who made the change.
    pub user: Oid,
    pub old: Option<Slot>,
    pub new: Option<Slot>,
    pub table: Option<Rc<TableData>>,
}

/// How far an event has got. The number is that of the round that runs it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Progress {
    Waiting,
    Firing(u64),
    Done(u64),
}

#[derive(Clone)]
struct Queued {
    event: Rc<Event>,
    progress: Progress,
}

/// What the statements at a depth left (`AfterTriggersQueryData`).
#[derive(Default)]
struct Query {
    events: Vec<Queued>,
    tables: Vec<Rc<TableData>>,
}

/// What `SET CONSTRAINTS` said.
#[derive(Clone, Default)]
pub(super) struct Constraints {
    /// For all of them.
    pub all: Option<bool>,
    /// For some triggers.
    pub each: Vec<(Oid, bool)>,
}

/// What to go back to when a transaction inside another is undone.
struct Level {
    depth: usize,
    constraints: Constraints,
    events: usize,
    queries: usize,
    round: u64,
}

/// The queue of a session (`AfterTriggersData`).
#[derive(Default)]
struct Queue {
    /// Whether the end of the transaction is waited for.
    waits: bool,
    round: u64,
    constraints: Constraints,
    /// What waits for the end of the transaction.
    events: Vec<Queued>,
    /// The statements in course, one inside another.
    queries: Vec<Query>,
    levels: Vec<Level>,
}

impl Queue {
    /// Whether a trigger waits for the end of the transaction (`afterTriggerCheckState`).
    fn is_deferred(&self, trigger: &Trigger) -> bool {
        if !trigger.deferrable {
            return false;
        }
        let one = self.constraints.each.iter().find(|(oid, _)| *oid == trigger.oid);
        one.map(|(_, deferred)| *deferred)
            .or(self.constraints.all)
            .unwrap_or(trigger.initially_deferred)
    }

    fn list(&mut self, query: Option<usize>) -> Option<&mut Vec<Queued>> {
        match query {
            Some(at) => self.queries.get_mut(at).map(|q| &mut q.events),
            None => Some(&mut self.events),
        }
    }

    /// Chooses the events of a list to run now (`afterTriggerMarkEvents`). Those of a statement that wait for the end of the
    /// transaction go to its list. Gives whether there is any to run, and whether some were moved.
    fn mark(&mut self, query: Option<usize>, only_now: bool) -> (bool, bool) {
        let mut list = self.list(query).map(std::mem::take).unwrap_or_default();
        let (mut found, mut moved) = (false, false);
        for queued in &mut list {
            if queued.progress != Progress::Waiting {
                continue;
            }
            if !only_now || !self.is_deferred(&queued.event.trigger) {
                queued.progress = Progress::Firing(self.round);
                found = true;
            } else if query.is_some() {
                self.events.push(queued.clone());
                queued.progress = Progress::Done(self.round);
                moved = true;
            }
        }
        if let Some(place) = self.list(query) {
            *place = list;
        }
        (found, moved)
    }

    fn go_back(&mut self, level: Level) {
        self.queries.truncate(level.queries);
        self.events.truncate(level.events);
        self.constraints = level.constraints;
        for queued in &mut self.events {
            if let Progress::Firing(round) | Progress::Done(round) = queued.progress
                && round >= level.round
            {
                queued.progress = Progress::Waiting;
            }
        }
    }
}

fn outside(what: &str) -> SqlError {
    SqlError::internal(format!("{what}() called outside of query"))
}

/// Starts to follow the transaction in course, and the ones inside it.
fn follow(s: &mut Session) -> SqlResult<()> {
    let txn = s.txn();
    let depth = txn.depth(s);
    let queue = s.slot::<Queue>();
    let known = queue.levels.last().map_or(usize::from(queue.waits), |l| l.depth);
    if depth <= known {
        return Ok(());
    }
    let first = !std::mem::replace(&mut queue.waits, true);
    if depth > 1 {
        let level = Level {
            depth,
            constraints: queue.constraints.clone(),
            events: queue.events.len(),
            queries: queue.queries.len(),
            round: queue.round,
        };
        queue.levels.push(level);
        wait_level(s, depth)?;
    }
    if first {
        txn.at_end(s, Box::new(end_transaction));
    }
    Ok(())
}

fn wait_level(s: &mut Session, depth: usize) -> SqlResult<()> {
    s.txn().at_sub_end(s, Box::new(move |s, joined| end_level(s, depth, joined)))
}

/// A transaction inside another ended (`AfterTriggerEndSubXact`).
fn end_level(s: &mut Session, depth: usize, joined: bool) -> SqlResult<()> {
    let now = s.txn().depth(s);
    let queue = s.slot::<Queue>();
    let Some(at) = queue.levels.iter().position(|l| l.depth >= depth) else { return Ok(()) };
    let Some(level) = queue.levels.drain(at..).next() else { return Ok(()) };
    if !joined {
        queue.go_back(level);
        return Ok(());
    }
    // The one that holds it goes back to the same place, unless it had its own before.
    let holder = depth - 1;
    let is_known = queue.levels.last().is_some_and(|l| l.depth >= holder);
    if holder > 1 && !is_known && now < depth {
        queue.levels.push(Level { depth: holder, ..level });
        wait_level(s, holder)?;
    }
    Ok(())
}

/// Runs what waited for the end of the transaction, and forgets everything (`AfterTriggerFireDeferred` and
/// `AfterTriggerEndXact`).
fn end_transaction(s: &mut Session, commits: bool) -> SqlResult<()> {
    let done = if commits { fire_deferred(s, false) } else { Ok(()) };
    *s.slot::<Queue>() = Queue::default();
    done
}

/// Runs the events of the list of the transaction with a snapshot of their own.
pub(super) fn fire_deferred(s: &mut Session, only_now: bool) -> SqlResult<()> {
    if s.slot::<Queue>().events.is_empty() {
        return Ok(());
    }
    let txn = s.txn();
    let snapshot = txn.statement_snapshot(s)?;
    txn.push_snapshot(s, snapshot);
    let done = fire_rounds(s, None, only_now);
    txn.pop_snapshot(s);
    done?;
    let queue = s.slot::<Queue>();
    if queue.levels.is_empty() {
        queue.events.retain(|q| !matches!(q.progress, Progress::Done(_)));
    }
    Ok(())
}

/// Runs the events of a list, and those that running them adds, until there are none.
fn fire_rounds(s: &mut Session, query: Option<usize>, only_now: bool) -> SqlResult<()> {
    loop {
        let queue = s.slot::<Queue>();
        let round = queue.round;
        let (found, moved) = queue.mark(query, only_now);
        if moved && s.slot::<SecurityContext>().restricted {
            let message = "cannot fire deferred trigger within security-restricted operation";
            return Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, message));
        }
        if !found {
            return Ok(());
        }
        s.slot::<Queue>().round += 1;
        if fire_round(s, query, round)? {
            return Ok(());
        }
    }
}

/// Runs the events of a round. Gives whether none is left (`afterTriggerInvokeEvents`).
fn fire_round(s: &mut Session, query: Option<usize>, round: u64) -> SqlResult<bool> {
    let (mut at, mut all) = (0, true);
    while let Some(queued) = s.slot::<Queue>().list(query).and_then(|l| l.get(at)).cloned() {
        if queued.progress == Progress::Firing(round) {
            s.check()?;
            fire(s, &queued.event)?;
            if let Some(q) = s.slot::<Queue>().list(query).and_then(|l| l.get_mut(at)) {
                q.progress = Progress::Done(round);
            }
        } else if !matches!(queued.progress, Progress::Done(_)) {
            all = false;
        }
        at += 1;
    }
    Ok(all)
}

/// Runs a trigger as who made the change (`AfterTriggerExecute`). One dropped since the event was added does nothing.
fn fire(s: &mut Session, event: &Event) -> SqlResult<()> {
    let relation = s.relation(event.rel.oid)?;
    let Some(trigger) = Triggers::of(s, &relation)?.find(event.trigger.oid) else { return Ok(()) };
    let row = |slot: &Option<Slot>| slot.as_ref().map(|r| r.row.clone());
    let (first, second) = match event.op {
        TriggerOp::Insert => (&event.new, &None),
        _ => (&event.old, &event.new),
    };
    let names = |name: &Option<String>| event.table.as_ref().filter(|_| name.is_some());
    let data = TriggerData {
        op: event.op,
        when: TriggerWhen::After,
        for_each_row: event.for_row,
        relation,
        row: row(first),
        new_row: row(second),
        trigger: trigger.clone(),
        old_rows: names(&trigger.old_table).map(|t| t.old_rows()),
        new_rows: names(&trigger.new_table).map(|t| t.new_rows()),
        result: RefCell::default(),
    };
    let written = Written(event.new.clone());
    let before = std::mem::replace(s.slot::<Written>(), written);
    let place = |row: &Option<Slot>| Some(row.as_ref()?.system.as_ref()?.id.clone());
    let places = TriggerPlaces { old: place(&event.old), new: place(&event.new) };
    let places = std::mem::replace(s.slot::<TriggerPlaces>(), places);
    let site = |row: &Option<Slot>| row.as_ref().map_or(RowSite::Unknown, |r| site_of(r));
    let sites = TriggerSites { row: site(first), new_row: site(second) };
    *s.slot::<TriggerSites>() = sites;
    let done = if s.user == event.user {
        super::call(s, data)
    } else {
        let limits = SecurityContext { local_user: true, ..SecurityContext::default() };
        as_user(s, event.user, limits, |s| super::call(s, data))
    };
    *s.slot::<Written>() = before;
    *s.slot::<TriggerPlaces>() = places;
    done.map(drop)
}

/// The new row of the event in course with its place in the table, for the functions of the constraints.
#[derive(Clone, Default)]
pub(crate) struct Written(pub Option<Slot>);

/// A statement that changes rows starts (`AfterTriggerBeginQuery`). Gives its depth, for [`end`].
pub(crate) fn begin(s: &mut Session) -> SqlResult<usize> {
    follow(s)?;
    let queries = &mut s.slot::<Queue>().queries;
    queries.push(Query::default());
    Ok(queries.len() - 1)
}

/// It ends: runs what waits for it (`AfterTriggerEndQuery`).
pub(crate) fn end(s: &mut Session, query: usize) -> SqlResult<()> {
    let queued = |q: &Query| !q.events.is_empty();
    if s.slot::<Queue>().queries.get(query).is_some_and(queued) {
        fire_rounds(s, Some(query), true)?;
    }
    s.slot::<Queue>().queries.truncate(query);
    Ok(())
}

/// What the statements in course share for a table and an event (`GetAfterTriggersTableData`).
pub(super) fn table_of(s: &mut Session, rel: Oid, op: TriggerOp) -> SqlResult<Rc<TableData>> {
    let query = s.slot::<Queue>().queries.last_mut();
    let query = query.ok_or_else(|| outside("MakeTransitionCaptureState"))?;
    let of = |t: &&Rc<TableData>| t.relation == rel && t.op == op && !t.closed.get();
    if let Some(found) = query.tables.iter().find(of) {
        return Ok(found.clone());
    }
    let table = Rc::new(TableData::new(rel, op));
    query.tables.push(table.clone());
    Ok(table)
}

/// Adds an event to the statement in course.
pub(super) fn add(s: &mut Session, event: Event) -> SqlResult<()> {
    let query = s.slot::<Queue>().queries.last_mut();
    let query = query.ok_or_else(|| outside("AfterTriggerSaveEvent"))?;
    query.events.push(Queued { event: Rc::new(event), progress: Progress::Waiting });
    s.slot::<TablesInUse>().pending = Some(is_waited_for);
    Ok(())
}

/// Takes out the triggers after the statement that another part of the same statement left for a table
/// (`cancel_prior_stmt_triggers`).
pub(super) fn cancel_statement(s: &mut Session, rel: Oid, op: TriggerOp) -> SqlResult<()> {
    let table = table_of(s, rel, op)?;
    let queue = s.slot::<Queue>();
    let round = queue.round;
    let Some(query) = queue.queries.last_mut() else {
        return Err(outside("AfterTriggerSaveEvent"));
    };
    let events = &mut query.events;
    if let Some(from) = table.after.get() {
        let same = |e: &Event| e.rel.oid == rel && e.op == op && !e.for_row;
        for queued in events[from..].iter_mut().take_while(|q| same(&q.event)) {
            queued.progress = Progress::Done(round);
        }
    }
    table.after.set(Some(events.len()));
    Ok(())
}

/// Whether some trigger waits for a table (`AfterTriggerPendingOnRel`).
fn is_waited_for(s: &mut Session, table: Oid) -> SqlResult<bool> {
    let queue = s.slot::<Queue>();
    let mut all = queue.events.iter().chain(queue.queries.iter().flat_map(|q| &q.events));
    Ok(all.any(|q| q.event.rel.oid == table && !matches!(q.progress, Progress::Done(_))))
}

/// Changes what `SET CONSTRAINTS` said, for the transaction in course.
pub(super) fn set(s: &mut Session, change: impl FnOnce(&mut Constraints)) -> SqlResult<()> {
    follow(s)?;
    change(&mut s.slot::<Queue>().constraints);
    Ok(())
}
