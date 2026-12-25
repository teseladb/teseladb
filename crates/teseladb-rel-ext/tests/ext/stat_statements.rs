//! `pg_stat_statements`. The texts and the counts are those the reference gave to the same statements.

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_rel_core::ids::pg_type::INT4OID;
use teseladb_rel_core::usage::Usage;
use teseladb_rel_core::{
    Attribute, Datum, HashMap, Oid, Row, Session, SqlError, SqlResult, TupleDesc,
};
use teseladb_rel_ext::stat_statements::{EXTENSION, Reset, Statements, Tables, Which, install};
use teseladb_rel_nodes::explain::Purpose;
use teseladb_rel_nodes::hooks::StatementContext;
use teseladb_rel_nodes::instrument::Measure;
use teseladb_rel_nodes::pipeline::{
    Collect, Dest, Execution, Launches, ParamTypes, Params, Pipeline, UtilityResult,
};
use teseladb_rel_nodes::{
    ArrayExpr, CmdType, Const, Node, PlannedStmt, PlannedStmtOrigin, Query, RawStmt, TargetEntry,
};
use teseladb_rel_parse::jumble::{QueryIds, has_query_ids, identify};

use crate::common::{Library, text};

/// The only table there is.
struct One(RefCell<Statements>);

impl Tables for One {
    fn own(&self) -> &RefCell<Statements> {
        &self.0
    }

    fn all(&self, _: &mut Session) -> SqlResult<Statements> {
        Ok(self.0.borrow().clone())
    }

    fn reset(&self, _: &mut Session, reset: &Reset) -> SqlResult<()> {
        self.0.borrow_mut().reset(reset);
        Ok(())
    }
}

/// What the stages of these tests do with each statement, by its text.
#[derive(Default)]
struct Script(HashMap<String, Act>);

/// What a statement does.
#[derive(Clone, Copy, Default)]
struct Act {
    /// The rows it gives.
    rows: u64,
    /// The statement it runs.
    inner: Option<&'static str>,
    /// It fails.
    fails: bool,
}

/// How long the plan and each run of a statement take, in microseconds.
const TIMES: (u64, u64) = (3_000, 1_500);

fn utility_node(text: &str) -> Option<Node> {
    let word = text.trim_start().split([' ', ';']).next().unwrap();
    match word {
        "select" | "insert" => None,
        "execute" => Some(Node::ExecuteStmt(Box::default())),
        "prepare" => Some(Node::PrepareStmt(Box::default())),
        _ => Some(Node::CheckPointStmt(Box::default())),
    }
}

/// The constants of a text: its numbers, and as one those of the lists between parentheses after `in`.
fn constants(text: &str) -> Vec<Node> {
    let at = |i: usize| i32::try_from(i).unwrap();
    let constant = |i: usize| -> Node {
        Const { consttype: INT4OID, location: at(i), ..Const::default() }.into()
    };
    let numbers = |from: usize, to: usize| -> Vec<usize> {
        let b = text.as_bytes();
        let starts = |i: &usize| {
            b[*i].is_ascii_digit() && !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'$')
        };
        (from.max(1)..to).filter(starts).collect()
    };
    let Some(start) = text.find(" in (").map(|i| i + 4) else {
        return numbers(0, text.len()).into_iter().map(constant).collect();
    };
    let end = start + text[start..].find(')').unwrap();
    let elements = numbers(start, end).into_iter().map(constant).collect();
    let list =
        ArrayExpr { elements, list_start: at(start), list_end: at(end), ..ArrayExpr::default() };
    numbers(0, start).into_iter().map(constant).chain([list.into()]).collect()
}

fn analyze(s: &mut Session, raw: &RawStmt, text: &str, _: &mut ParamTypes) -> SqlResult<Query> {
    let target = |expr| TargetEntry { expr: Some(expr), ..TargetEntry::default() }.into();
    let utility_stmt = utility_node(text);
    let command_type =
        if utility_stmt.is_some() { CmdType::CmdUtility } else { CmdType::CmdSelect };
    let target_list = if utility_stmt.is_some() { Vec::new() } else { constants(text) };
    let mut query = Query {
        command_type,
        utility_stmt,
        target_list: target_list.into_iter().map(target).collect(),
        stmt_location: raw.stmt_location,
        stmt_len: raw.stmt_len,
        ..Query::default()
    };
    identify(s, &mut query, text)?;
    Ok(query)
}

