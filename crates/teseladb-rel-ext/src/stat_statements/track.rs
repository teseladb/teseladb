//! What is noted of each statement as it goes through the stages of the session. Translated from the hooks of
//! contrib/pg_stat_statements/pg_stat_statements.c of the reference (see NOTICE).

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_rel_core::services::RowId;
use teseladb_rel_core::usage::Usage;
use teseladb_rel_core::{HashMap, Oid, Session, SqlResult, TupleDesc};
use teseladb_rel_nodes::explain::Purpose;
use teseladb_rel_nodes::hooks::StatementContext;
use teseladb_rel_nodes::instrument::{Measure, Report};
use teseladb_rel_nodes::pipeline::{Dest, Execution, Launches, Params, Pipeline, UtilityResult};
use teseladb_rel_nodes::{Node, PlannedStmt, PlannedStmtOrigin, Query};
use teseladb_rel_parse::jumble::{AfterAnalysis, JumbleState, QueryIds, clean_query_text};

use super::normalize::normalize;
use super::table::{Done, Key, Reset, Stage, Statements};
use super::{MAX, TRACK, TRACK_PLANNING, TRACK_UTILITY};

/// The tables of the server, as a session reaches them.
pub trait Tables {
    /// That of the session, until its node has what is in it.
    fn own(&self) -> &RefCell<Statements>;
    /// All of them, put together.
    ///
    /// # Errors
    ///
    /// The statement was cancelled while it waited for the others.
    fn all(&self, s: &mut Session) -> SqlResult<Statements>;
    /// Forgets in all of them.
    ///
    /// # Errors
    ///
    /// The statement was cancelled while it waited for the others.
    fn reset(&self, s: &mut Session, reset: &Reset) -> SqlResult<()>;
}

/// Which statements are followed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Level {
    None,
    #[default]
    Top,
    All,
}

/// The settings, read again only when some setting changes.
#[derive(Clone, Copy, Debug)]
struct Settings {
    version: u64,
    level: Level,
    utility: bool,
    planning: bool,
    max: usize,
}

/// What a session keeps.
#[derive(Default)]
struct Tracking {
    tables: Option<Rc<dyn Tables>>,
    /// The stages of the session without what is noted here.
    stages: Option<Pipeline>,
    settings: Option<Settings>,
    /// How many statements are in course, one inside another.
    depth: u32,
    /// The rows of the last statement that ended, for the commands that run one and do not say how many it gave.
    rows: u64,
    /// The texts of the queries that were analysed, for the plans that are kept.
    texts: HashMap<i64, Box<str>>,
}

/// Follows the statements of a session, whose stages have to be set.
pub fn install(s: &mut Session, tables: Rc<dyn Tables>) {
    let stages = *s.slot::<Pipeline>();
    let tracking = s.slot::<Tracking>();
    if tracking.tables.replace(tables).is_some() {
        return;
    }
    tracking.stages = Some(stages);
    let after: AfterAnalysis = analysed;
    let ids = s.slot::<QueryIds>();
    ids.wanted = true;
    ids.after = Some(after);
    *s.slot::<Pipeline>() = Pipeline { plan, execute, utility, ..stages };
}

/// The most statements that are kept.
pub fn most(s: &mut Session) -> usize {
    settings(s).max
}

/// The tables, if the statements are followed.
pub(super) fn tables(s: &mut Session) -> Option<Rc<dyn Tables>> {
    s.slot::<Tracking>().tables.clone()
}

fn stages(s: &mut Session) -> Pipeline {
    s.slot::<Tracking>().stages.unwrap_or_default()
}

fn settings(s: &mut Session) -> Settings {
    let version = s.guc.version();
    if let Some(kept) = s.slot::<Tracking>().settings.filter(|kept| kept.version == version) {
        return kept;
    }
    let level = match s.guc.get(TRACK) {
        Some("none") => Level::None,
        Some("all") => Level::All,
        _ => Level::Top,
    };
    let (utility, planning) = (s.guc.on(TRACK_UTILITY, true), s.guc.on(TRACK_PLANNING, false));
    let max = usize::try_from(s.guc.int(MAX.0, MAX.1.into())).unwrap_or(0);
    let settings = Settings { version, level, utility, planning, max };
    s.slot::<Tracking>().settings = Some(settings);
    settings
}

/// Whether a statement of this depth is followed.
fn follows(s: &mut Session) -> bool {
    let level = settings(s).level;
    level == Level::All || level == Level::Top && s.slot::<Tracking>().depth == 0
}

/// Does something whose statements are inside of this one.
fn inside<T>(s: &mut Session, run: impl FnOnce(&mut Session) -> SqlResult<T>) -> SqlResult<T> {
    s.slot::<Tracking>().depth += 1;
    let result = run(s);
    s.slot::<Tracking>().depth -= 1;
    result
}

