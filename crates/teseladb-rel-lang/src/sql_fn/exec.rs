//! Translated from src/backend/executor/functions.c of the reference (see NOTICE): a function written in SQL that runs its
//! statements, and gives the rows of the last one.

use std::rc::Rc;

use teseladb_rel_core::fmgr::FnCall;
use teseladb_rel_core::ids::{pg_proc, pg_type};
use teseladb_rel_core::result_type::CallTypes;
use teseladb_rel_core::services::Snapshot;
use teseladb_rel_core::{CacheId, Datum, Row, Session, SqlResult, TupleDesc, record};
use teseladb_rel_nodes::pipeline::{Dest, Execution, Params, Pipeline, TopLevel};
use teseladb_rel_nodes::{CmdType, PlannedStmt};

use super::compile::{self, Function, Prepared, Shape, in_text, startup};
use crate::context::{Entry, within};
use crate::language::at_level;

/// The rows of the last statement, or nothing for the others.
struct Rows {
    /// Whether they are kept, and only the first one or all.
    keep: Option<bool>,
    rows: Vec<Row>,
}

impl Dest for Rows {
    fn start(&mut self, _: &mut Session, _: &Rc<TupleDesc>) -> SqlResult<()> {
        Ok(())
    }

    fn row(&mut self, _: &mut Session, row: &Row) -> SqlResult<bool> {
        match self.keep {
            Some(all) if all || self.rows.is_empty() => self.rows.push(row.clone()),
            _ => {}
        }
        Ok(true)
    }
}

/// The columns of the result, and the place of each one in the rows of the statement; `None` for a dropped one.
struct Shaped {
    desc: Rc<TupleDesc>,
    places: Option<Vec<Option<usize>>>,
}

impl Shaped {
    fn new(s: &mut Session, f: &Function, whole: bool, given: Rc<TupleDesc>) -> Shaped {
        match &f.expected.desc {
            Some(desc) if whole => {
                let mut next = 0;
                let place = |dropped: bool| {
                    let place = (!dropped).then_some(next);
                    next += usize::from(!dropped);
                    place
                };
                let any = desc.attributes.iter().any(|a| a.dropped);
                let places = desc.attributes.iter().map(|a| a.dropped).map(place).collect();
                Shaped { desc: record::bless(s, desc), places: any.then_some(places) }
            }
            _ if whole => Shaped { desc: record::bless(s, &given), places: None },
            _ => Shaped { desc: given, places: None },
        }
    }

    fn row(&self, row: Row) -> Row {
        match &self.places {
            Some(places) => Row(places.iter().map(|p| row.0[(*p)?].clone()).collect()),
            None => row,
        }
    }

    /// The value of the function from a row of its last statement.
    fn value(&self, s: &mut Session, whole: bool, row: Row) -> SqlResult<Option<Datum>> {
        if whole {
            let row = self.row(row);
            return record::form(s, &self.desc, row).map(Some);
        }
        Ok(row.0.into_iter().next().flatten())
    }
}

/// The last statement of a function that gives a row in each call.
struct Suspended {
    execution: Box<dyn Execution>,
    shaped: Shaped,
    /// Whether its rows are those of the result.
    whole: bool,
    snapshot: Option<Snapshot>,
}

/// A call in course.
struct Run {
    f: Rc<Function>,
    params: Params,
    /// How many statements have started.
    statement: usize,
    suspended: Option<Suspended>,
}

/// What a function has given.
enum Given {
    /// A row, and there can be more.
    One(Option<Datum>),
    /// The value of a function that does not return a set.
    Value(Option<Datum>),
    /// Every row. One that returns `void` has no columns to say.
    All(Option<Rc<TupleDesc>>, Vec<Row>),
    /// There are no more rows.
    End,
}

/// Runs something at a snapshot, or at the one there is.
fn at_snapshot<T>(
    s: &mut Session,
    snapshot: Option<Snapshot>,
    run: impl FnOnce(&mut Session) -> SqlResult<T>,
) -> SqlResult<T> {
    let Some(snapshot) = snapshot else { return run(s) };
    s.txn().push_snapshot(s, snapshot);
    let result = run(s);
    s.txn().pop_snapshot(s);
    result
}

/// Calls a function written in SQL.
pub fn call(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let kept = call.state.extra.take().and_then(|e| e.downcast::<Run>().ok());
    let mut run = match kept {
        Some(run) => run,
        None => Box::new(start(s, call)?),
    };
    let result = run.advance(s);
    let f = run.f.clone();
    match result.map_err(|e| f.in_error(e, run.statement))? {
        Given::One(value) => {
            call.state.set.done = false;
            call.state.extra = Some(run);
            Ok(value)
        }
        Given::Value(value) => Ok(value),
        Given::All(desc, rows) => {
            call.state.set.desc = desc;
            call.state.set.rows = Some(rows);
            Ok(None)
        }
        Given::End => {
            call.state.set.done = true;
            Ok(None)
        }
    }
}