fn plan(s: &mut Session, query: Query, _: i32, _: Option<Params>) -> SqlResult<PlannedStmt> {
    s.env().sleep(TIMES.0)?;
    Ok(PlannedStmt {
        command_type: query.command_type,
        query_id: query.query_id,
        utility_stmt: query.utility_stmt,
        stmt_location: query.stmt_location,
        stmt_len: query.stmt_len,
        ..PlannedStmt::default()
    })
}

struct Running(Act);

impl Execution for Running {
    fn desc(&self) -> Rc<TupleDesc> {
        Rc::default()
    }

    fn run(&mut self, s: &mut Session, _: bool, count: u64, _: &mut dyn Dest) -> SqlResult<u64> {
        act(s, self.0)?;
        let rows = if count == 0 { self.0.rows } else { self.0.rows.min(count) };
        self.0.rows -= rows;
        Ok(rows)
    }

    fn finish(&mut self, _: &mut Session) -> SqlResult<()> {
        Ok(())
    }

    fn launches(&self) -> Launches {
        Launches { wanted: 3, launched: 2 }
    }
}

fn act(s: &mut Session, act: Act) -> SqlResult<()> {
    s.env().sleep(TIMES.1)?;
    s.slot::<Usage>().shared.hit += 2;
    s.slot::<Usage>().log_bytes += 100;
    if act.fails {
        return Err(SqlError::internal("it fails"));
    }
    act.inner.map_or(Ok(()), |text| run(s, text, PlannedStmtOrigin::PlanStmtStandard))
}

fn now(s: &mut Session) -> Act {
    let text = s.slot::<StatementContext>().text.clone().unwrap_or_default();
    s.slot::<Script>().0.get(&*text).copied().unwrap_or_default()
}

fn execute(s: &mut Session, _: Rc<PlannedStmt>, _: Params) -> SqlResult<Box<dyn Execution>> {
    let act = now(s);
    Ok(Box::new(Running(act)))
}

fn utility(
    s: &mut Session,
    _: &PlannedStmt,
    text: &str,
    _: Params,
    _: &mut dyn Dest,
) -> SqlResult<UtilityResult> {
    let act_now = now(s);
    act(s, act_now)?;
    let word = text.split([' ', ';']).next().unwrap().to_uppercase();
    let tag = match &*word {
        "REFRESH" => "REFRESH MATERIALIZED VIEW".to_owned(),
        _ => format!("{word} {}", act_now.rows),
    };
    Ok(UtilityResult { tag })
}

/// Runs a text with a statement, as a session does.
fn run(s: &mut Session, text: &str, origin: PlannedStmtOrigin) -> SqlResult<()> {
    let before = s.slot::<StatementContext>().text.replace(text.into());
    let result = run_text(s, text, origin);
    s.slot::<StatementContext>().text = before;
    result
}

fn run_text(s: &mut Session, text: &str, origin: PlannedStmtOrigin) -> SqlResult<()> {
    let stages = *s.slot::<Pipeline>();
    let raw = RawStmt {
        stmt_len: i32::try_from(text.trim_end_matches(';').len()).unwrap(),
        ..RawStmt::default()
    };
    let query = (stages.analyze)(s, &raw, text, &mut ParamTypes::default())?;
    let is_utility = query.utility_stmt.is_some();
    let mut dest = Collect::default();
    if is_utility {
        let plan = PlannedStmt {
            command_type: query.command_type,
            query_id: query.query_id,
            utility_stmt: query.utility_stmt,
            stmt_len: query.stmt_len,
            ..PlannedStmt::default()
        };
        return (stages.utility)(s, &plan, text, Rc::default(), &mut dest).map(|_| ());
    }
    let plan = PlannedStmt { plan_origin: origin, ..(stages.plan)(s, query, 0, None)? };
    let mut execution = (stages.execute)(s, Rc::new(plan), Rc::default())?;
    execution.run(s, true, 0, &mut dest)?;
    execution.finish(s)
}

struct Server {
    library: Library,
    tables: Rc<One>,
}

/// The columns of the last version that these tests look at.
#[derive(Debug, PartialEq)]
struct Seen {
    top: bool,
    query: String,
    calls: i64,
    rows: i64,
}

impl Server {
    fn new() -> Server {
        let mut library = Library::new(&EXTENSION);
        let s = &mut library.kit.session;
        *s.slot::<Pipeline>() = Pipeline { analyze, plan, execute, utility, ..Pipeline::default() };
        let tables = Rc::new(One(RefCell::new(Statements::new(5))));
        install(s, tables.clone());
        Server { library, tables }
    }

