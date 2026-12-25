//! Translated from tcop/pquery.c of the reference (see NOTICE): how a portal starts and gives its rows.

use std::rc::Rc;

use teseladb_rel_core::services::Snapshot;
use teseladb_rel_core::{Session, SqlError, SqlResult, TupleDesc, states};
use teseladb_rel_nodes::pipeline::{Dest, Pipeline, TopLevel};
use teseladb_rel_nodes::typing;
use teseladb_rel_nodes::{CURSOR_OPT_NO_SCROLL, CmdType, FetchDirection, Node, PlannedStmt};

use super::{Kept, Portal, Status, Strategy};
use crate::dispatch::utility;
use crate::node::activity;

/// Every row.
pub const ALL: i64 = i64::MAX;

/// The commands whose tag says how many rows they read or changed.
const COUNTED: [&str; 8] =
    ["COPY", "DELETE", "FETCH", "INSERT", "MERGE", "MOVE", "SELECT", "UPDATE"];

/// How a command ended.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Completion {
    /// Its tag.
    pub tag: String,
    /// The rows it read or changed.
    pub processed: u64,
}

impl Completion {
    /// The completion of a command that counts its rows.
    pub fn new(tag: &str, processed: u64) -> Completion {
        Completion { tag: tag.to_owned(), processed }
    }

    /// The one of a text such as `SELECT 5`.
    pub fn parse(text: &str) -> Completion {
        if let Some((tag, count)) = text.rsplit_once(' ')
            && let Ok(processed) = count.parse()
            && let tag = tag.strip_suffix(" 0").unwrap_or(tag)
            && COUNTED.contains(&tag)
        {
            return Completion::new(tag, processed);
        }
        Completion::new(text, 0)
    }

    /// Its text.
    pub fn text(&self) -> String {
        let Completion { tag, processed } = self;
        match tag.as_str() {
            "INSERT" => format!("INSERT 0 {processed}"),
            tag if COUNTED.contains(&tag) => format!("{tag} {processed}"),
            tag => tag.to_owned(),
        }
    }
}

/// What says how the rows of a statement are given.
pub(crate) struct Shape<'a> {
    pub command: CmdType,
    pub sets_tag: bool,
    /// It gives rows after changing them.
    pub returning: bool,
    /// It has a change inside.
    pub modifies: bool,
    pub utility: Option<&'a Node>,
}