fn start(s: &mut Session, call: &FnCall<'_>) -> SqlResult<Run> {
    let row = s.need(CacheId::Procoid, &[call.info.oid.into()])?;
    let (args, result) = (&call.info.arg_types[..], call.info.result_type);
    let types = CallTypes { args, result, collation: call.collation };
    let columns = call.state.set.desc.as_ref();
    let shape = Shape { function: call.info.oid, types, columns };
    let f = compile::function(s, &row, shape);
    let f = f.map_err(|e| {
        let text = row.str(pg_proc::PROSRC).unwrap_or_default();
        in_text(e, text).within(startup(&call.info.name))
    })?;
    let params = f.info.types.iter().copied().zip(call.args.iter().cloned()).collect();
    Ok(Run { f, params, statement: 0, suspended: None })
}

impl Run {
    /// Runs until there is something to give.
    fn advance(&mut self, s: &mut Session) -> SqlResult<Given> {
        if let Some(suspended) = self.suspended.take() {
            let line = Entry::Line(self.f.context(self.statement).into());
            return within(s, line, |s| self.next_row(s, suspended));
        }
        let count = self.f.source.count();
        while self.statement < count {
            self.statement += 1;
            let line = Entry::Line(self.f.context(self.statement).into());
            let given = within(s, line, |s| self.run_statement(s))?;
            if let Some(given) = given {
                return Ok(given);
            }
        }
        // Only a function that returns `void` ends without the result of a statement.
        Ok(if self.f.returns_set { Given::All(None, Vec::new()) } else { Given::Value(None) })
    }

    /// The snapshot of a statement, unless the function reads at that of its caller.
    fn snapshot(&self, s: &mut Session) -> SqlResult<Option<Snapshot>> {
        if self.f.read_only {
            return Ok(None);
        }
        s.txn().command_counter_increment(s)?;
        s.txn().statement_snapshot(s).map(Some)
    }

    fn run_statement(&mut self, s: &mut Session) -> SqlResult<Option<Given>> {
        let prepared = self.f.prepare(s, self.statement - 1)?;
        for plan in &prepared.plans {
            self.f.check(s, plan)?;
        }
        let gives =
            self.statement == self.f.source.count() && self.f.expected.oid != pg_type::VOIDOID;
        let last = prepared.plans.iter().rposition(|p| p.can_set_tag).filter(|_| gives);
        let mut given = None;
        for (i, plan) in prepared.plans.iter().enumerate() {
            s.check()?;
            let snapshot = self.snapshot(s)?;
            if Some(i) == last {
                given = Some(self.run_last(s, &prepared, plan, snapshot)?);
                if matches!(given, Some(Given::One(_))) {
                    return Ok(given);
                }
            } else {
                at_snapshot(s, snapshot, |s| self.run_plan(s, plan))?;
            }
        }
        Ok(given)
    }

    /// Runs a plan whose rows nobody wants.
    fn run_plan(&self, s: &mut Session, plan: &Rc<PlannedStmt>) -> SqlResult<()> {
        let stages = *s.slot::<Pipeline>();
        let mut nowhere = Rows { keep: None, rows: Vec::new() };
        if plan.command_type == CmdType::CmdUtility {
            *s.slot::<TopLevel>() = TopLevel(false);
            let params = self.params.clone();
            let text = &self.f.info.text;
            let run = |s: &mut Session| (stages.utility)(s, plan, text, params, &mut nowhere);
            return at_level(s, true, run).map(|_| ());
        }
        let mut execution = (stages.execute)(s, plan.clone(), self.params.clone())?;
        execution.run(s, true, 0, &mut nowhere)?;
        execution.finish(s)
    }

    /// Runs the plan that gives the result. A `SELECT` gives its rows as they are asked for.
    fn run_last(
        &mut self,
        s: &mut Session,
        prepared: &Prepared,
        plan: &Rc<PlannedStmt>,
        snapshot: Option<Snapshot>,
    ) -> SqlResult<Given> {
        let f = self.f.clone();
        let whole = prepared.whole;
        let lazy = plan.command_type == CmdType::CmdSelect && !plan.has_modifying_cte;
        let execute = s.slot::<Pipeline>().execute;
        let mut execution =
            at_snapshot(s, snapshot.clone(), |s| execute(s, plan.clone(), self.params.clone()))?;
        let shaped = Shaped::new(s, &f, whole, execution.desc());
        if lazy && f.returns_set {
            return self.next_row(s, Suspended { execution, shaped, whole, snapshot });
        }
        let mut rows = Rows { keep: Some(f.returns_set), rows: Vec::new() };
        at_snapshot(s, snapshot, |s| {
            execution.run(s, true, u64::from(lazy), &mut rows)?;
            execution.finish(s)
        })?;
        if f.returns_set {
            let rows = rows.rows.into_iter().map(|r| shaped.row(r)).collect();
            return Ok(Given::All(Some(shaped.desc), rows));
        }
        match rows.rows.pop() {
            Some(row) => Ok(Given::Value(shaped.value(s, whole, row)?)),
            None => Ok(Given::Value(None)),
        }
    }

    /// The next row of the last statement.
    fn next_row(&mut self, s: &mut Session, mut from: Suspended) -> SqlResult<Given> {
        let mut rows = Rows { keep: Some(false), rows: Vec::new() };
        at_snapshot(s, from.snapshot.clone(), |s| {
            if from.execution.run(s, true, 1, &mut rows)? == 0 {
                from.execution.finish(s)?;
            }
            Ok(())
        })?;
        let Some(row) = rows.rows.pop() else { return Ok(Given::End) };
        let value = from.shaped.value(s, from.whole, row)?;
        self.suspended = Some(from);
        Ok(Given::One(value))
    }
}