    fn set(&mut self, name: &str, value: &str) {
        self.library.kit.session.guc.set(&format!("pg_stat_statements.{name}"), value);
    }

    fn act(&mut self, text: &str, act: Act) {
        self.library.kit.session.slot::<Script>().0.insert(text.to_owned(), act);
    }

    fn run(&mut self, text: &str) {
        run(&mut self.library.kit.session, text, PlannedStmtOrigin::PlanStmtStandard).unwrap();
    }

    /// The rows of a version of the function with this many columns.
    fn read(&mut self, function: &str, columns: usize, with_text: bool) -> SqlResult<Vec<Row>> {
        let column = |i| Attribute::new(format!("c{i}"), INT4OID, -1, Oid(0));
        let desc = TupleDesc::new((0..columns).map(column).collect());
        let args = [Some(with_text.into())];
        Ok(self.library.table(function, &args, Oid(0), Some(desc))?.1)
    }

    fn last(&mut self) -> Vec<Row> {
        self.read("pg_stat_statements_1_13", 54, true).unwrap()
    }

    fn seen(&mut self) -> Vec<Seen> {
        let one = |row: &Row| {
            let int = |i: usize| row.0[i].as_ref().unwrap().as_i64().unwrap();
            Seen {
                top: row.0[2].as_ref().unwrap().as_bool().unwrap(),
                query: row.0[4].as_ref().unwrap().as_str().unwrap().to_owned(),
                calls: int(11),
                rows: int(17),
            }
        };
        let mut seen: Vec<_> = self.last().iter().map(one).collect();
        seen.sort_by(|a, b| a.query.cmp(&b.query));
        seen
    }
}

fn seen(top: bool, query: &str, calls: i64, rows: i64) -> Seen {
    Seen { top, query: query.to_owned(), calls, rows }
}

#[test]
fn the_queries_that_differ_in_their_constants_are_one() {
    let mut server = Server::new();
    let list = "select a from sst where a in (1,2,3)";
    server.act("select 1", Act { rows: 1, ..Act::default() });
    server.act("select 22;", Act { rows: 1, ..Act::default() });
    for text in ["select 1", "select 22;", list, "select a from sst where a in (1,2,3,4)"] {
        server.run(text);
    }
    server.run("select /* in */ 7 + 8");
    assert_eq!(
        server.seen(),
        [
            seen(true, "select $1", 2, 2),
            seen(true, "select /* in */ $1 + $2", 1, 0),
            seen(true, "select a from sst where a in ($1 /*, ... */)", 2, 0),
        ]
    );
}

#[test]
fn what_a_statement_runs_is_followed_when_asked_for() {
    let (outer, inner) = ("select ssf(1)", "select count(*) from sst where a > $1");
    for (track, count) in [("top", 1), ("all", 2), ("none", 0)] {
        let mut server = Server::new();
        server.set("track", track);
        server.act(outer, Act { rows: 1, inner: Some(inner), ..Act::default() });
        server.act(inner, Act { rows: 1, ..Act::default() });
        server.run(outer);
        let all = [seen(false, inner, 1, 1), seen(true, "select ssf($1)", 1, 1)];
        let expected: Vec<_> = all.into_iter().rev().take(count).rev().collect();
        assert_eq!(server.seen(), expected, "{track}");
    }
}

/// Makes the plan of a text ready to be shown, as `EXPLAIN` does.
fn show(s: &mut Session, text: &str, measured: bool) {
    let stages = *s.slot::<Pipeline>();
    let query = (stages.analyze)(s, &RawStmt::default(), text, &mut ParamTypes::default()).unwrap();
    let plan = Rc::new((stages.plan)(s, query, 0, None).unwrap());
    *s.slot::<Purpose>() = Purpose::Show;
    s.slot::<Measure>().on = measured;
    let mut execution = (stages.execute)(s, plan, Rc::default()).unwrap();
    (*s.slot::<Purpose>(), *s.slot::<Measure>()) = Default::default();
    if measured {
        execution.finish(s).unwrap();
    }
}

#[test]
fn a_plan_that_is_only_shown_counts_once() {
    let mut server = Server::new();
    show(&mut server.library.kit.session, "select 1", false);
    assert_eq!(server.seen(), [seen(true, "select $1", 1, 0)]);
    // One whose rows go to a table that is not filled ends as the others.
    show(&mut server.library.kit.session, "select 1", true);
    assert_eq!(server.seen(), [seen(true, "select $1", 2, 0)]);
    server.set("track", "none");
    show(&mut server.library.kit.session, "select 1", false);
    assert_eq!(server.seen(), [seen(true, "select $1", 2, 0)]);
}