/// How the rows of some statements are given.
pub(crate) fn strategy(s: &mut Session, all: &[Shape<'_>]) -> Strategy {
    if let [one] = all
        && one.sets_tag
    {
        match one.command {
            CmdType::CmdSelect if one.modifies => return Strategy::OneModWith,
            CmdType::CmdSelect => return Strategy::OneSelect,
            CmdType::CmdUtility => {
                let rows = one.utility.is_some_and(|n| utility::gives_rows(s, n));
                return if rows { Strategy::UtilitySelect } else { Strategy::Multi };
            }
            _ => {}
        }
    }
    let mut setters = all.iter().filter(|p| p.sets_tag);
    match (setters.next(), setters.next()) {
        (Some(p), None) if p.command != CmdType::CmdUtility && p.returning => {
            Strategy::OneReturning
        }
        _ => Strategy::Multi,
    }
}

/// Prepares a portal to run.
pub fn start(s: &mut Session, portal: &Portal) -> SqlResult<()> {
    start_at(s, portal, None)
}

/// The same, to read at a snapshot.
pub(super) fn start_at(s: &mut Session, portal: &Portal, at: Option<Snapshot>) -> SqlResult<()> {
    let shapes: Vec<Shape<'_>> = portal
        .statements
        .iter()
        .map(|p| Shape {
            command: p.command_type,
            sets_tag: p.can_set_tag,
            returning: p.has_returning,
            modifies: p.has_modifying_cte,
            utility: p.utility_stmt.as_ref(),
        })
        .collect();
    portal.strategy.set(strategy(s, &shapes));
    let result = activity::with_text(s, &portal.text, |s| start_strategy(s, portal, at));
    match result {
        Ok(()) => portal.status.set(Status::Ready),
        Err(_) => portal.fail(),
    }
    result
}

fn start_strategy(s: &mut Session, portal: &Portal, at: Option<Snapshot>) -> SqlResult<()> {
    let desc = match (portal.strategy.get(), portal.primary()) {
        (Strategy::Multi, _) | (_, None) => None,
        (Strategy::OneSelect, Some(plan)) => {
            let txn = s.txn();
            let snapshot = match at {
                Some(snapshot) => snapshot,
                None => txn.statement_snapshot(s)?,
            };
            txn.push_snapshot(s, snapshot.clone());
            let execute = s.slot::<Pipeline>().execute;
            let execution = execute(s, plan.clone(), portal.params.clone());
            txn.pop_snapshot(s);
            let execution = execution?;
            let desc = execution.desc();
            portal.execution.replace(Some(execution));
            portal.snapshot.replace(Some(snapshot));
            Some(desc)
        }
        (Strategy::UtilitySelect, Some(plan)) => match &plan.utility_stmt {
            Some(command) => utility::rows_desc(s, command)?,
            None => None,
        },
        (_, Some(plan)) => {
            let desc = typing::target_desc(s, targets(plan), true)?;
            Some(Rc::new(desc))
        }
    };
    portal.at_end.set(desc.is_none());
    portal.desc.replace(desc);
    Ok(())
}

/// The list of targets of a plan.
pub(crate) fn targets(plan: &PlannedStmt) -> &[Node] {
    plan.plan_tree.as_ref().and_then(Node::plan).map_or(&[], |p| &p.targetlist)
}

/// Sets the format of each column from what a client asked for: none, one for all or one for each.
pub fn set_formats(portal: &Portal, formats: &[i16]) -> SqlResult<()> {
    let Some(desc) = portal.desc() else { return Ok(()) };
    let columns = desc.len();
    let formats: Rc<[i16]> = match formats {
        [] => vec![0; columns].into(),
        [one] => vec![*one; columns].into(),
        many if many.len() == columns => many.into(),
        many => {
            let message = format!(
                "bind message has {} result formats but query has {columns} columns",
                many.len()
            );
            return Err(SqlError::new(states::PROTOCOL_VIOLATION, message));
        }
    };
    portal.formats.replace(formats);
    Ok(())
}

/// Nobody reads the rows.
pub(crate) struct Nowhere;

impl Dest for Nowhere {
    fn start(&mut self, _: &mut Session, _: &Rc<TupleDesc>) -> SqlResult<()> {
        Ok(())
    }

    fn row(&mut self, _: &mut Session, _: &teseladb_rel_core::Row) -> SqlResult<bool> {
        Ok(true)
    }
}

/// A destination that knows the columns: an execution says them once, and a portal every time it is read.
struct Started<'a>(&'a mut dyn Dest);

impl Dest for Started<'_> {
    fn start(&mut self, _: &mut Session, _: &Rc<TupleDesc>) -> SqlResult<()> {
        Ok(())
    }

    fn row(&mut self, s: &mut Session, row: &teseladb_rel_core::Row) -> SqlResult<bool> {
        self.0.row(s, row)
    }
}

/// Runs a portal until it gives `count` rows. Gives whether it ended, with its completion.
pub fn run(
    s: &mut Session,
    portal: &Rc<Portal>,
    count: i64,
    top_level: bool,
    dest: &mut dyn Dest,
) -> SqlResult<(bool, Option<Completion>)> {
    portal.activate(s)?;
    let result = activity::with_text(s, &portal.text, |s| {
        // The statement of a client that runs a portal by parts is told each time.
        if let Some(id) = portal.statements.iter().map(|p| p.query_id).find(|id| *id != 0) {
            activity::query_id(s, id, false);
        }
        run_active(s, portal, count, top_level, dest)
    });
    match &result {
        Err(_) => portal.fail(),
        Ok(_) if portal.strategy.get() == Strategy::Multi => {
            portal.status.set(Status::Done);
        }
        Ok(_) => portal.status.set(Status::Ready),
    }
    result
}