/// A stage in course.
struct Watch {
    start: i64,
    before: Usage,
}

impl Watch {
    fn start(s: &mut Session) -> Watch {
        Watch { before: *s.slot::<Usage>(), start: s.env().now() }
    }

    /// The microseconds and what was read and written.
    fn stop(&self, s: &mut Session) -> (i64, Usage) {
        let time = s.env().now() - self.start;
        (time.max(0), s.slot::<Usage>().since(self.before))
    }
}

fn millis(micros: i64) -> f64 {
    micros as f64 / 1000.0
}

fn key(s: &mut Session, query: i64) -> Key {
    let top = s.slot::<Tracking>().depth == 0;
    Key { user: s.user, database: s.database, query, top }
}

/// The part of a text that is a statement.
fn part(text: &str, location: i32, length: i32) -> (&str, usize) {
    let (start, length) = clean_query_text(text, location, length);
    (text.get(start..start + length).unwrap_or(text), start)
}

/// Adds what a statement did.
fn note(s: &mut Session, query: i64, stage: Stage, done: &Done, text: impl FnOnce() -> Box<str>) {
    if query == 0 {
        return;
    }
    let Some(tables) = tables(s) else { return };
    let (key, max, now) = (key(s, query), settings(s).max, s.env().now());
    tables.own().borrow_mut().add(key, text, (stage, done), max, now);
}

/// The text of a query that was analysed before.
fn known_text(s: &mut Session, plan: (i64, i32, i32)) -> Box<str> {
    let (query, location, length) = plan;
    if let Some(text) = s.slot::<Tracking>().texts.get(&query) {
        return text.clone();
    }
    let text = s.slot::<StatementContext>().text.clone().unwrap_or_default();
    part(&text, location, length).0.into()
}

/// Keeps the text of a query before it runs: afterwards nobody knows where its constants were.
fn analysed(
    s: &mut Session,
    query: &mut Query,
    text: &str,
    state: Option<&JumbleState>,
) -> SqlResult<()> {
    if !follows(s) {
        return Ok(());
    }
    // What a prepared statement does counts for it, not for whoever runs it.
    if matches!(query.utility_stmt, Some(Node::ExecuteStmt(_))) && settings(s).utility {
        query.query_id = 0;
        return Ok(());
    }
    let (id, max) = (query.query_id, settings(s).max);
    if id == 0 {
        return Ok(());
    }
    let (own, start) = part(text, query.stmt_location, query.stmt_len);
    let texts = &mut s.slot::<Tracking>().texts;
    // The same query can be inside another statement, whose text is then the one it has.
    if texts.get(&id).is_none_or(|kept| **kept != *own) {
        if texts.len() >= max {
            texts.clear();
        }
        texts.insert(id, own.into());
    }
    let Some(state) = state.filter(|state| !state.locations.is_empty()) else { return Ok(()) };
    let (key, now) = (key(s, id), s.env().now());
    let Some(tables) = tables(s).filter(|tables| !tables.own().borrow().has(&key)) else {
        return Ok(());
    };
    let start = i32::try_from(start).unwrap_or(i32::MAX);
    let text = normalize(s, state, own, start)?;
    tables.own().borrow_mut().expect(key, || text.into(), max, now);
    Ok(())
}

fn plan(
    s: &mut Session,
    query: Query,
    options: i32,
    params: Option<Params>,
) -> SqlResult<PlannedStmt> {
    let make = stages(s).plan;
    let from = (query.query_id, query.stmt_location, query.stmt_len);
    if !(settings(s).planning && follows(s)) || from.0 == 0 {
        return inside(s, |s| make(s, query, options, params));
    }
    let watch = Watch::start(s);
    let plan = inside(s, |s| make(s, query, options, params))?;
    let (time, usage) = watch.stop(s);
    let text = known_text(s, from);
    let done = Done { time: millis(time), usage, ..Done::default() };
    note(s, from.0, Stage::Plan, &done, || text);
    Ok(plan)
}

/// Whether a plan is for any value of its parameters, or for some; `None` when it is not kept.
fn is_generic(plan: &PlannedStmt) -> Option<bool> {
    match plan.plan_origin {
        PlannedStmtOrigin::PlanStmtCacheGeneric => Some(true),
        PlannedStmtOrigin::PlanStmtCacheCustom => Some(false),
        _ => None,
    }
}

/// A plan in course, whose time is only that of the calls to run it.
struct Watched {
    inner: Box<dyn Execution>,
    plan: Rc<PlannedStmt>,
    time: i64,
    usage: Usage,
    rows: u64,
}