#[test]
fn a_plan_that_is_only_shown_says_whether_it_is_for_any_value() {
    let mut server = Server::new();
    let s = &mut server.library.kit.session;
    let stages = *s.slot::<Pipeline>();
    let query =
        (stages.analyze)(s, &RawStmt::default(), "select 1", &mut ParamTypes::default()).unwrap();
    let plan = (stages.plan)(s, query, 0, None).unwrap();
    for plan_origin in
        [PlannedStmtOrigin::PlanStmtCacheGeneric, PlannedStmtOrigin::PlanStmtCacheCustom]
    {
        *s.slot::<Purpose>() = Purpose::Show;
        let plan = PlannedStmt { plan_origin, ..plan.clone() };
        (stages.execute)(s, Rc::new(plan), Rc::default()).unwrap();
    }
    let row = server.last().remove(0);
    assert_eq!((&row.0[50], &row.0[51]), (&Some(1_i64.into()), &Some(1_i64.into())));
}

#[test]
fn the_text_of_a_statement_is_that_of_its_last_analysis() {
    let mut server = Server::new();
    server.run("select a");
    assert_eq!(server.seen(), [seen(true, "select a", 1, 0)]);
    let which = Which::default();
    let all = Reset { which, only_ends: false, at: 7, all: true };
    server.tables.0.borrow_mut().reset(&all);
    // These stages give both the same tree.
    server.run("select b");
    assert_eq!(server.seen(), [seen(true, "select b", 1, 0)]);
}

#[test]
fn a_prepared_statement_counts_and_not_who_runs_it() {
    let mut server = Server::new();
    let (run, inner) = ("execute p1", "select a from sst where b = $1");
    server.act(run, Act { rows: 1, inner: Some(inner), ..Act::default() });
    server.act(inner, Act { rows: 1, ..Act::default() });
    server.run("prepare p1");
    server.run(run);
    server.run(run);
    assert_eq!(server.seen(), [seen(true, inner, 2, 2)]);
}

#[test]
fn the_rows_of_a_command_are_those_it_read() {
    let mut server = Server::new();
    server.act("fetch a", Act { rows: 5, ..Act::default() });
    server.act("vacuum a", Act { rows: 5, ..Act::default() });
    let refresh = "refresh materialized view a";
    server.act(refresh, Act { inner: Some("select a"), ..Act::default() });
    server.act("select a", Act { rows: 9, ..Act::default() });
    ["fetch a", "vacuum a", refresh].iter().for_each(|text| server.run(text));
    // These stages give the three the same tree, so the text and the identifier are those of the first one.
    assert_eq!(server.seen(), [seen(true, "fetch a", 3, 14)]);
    server.set("track_utility", "off");
    server.run("fetch a");
    assert_eq!(server.seen()[0].calls, 3);
}

#[test]
fn the_times_the_plans_and_what_was_read_are_added() {
    let mut server = Server::new();
    server.set("track_planning", "on");
    let s = &mut server.library.kit.session;
    run(s, "select 1", PlannedStmtOrigin::PlanStmtCacheGeneric).unwrap();
    run(s, "select 2", PlannedStmtOrigin::PlanStmtCacheCustom).unwrap();
    let row = server.last().remove(0);
    let value = |i: usize| row.0[i].clone().unwrap();
    let float = |i: usize| value(i).as_f64().unwrap();
    assert_eq!((value(5), float(6), float(9)), (Datum::from(2_i64), 6.0, 3.0));
    assert_eq!((float(12), float(13), float(14), float(15), float(16)), (3.0, 1.5, 1.5, 1.5, 0.0));
    // Those of a plan and those of a run, whose blocks are only of the runs here.
    assert_eq!(value(18), Datum::from(4_i64));
    let written = server.library.write(teseladb_rel_core::ids::pg_type::NUMERICOID, &value(36));
    assert_eq!(written, "200");
    assert_eq!((value(48), value(49)), (Datum::from(6_i64), Datum::from(4_i64)));
    assert_eq!((value(50), value(51)), (Datum::from(1_i64), Datum::from(1_i64)));
}