fn run_active(
    s: &mut Session,
    portal: &Portal,
    count: i64,
    top_level: bool,
    dest: &mut dyn Dest,
) -> SqlResult<(bool, Option<Completion>)> {
    if portal.strategy.get() == Strategy::Multi {
        let done = run_multi(s, portal, top_level, dest, true)?;
        return Ok((true, done));
    }
    fill(s, portal, top_level)?;
    if let Some(desc) = portal.desc() {
        dest.start(s, &desc)?;
    }
    let processed = run_select(s, portal, true, count, dest)?;
    let done = match (portal.strategy.get(), &*portal.completion.borrow()) {
        (Strategy::OneSelect, _) => Some(Completion::new(portal.tag, processed)),
        (_, Some(done)) => Some(Completion { processed, ..done.clone() }),
        (_, None) => None,
    };
    Ok((portal.at_end.get(), done))
}

/// Runs one that can run only once, and keeps its rows.
fn fill(s: &mut Session, portal: &Portal, top_level: bool) -> SqlResult<()> {
    if portal.strategy.get() == Strategy::OneSelect || portal.kept.borrow().is_some() {
        return Ok(());
    }
    let mut kept = Kept::new(s);
    let done = run_multi(s, portal, top_level, &mut kept, false)?;
    portal.kept.replace(Some(kept));
    portal.completion.replace(done);
    Ok(())
}

/// Reads rows forward or backward. `ALL` is every row, and none at all when `count` is not positive.
pub(super) fn run_select(
    s: &mut Session,
    portal: &Portal,
    forward: bool,
    count: i64,
    dest: &mut dyn Dest,
) -> SqlResult<u64> {
    if !forward && portal.options & CURSOR_OPT_NO_SCROLL != 0 {
        return Err(only_forward());
    }
    let over = if forward { portal.at_end.get() } else { portal.at_start.get() };
    if over || count <= 0 {
        return Ok(0);
    }
    let limit = if count == ALL { 0 } else { count as u64 };
    let read = read(s, portal, forward, limit, dest)?;
    let ended = limit == 0 || read < limit;
    let position = portal.position.get();
    if forward {
        if read > 0 {
            portal.at_start.set(false);
        }
        if ended {
            portal.at_end.set(true);
        }
        portal.position.set(position + read);
        return Ok(read);
    }
    let position = position + u64::from(read > 0 && portal.at_end.get());
    if read > 0 {
        portal.at_end.set(false);
    }
    if ended {
        portal.at_start.set(true);
    }
    portal.position.set(if ended { 0 } else { position - read });
    Ok(read)
}

fn read(
    s: &mut Session,
    portal: &Portal,
    forward: bool,
    limit: u64,
    dest: &mut dyn Dest,
) -> SqlResult<u64> {
    if let Some(kept) = &mut *portal.kept.borrow_mut() {
        let mut read = 0;
        while limit == 0 || read < limit {
            let Some(row) = kept.read(s, forward)? else { break };
            read += 1;
            if !dest.row(s, &row)? {
                break;
            }
            s.check()?;
        }
        return Ok(read);
    }
    let Some(mut execution) = portal.execution.take() else {
        return Err(SqlError::internal(format!("portal \"{}\" has nothing to run", portal.name)));
    };
    let snapshot = portal.snapshot.borrow().clone();
    let txn = s.txn();
    if let Some(snapshot) = &snapshot {
        txn.push_snapshot(s, snapshot.clone());
    }
    let result = execution.run(s, forward, limit, &mut Started(dest));
    if snapshot.is_some() {
        txn.pop_snapshot(s);
    }
    portal.execution.replace(Some(execution));
    result
}

fn only_forward() -> SqlError {
    SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, "cursor can only scan forward")
        .hint("Declare it with SCROLL option to enable backward scan.")
}

/// Runs every statement of a portal. What gives the ones that a rule added, which do not set the tag, is also read when
/// `every` says so.
fn run_multi(
    s: &mut Session,
    portal: &Portal,
    top_level: bool,
    dest: &mut dyn Dest,
    every: bool,
) -> SqlResult<Option<Completion>> {
    let mut pushed = false;
    let result = run_each(s, portal, top_level, dest, every, &mut pushed);
    if pushed {
        s.txn().pop_snapshot(s);
    }
    result
}