impl Watched {
    fn step<T>(
        &mut self,
        s: &mut Session,
        run: impl FnOnce(&mut dyn Execution, &mut Session) -> SqlResult<T>,
    ) -> SqlResult<T> {
        let watch = Watch::start(s);
        let result = inside(s, |s| run(&mut *self.inner, s));
        let (time, usage) = watch.stop(s);
        self.time += time;
        self.usage = self.usage.plus(usage);
        result
    }
}

impl Execution for Watched {
    fn desc(&self) -> Rc<TupleDesc> {
        self.inner.desc()
    }

    fn run(
        &mut self,
        s: &mut Session,
        forward: bool,
        count: u64,
        dest: &mut dyn Dest,
    ) -> SqlResult<u64> {
        let rows = self.step(s, |inner, s| inner.run(s, forward, count, dest))?;
        self.rows += rows;
        Ok(rows)
    }

    fn finish(&mut self, s: &mut Session) -> SqlResult<()> {
        self.step(s, |inner, s| inner.finish(s))?;
        s.slot::<Tracking>().rows = self.rows;
        if !follows(s) {
            return Ok(());
        }
        let p = &self.plan;
        let done = Done {
            time: millis(self.time),
            rows: self.rows,
            usage: self.usage,
            launches: self.inner.launches(),
            generic: is_generic(p),
        };
        let text = known_text(s, (p.query_id, p.stmt_location, p.stmt_len));
        note(s, p.query_id, Stage::Run, &done, || text);
        Ok(())
    }

    fn report(&self) -> Report {
        self.inner.report()
    }

    fn launches(&self) -> Launches {
        self.inner.launches()
    }

    fn current_row(
        &self,
        s: &mut Session,
        cursor: &str,
        table: Oid,
        on_row: bool,
    ) -> SqlResult<Option<RowId>> {
        self.inner.current_row(s, cursor, table, on_row)
    }
}

fn execute(
    s: &mut Session,
    plan: Rc<PlannedStmt>,
    params: Params,
) -> SqlResult<Box<dyn Execution>> {
    let start = stages(s).execute;
    let followed = plan.query_id != 0 && follows(s);
    // The executor takes both. A plan that is only shown and not measured is not run nor finished.
    let shown = *s.slot::<Purpose>() != Purpose::Run && !s.slot::<Measure>().on;
    let inner = start(s, plan.clone(), params)?;
    if shown {
        if followed {
            let text = known_text(s, (plan.query_id, plan.stmt_location, plan.stmt_len));
            let done = Done { generic: is_generic(&plan), ..Done::default() };
            note(s, plan.query_id, Stage::Run, &done, || text);
        }
        return Ok(inner);
    }
    // The rows are counted also for the command that runs it.
    if !followed && s.slot::<Tracking>().depth == 0 {
        return Ok(inner);
    }
    let plan = if followed {
        plan
    } else {
        Rc::new(PlannedStmt { query_id: 0, ..PlannedStmt::default() })
    };
    Ok(Box::new(Watched { inner, plan, time: 0, usage: Usage::default(), rows: 0 }))
}

/// The rows that a command read or changed, for those whose rows are those of a statement.
fn rows_of(s: &mut Session, tag: &str) -> u64 {
    const REFRESH: &str = "REFRESH MATERIALIZED VIEW";
    if tag == REFRESH {
        return s.slot::<Tracking>().rows;
    }
    let counted =
        tag.split_once(' ').filter(|(name, _)| ["COPY", "FETCH", "SELECT"].contains(name));
    counted.and_then(|(_, rows)| rows.parse().ok()).unwrap_or(0)
}

fn utility(
    s: &mut Session,
    plan: &PlannedStmt,
    text: &str,
    params: Params,
    dest: &mut dyn Dest,
) -> SqlResult<UtilityResult> {
    let run = stages(s).utility;
    // Those of a prepared statement count for the statement, which is at the depth of whoever runs it.
    let prepared = matches!(plan.utility_stmt, Some(Node::ExecuteStmt(_) | Node::PrepareStmt(_)));
    let followed = settings(s).utility && follows(s);
    if prepared {
        return run(s, plan, text, params, dest);
    }
    if !followed {
        return inside(s, |s| run(s, plan, text, params, dest));
    }
    // What it runs counts for it.
    let own = PlannedStmt { query_id: 0, ..plan.clone() };
    s.slot::<Tracking>().rows = 0;
    let watch = Watch::start(s);
    let result = inside(s, |s| run(s, &own, text, params, dest))?;
    let (time, usage) = watch.stop(s);
    let rows = rows_of(s, &result.tag);
    let done = Done { time: millis(time), rows, usage, ..Done::default() };
    note(s, plan.query_id, Stage::Run, &done, || {
        part(text, plan.stmt_location, plan.stmt_len).0.into()
    });
    Ok(result)
}