#[test]
fn one_that_fails_is_not_seen() {
    let mut server = Server::new();
    server.act("select 1", Act { fails: true, ..Act::default() });
    let s = &mut server.library.kit.session;
    run(s, "select 1", PlannedStmtOrigin::PlanStmtStandard).unwrap_err();
    assert_eq!(server.seen(), []);
    // But its text is kept, and what comes after it is still at the top.
    assert_eq!(server.tables.0.borrow().iter().count(), 1);
    server.run("select 2");
    assert_eq!(server.seen(), [seen(true, "select $1", 1, 0)]);
}

#[test]
fn there_are_no_identifiers_when_they_are_off() {
    let mut server = Server::new();
    server.library.kit.session.guc.set("compute_query_id", "off");
    server.run("select 1");
    assert_eq!(server.seen(), []);
    let s = &mut server.library.kit.session;
    s.guc.set("compute_query_id", "auto");
    assert!(has_query_ids(s));
    *s.slot::<QueryIds>() = QueryIds::default();
    assert!(!has_query_ids(s));
    s.guc.set("compute_query_id", "on");
    assert!(has_query_ids(s));
}

#[test]
fn each_version_has_its_columns() {
    let mut server = Server::new();
    server.run("select 1");
    let versions = [
        ("pg_stat_statements", 14),
        ("pg_stat_statements", 18),
        ("pg_stat_statements_1_2", 19),
        ("pg_stat_statements_1_3", 23),
        ("pg_stat_statements_1_8", 32),
        ("pg_stat_statements_1_9", 33),
        ("pg_stat_statements_1_10", 43),
        ("pg_stat_statements_1_11", 49),
        ("pg_stat_statements_1_12", 52),
        ("pg_stat_statements_1_13", 54),
    ];
    for (function, columns) in versions {
        let rows = server.read(function, columns, true).unwrap();
        assert_eq!((rows.len(), rows[0].0.len()), (1, columns), "{function}");
        let error = server.read(function, columns + 1, true).unwrap_err();
        assert_eq!(error.message, "incorrect number of output arguments");
    }
    let row = server.read("pg_stat_statements_1_13", 54, false).unwrap().remove(0);
    assert!(row.0[3].is_some() && row.0[4].is_none());
}

#[test]
fn who_cannot_see_the_statistics_sees_only_its_own_texts() {
    let mut server = Server::new();
    server.run("select 1");
    server.library.kit.session.database = Oid(1);
    server.library.kit.session.user = Oid(20_000);
    server.run("select 1");
    let texts: Vec<_> =
        server.last().iter().map(|r| (r.0[0].clone(), r.0[3].is_some(), r.0[4].clone())).collect();
    let user = |oid| Some(Datum::from(Oid(oid)));
    assert_eq!(
        texts,
        [
            (user(10), false, text("<insufficient privilege>")),
            (user(20_000), true, text("select $1")),
        ]
    );
}

#[test]
fn they_are_forgotten_on_request() {
    let mut server = Server::new();
    let args = |query: i64| [Some(Oid(0).into()), Some(Oid(0).into()), Some(query.into())];
    server.run("select 1");
    server.run("select 1 + 2");
    let id = server.last()[0].0[3].clone().unwrap().as_i64().unwrap();
    server.library.call("pg_stat_statements_reset_1_7", &args(id), &[]).unwrap();
    assert_eq!(server.seen().len(), 1);
    // Not all of them, so the statistics of the table go on.
    assert_eq!(server.tables.0.borrow().since, 5);
    let ends = [&args(0)[..], &[Some(true.into())]].concat();
    let at = server.library.call("pg_stat_statements_reset_1_11", &ends, &[]).unwrap();
    let row = server.last().remove(0);
    assert_eq!((row.0[13].clone(), row.0[14].clone()), (Some(0.0.into()), Some(0.0.into())));
    assert_eq!(row.0[53], at);
    assert_ne!(row.0[52], at);
    let answer = server.library.call("pg_stat_statements_reset", &[], &[]).unwrap();
    assert_eq!((answer, server.seen()), (text(""), vec![]));
    let now = server.library.kit.session.env().now();
    assert_eq!(server.tables.0.borrow().since, now);
    assert!(server.library.call("pg_stat_statements_info", &[], &[]).unwrap().is_some());
}

#[test]
fn it_has_to_be_loaded_with_the_server() {
    let mut library = Library::new(&EXTENSION);
    let error = library.call("pg_stat_statements_reset", &[], &[]).unwrap_err();
    assert_eq!(error.code.as_str(), "55000");
    assert_eq!(error.message, "pg_stat_statements must be loaded via \"shared_preload_libraries\"");
}