fn run_each(
    s: &mut Session,
    portal: &Portal,
    top_level: bool,
    dest: &mut dyn Dest,
    every: bool,
    pushed: &mut bool,
) -> SqlResult<Option<Completion>> {
    let mut done = None;
    let last = portal.statements.len().saturating_sub(1);
    for (i, plan) in portal.statements.iter().enumerate() {
        s.check()?;
        let mut nowhere = Nowhere;
        let to: &mut dyn Dest = if plan.can_set_tag || every { &mut *dest } else { &mut nowhere };
        let completion = match &plan.utility_stmt {
            None => {
                let txn = s.txn();
                // All of them read with one snapshot, where each one sees what those before it did.
                if *pushed {
                    txn.update_active_snapshot(s)?;
                } else {
                    let snapshot = txn.statement_snapshot(s)?;
                    txn.push_snapshot(s, snapshot);
                    *pushed = true;
                }
                run_query(s, portal, plan, to)?
            }
            Some(command) => run_utility(s, portal, plan, command, top_level, to)?,
        };
        if plan.can_set_tag {
            done = Some(completion);
        }
        if i < last {
            s.txn().command_counter_increment(s)?;
        }
    }
    Ok(done)
}

/// Runs something with a snapshot of its own.
pub(crate) fn with_snapshot<T>(
    s: &mut Session,
    f: impl FnOnce(&mut Session) -> SqlResult<T>,
) -> SqlResult<T> {
    let txn = s.txn();
    let snapshot = txn.statement_snapshot(s)?;
    txn.push_snapshot(s, snapshot);
    let result = f(s);
    txn.pop_snapshot(s);
    result
}

/// Runs something that reads at the snapshot in use, or at one of its own when there is none.
pub(crate) fn at_some_snapshot<T>(
    s: &mut Session,
    f: impl FnOnce(&mut Session) -> SqlResult<T>,
) -> SqlResult<T> {
    if s.txn().active_snapshot(s).is_ok() { f(s) } else { with_snapshot(s, f) }
}

fn run_query(
    s: &mut Session,
    portal: &Portal,
    plan: &Rc<PlannedStmt>,
    dest: &mut dyn Dest,
) -> SqlResult<Completion> {
    let tag = match plan.command_type {
        CmdType::CmdSelect => "SELECT",
        CmdType::CmdInsert => "INSERT",
        CmdType::CmdUpdate => "UPDATE",
        CmdType::CmdDelete => "DELETE",
        CmdType::CmdMerge => "MERGE",
        other => return Err(SqlError::internal(format!("a plan of command {other:?}"))),
    };
    let execute = s.slot::<Pipeline>().execute;
    let mut execution = execute(s, plan.clone(), portal.params.clone())?;
    if plan.command_type == CmdType::CmdSelect || plan.has_returning {
        dest.start(s, &execution.desc())?;
    }
    let processed = execution.run(s, true, 0, &mut Started(dest))?;
    execution.finish(s)?;
    Ok(Completion::new(tag, processed))
}

fn run_utility(
    s: &mut Session,
    portal: &Portal,
    plan: &PlannedStmt,
    command: &Node,
    top_level: bool,
    dest: &mut dyn Dest,
) -> SqlResult<Completion> {
    let mut process = |s: &mut Session| {
        s.slot::<TopLevel>().0 = top_level;
        let utility = s.slot::<Pipeline>().utility;
        let result = utility(s, plan, &portal.text, portal.params.clone(), dest)?;
        Ok(Completion::parse(&result.tag))
    };
    if utility::needs_snapshot(command) { with_snapshot(s, process) } else { process(s) }
}

/// `FETCH`: moves and reads, and gives how many rows it read.
pub fn run_fetch(
    s: &mut Session,
    portal: &Rc<Portal>,
    direction: FetchDirection,
    count: i64,
    dest: Option<&mut dyn Dest>,
) -> SqlResult<u64> {
    portal.activate(s)?;
    let result = if portal.strategy.get() == Strategy::Multi {
        Err(SqlError::internal("unsupported portal strategy"))
    } else {
        activity::with_text(s, &portal.text, |s| {
            fill(s, portal, false)?;
            fetch_active(s, portal, direction, count, dest)
        })
    };
    match &result {
        Ok(_) => portal.status.set(Status::Ready),
        Err(_) => portal.fail(),
    }
    result
}

fn fetch_active(
    s: &mut Session,
    portal: &Portal,
    direction: FetchDirection,
    count: i64,
    dest: Option<&mut dyn Dest>,
) -> SqlResult<u64> {
    let mut nowhere = Nowhere;
    let moves = dest.is_none();
    let dest: &mut dyn Dest = match dest {
        Some(dest) => dest,
        None => &mut nowhere,
    };
    let skip = |s: &mut Session, forward, count| {
        run_select(s, portal, forward, count, &mut Nowhere).map(drop)
    };
    if let (false, Some(desc)) = (moves, portal.desc()) {
        dest.start(s, &desc)?;
    }
    let (forward, count) = match direction {
        FetchDirection::FetchForward => (count >= 0, count.saturating_abs()),
        FetchDirection::FetchBackward => (count < 0, count.saturating_abs()),
        FetchDirection::FetchAbsolute if count > 0 => {
            go_before(s, portal, count)?;
            return run_select(s, portal, true, 1, dest);
        }
        FetchDirection::FetchAbsolute if count < 0 => {
            skip(s, true, ALL)?;
            skip(s, false, count.saturating_neg() - 1)?;
            return run_select(s, portal, false, 1, dest);
        }
        FetchDirection::FetchAbsolute => {
            rewind(s, portal)?;
            return Ok(0);
        }
        FetchDirection::FetchRelative if count != 0 => {
            skip(s, count > 0, count.saturating_abs() - 1)?;
            return run_select(s, portal, count > 0, 1, dest);
        }
        FetchDirection::FetchRelative => (true, 0),
    };
    if count == 0 {
        // The row it is on, again.
        let on_row = !portal.at_start.get() && !portal.at_end.get();
        if moves || !on_row {
            return Ok(u64::from(moves && on_row));
        }
        skip(s, false, 1)?;
        return run_select(s, portal, true, 1, dest);
    }
    if !forward && count == ALL && moves {
        // Going back to the start needs no reading.
        let (position, at_end) = (portal.position.get(), portal.at_end.get());
        rewind(s, portal)?;
        return Ok(position.saturating_sub(u64::from(position > 0 && !at_end)));
    }
    run_select(s, portal, forward, count, dest)
}

/// Goes to before the row `count`, from the nearest end.
fn go_before(s: &mut Session, portal: &Portal, count: i64) -> SqlResult<()> {
    let position = portal.position.get();
    if (count - 1) as u64 <= position / 2 {
        rewind(s, portal)?;
        return run_select(s, portal, true, count - 1, &mut Nowhere).map(drop);
    }
    let position = position as i64 + i64::from(portal.at_end.get());
    let (forward, steps) = if count <= position {
        (false, position - count + 1)
    } else {
        (true, count - position - 1)
    };
    run_select(s, portal, forward, steps, &mut Nowhere).map(drop)
}

/// Goes to before the first row.
pub(super) fn rewind(s: &mut Session, portal: &Portal) -> SqlResult<()> {
    if portal.at_start.get() && !portal.at_end.get() {
        return Ok(());
    }
    if portal.options & CURSOR_OPT_NO_SCROLL != 0 {
        return Err(only_forward());
    }
    if let Some(kept) = &mut *portal.kept.borrow_mut() {
        kept.rewind();
    } else {
        // There is no way to start an execution again but to read it backward to its start.
        read(s, portal, false, 0, &mut Nowhere)?;
    }
    portal.at_start.set(true);
    portal.at_end.set(false);
    portal.position.set(0);
    Ok(())
}

/// Reads forward every row that is left.
pub(super) fn read_all(s: &mut Session, portal: &Portal, dest: &mut dyn Dest) -> SqlResult<u64> {
    read(s, portal, true, 0, dest)
}
