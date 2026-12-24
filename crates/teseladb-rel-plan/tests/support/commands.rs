//! `EXPLAIN` of the statements that are not one query, its options and what is not a node. What is expected is what the
//! reference server gave.

use std::cell::Cell;
use std::rc::Rc;

use teseladb_names::rel::EXPLAIN_NAMESPACE;
use teseladb_rel_core::ids::{pg_class, pg_constraint, pg_type};
use teseladb_rel_core::usage::{BlockUsage, Usage};
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, SqlState, states};
use teseladb_rel_exec::foreign::{
    ForeignAccess, ForeignAccesses, ForeignCall, ForeignChangeExplain, ForeignExplain, ForeignFact,
    ForeignRows,
};
use teseladb_rel_nodes::explain::{Explaining, MemoryUse, Purpose};
use teseladb_rel_nodes::instrument::{Detail, Measure, NodeReport, Report, TriggerReport};
use teseladb_rel_nodes::pipeline::{Collect, Params, Pipeline};
use teseladb_rel_nodes::{
    Alias, CmdType, CreateTableAsStmt, DeclareCursorStmt, ExecuteStmt, ExplainStmt, ForeignScan,
    IntoClause, ModifyTable, Node, NotifyStmt, ObjectType, Plan, PlannedStmt, Query, RTEKind,
    RangeTblEntry, ResultPlan, ResultType, Scan, VacuumStmt, from_text,
};
use teseladb_rel_plan::explain::explain;

use super::explain::{explained, options, ran, written};
use super::{TABLES, kit, on_a_thread};

/// What the rules make of the next queries.
#[derive(Default)]
struct Rewritten(Vec<Vec<Query>>);

/// What was asked of the execution.
#[derive(Default)]
struct Asked(Option<(Purpose, Measure)>);

fn result() -> PlannedStmt {
    let result_type = ResultType::ResultTypeScan;
    let plan = Plan { plan_rows: 1.0, plan_width: 4, total_cost: 0.01, ..Plan::default() };
    let node = ResultPlan { plan, result_type, ..ResultPlan::default() };
    PlannedStmt { plan_tree: Some(node.into()), ..PlannedStmt::default() }
}

fn select() -> Query {
    Query { command_type: CmdType::CmdSelect, ..Query::default() }
}

fn utility(stmt: impl Into<Node>) -> Query {
    let utility_stmt = Some(stmt.into());
    Query { command_type: CmdType::CmdUtility, utility_stmt, ..Query::default() }
}

/// What `EXPLAIN` gives when the rules make these queries of the statement, and then these of the ones inside it.
fn told(s: &mut Session, statement: &str, queries: Vec<Vec<Query>>) -> SqlResult<String> {
    s.slot::<Rewritten>().0 = queries;
    let pipeline = s.slot::<Pipeline>();
    pipeline.rewrite = |s, _| Ok(s.slot::<Rewritten>().0.remove(0));
    pipeline.plan = |_, _, _, _| Ok(result());
    pipeline.execute = |s, _, _| {
        let asked = (*s.slot::<Purpose>(), *s.slot::<Measure>());
        s.slot::<Asked>().0 = Some(asked);
        Ok(ran(Report::default()))
    };
    let asked = s.slot::<Explaining>();
    asked.identify = |_, _, _| Ok(());
    let stmt = ExplainStmt { query: Some(select().into()), options: options(statement) };
    let mut lines = Collect::default();
    explain(s, &stmt, statement, &Params::from([]), &mut lines)?;
    written(&lines)
}

fn with_session(work: impl FnOnce(&mut Session) + Send + 'static) {
    on_a_thread(move || work(&mut kit(TABLES).session));
}

pub fn check_several_plans() {
    with_session(|s| {
        let notify = || utility(NotifyStmt::default());
        let three = || vec![vec![select(), select(), notify()]];
        let text = told(s, "explain (costs off)", three()).unwrap();
        assert_eq!(text, "Result\n\nResult\n\nNOTIFY");
        let yaml = told(s, "explain (costs off, format yaml)", three()).unwrap();
        let node = "- Plan: \n    Node Type: \"Result\"\n    Parallel Aware: false
    Async Capable: false\n    Disabled: false\n";
        assert_eq!(yaml, format!("{node}{node}- \"Notify\""));
        let json = told(s, "explain (costs off, format json)", three()).unwrap();
        let node = "  {\n    \"Plan\": {\n      \"Node Type\": \"Result\",
      \"Parallel Aware\": false,\n      \"Async Capable\": false,
      \"Disabled\": false\n    }\n  },\n";
        assert_eq!(json, format!("[\n{node}{node}  \"Notify\"\n]"));
        let xml = told(s, "explain (costs off, format xml)", three()).unwrap();
        let node = "  <Query>\n    <Plan>\n      <Node-Type>Result</Node-Type>
      <Parallel-Aware>false</Parallel-Aware>\n      <Async-Capable>false</Async-Capable>
      <Disabled>false</Disabled>\n    </Plan>\n  </Query>\n";
        let start = format!("<explain xmlns=\"{EXPLAIN_NAMESPACE}\">\n");
        assert_eq!(xml, format!("{start}{node}{node}  <Notify />\n</explain>"));
    });
}

pub fn check_no_plan() {
    with_session(|s| {
        let nothing = || vec![Vec::new()];
        assert_eq!(told(s, "explain", nothing()).unwrap(), "Query rewrites to nothing");
        assert_eq!(told(s, "explain (format json)", nothing()).unwrap(), "[\n]");
        assert_eq!(told(s, "explain (format yaml)", nothing()).unwrap(), "");
        let other = || vec![vec![utility(VacuumStmt::default())]];
        let text = "Utility statements have no plan structure";
        assert_eq!(told(s, "explain", other()).unwrap(), text);
        assert_eq!(told(s, "explain (format yaml)", other()).unwrap(), "- \"Utility Statement\"");
    });
}

pub fn check_commands() {
    with_session(|s| {
        let cost = "Result  (cost=0.00..0.01 rows=1 width=4)";
        let table = |objtype, skip_data| {
            let into = IntoClause { skip_data, ..IntoClause::default() };
            let into = Some(Box::new(into));
            let query = Some(select().into());
            let stmt = CreateTableAsStmt { objtype, into, query, ..CreateTableAsStmt::default() };
            vec![vec![utility(stmt)], vec![select()]]
        };
        let (of_table, of_view) = (ObjectType::ObjectTable, ObjectType::ObjectMatview);
        s.slot::<Explaining>().table_exists = |_, _| Ok(true);
        assert_eq!(told(s, "explain", table(of_table, false)).unwrap(), "");
        let json = told(s, "explain (format json)", table(of_table, false)).unwrap();
        assert_eq!(json, "[\n  \"CREATE TABLE AS\"\n]");
        let json = told(s, "explain (format json)", table(of_view, false)).unwrap();
        assert_eq!(json, "[\n  \"CREATE MATERIALIZED VIEW\"\n]");
        s.slot::<Explaining>().table_exists = |_, _| Ok(false);
        assert_eq!(told(s, "explain", table(of_table, false)).unwrap(), cost);
        s.slot::<Explaining>().new_table = |_| Ok(Box::new(Collect::default()));
        let quiet = "explain (analyze, costs off, timing off, summary off, buffers off)";
        assert_eq!(told(s, quiet, table(of_table, true)).unwrap(), "Result (never executed)");
        // The plan of a table without rows is only shown.
        assert_eq!(s.slot::<Asked>().0.map(|a| a.0), Some(Purpose::Show));
        let query = Some(select().into());
        let cursor = DeclareCursorStmt { query, ..DeclareCursorStmt::default() };
        let cursor = vec![vec![utility(cursor)], vec![select()]];
        assert_eq!(told(s, "explain", cursor).unwrap(), cost);
        s.slot::<Explaining>().prepared = |_, _, params, _| {
            let notify = Some(NotifyStmt::default().into());
            let command_type = CmdType::CmdUtility;
            let notify =
                PlannedStmt { command_type, utility_stmt: notify, ..PlannedStmt::default() };
            Ok((vec![Rc::new(result()), Rc::new(notify)], params.clone()))
        };
        let execute = vec![vec![utility(ExecuteStmt::default())]];
        assert_eq!(told(s, "explain", execute).unwrap(), format!("{cost}\n\nNOTIFY"));
    });
}

pub fn check_purposes() {
    with_session(|s| {
        let mut asked = |statement| {
            told(s, statement, vec![vec![select()]]).unwrap();
            // Nothing is left for the plans that come after.
            assert_eq!(*s.slot::<Purpose>(), Purpose::Run);
            assert_eq!(*s.slot::<Measure>(), Measure::default());
            s.slot::<Asked>().0.take().unwrap()
        };
        let none = Measure::default();
        assert_eq!(asked("explain"), (Purpose::Show, none));
        assert_eq!(asked("explain (generic_plan)"), (Purpose::ShowGeneric, none));
        let all = Measure { on: true, time: true, usage: true };
        assert_eq!(asked("explain (analyze)"), (Purpose::Run, all));
        let counts = Measure { on: true, time: false, usage: false };
        assert_eq!(asked("explain (analyze, timing off, buffers off)"), (Purpose::Run, counts));
        let log = Measure { usage: true, ..counts };
        assert_eq!(asked("explain (analyze, timing off, buffers off, wal)"), (Purpose::Run, log));
    });
}

pub fn check_options() {
    with_session(|s| {
        let (syntax, value) = (states::SYNTAX_ERROR, states::INVALID_PARAMETER_VALUE);
        let both = "EXPLAIN options ANALYZE and GENERIC_PLAN cannot be used together";
        let cases: [(&str, SqlState, &str); 11] = [
            ("analyze 2", syntax, "analyze requires a Boolean value"),
            ("analyze maybe", syntax, "analyze requires a Boolean value"),
            ("format csv", value, "unrecognized value for EXPLAIN option \"format\": \"csv\""),
            (
                "serialize what",
                value,
                "unrecognized value for EXPLAIN option \"serialize\": \"what\"",
            ),
            ("nothing", syntax, "unrecognized EXPLAIN option \"nothing\""),
            ("timing", value, "EXPLAIN option TIMING requires ANALYZE"),
            ("wal", value, "EXPLAIN option WAL requires ANALYZE"),
            ("io", value, "EXPLAIN option IO requires ANALYZE"),
            ("serialize", value, "EXPLAIN option SERIALIZE requires ANALYZE"),
            ("analyze, generic_plan", value, both),
            ("format", syntax, "format requires a parameter"),
        ];
        for (option, code, message) in cases {
            let statement = format!("explain ({option}) select 1");
            let error = told(s, &statement, vec![vec![select()]]).unwrap_err();
            assert_eq!((error.code, error.message.as_str()), (code, message), "{option}");
        }
    });
}

pub fn check_the_rest_of_a_plan() {
    with_session(|s| {
        let one = || vec![vec![select()]];
        s.slot::<Explaining>().settings = |_| {
            let all = [("work_mem", "8MB"), ("enable_seqscan", "off")];
            Ok(all.map(|(name, value)| (name.to_owned(), Some(value.to_owned()))).to_vec())
        };
        let text = told(s, "explain (costs off, settings)", one()).unwrap();
        assert_eq!(text, "Result\nSettings: work_mem = '8MB', enable_seqscan = 'off'");
        let json = told(s, "explain (costs off, settings, format json)", one()).unwrap();
        let settings = "    \"Settings\": {\n      \"work_mem\": \"8MB\",
      \"enable_seqscan\": \"off\"\n    }\n  }\n]";
        assert!(json.ends_with(settings), "{json}");
        let xml = told(s, "explain (costs off, settings, format xml)", one()).unwrap();
        let settings = "    <Settings>\n      <work_mem>8MB</work_mem>
      <enable_seqscan>off</enable_seqscan>\n    </Settings>\n  </Query>\n</explain>";
        assert!(xml.ends_with(settings), "{xml}");
        thread_local!(static USED: Cell<u64> = const { Cell::new(0) });
        s.slot::<Explaining>().memory = |_| {
            let used = USED.replace(USED.get() + 6 * 1024);
            Ok(MemoryUse { used, allocated: used / 6 * 8 })
        };
        let text = told(s, "explain (costs off, memory)", one()).unwrap();
        assert_eq!(text, "Result\nPlanning:\n  Memory: used=6kB  allocated=8kB");
        let json = told(s, "explain (costs off, memory, format json)", one()).unwrap();
        let memory = "    \"Planning\": {\n      \"Memory Used\": 6,
      \"Memory Allocated\": 8\n    }\n  }\n]";
        assert!(json.ends_with(memory), "{json}");
        let all = told(s, "explain (analyze, costs off, buffers off, serialize binary)", one());
        let all = all.unwrap();
        let lines: Vec<&str> = all.lines().collect();
        let [node, planning, serialization, execution] = lines[..] else { panic!("{all}") };
        assert_eq!(node, "Result (never executed)");
        assert!(planning.starts_with("Planning Time: ") && planning.ends_with(" ms"), "{all}");
        assert!(serialization.starts_with("Serialization: time="), "{all}");
        assert!(serialization.ends_with(" ms  output=0kB  format=binary"), "{all}");
        assert!(execution.starts_with("Execution Time: ") && execution.ends_with(" ms"), "{all}");
    });
}

/// The plan of a statement of the file, without its options, and the number of its table.
fn change(cases: &str, statement: &str) -> (PlannedStmt, Oid) {
    let case = cases.split("\n%%\n").find(|c| c.contains(statement)).expect("the statement");
    let plan = case.split("\n--\n").nth(2).expect("the plan");
    let stmt = from_text::<PlannedStmt>(plan).expect("a plan");
    let Some(Node::RangeTblEntry(table)) = stmt.rtable.first() else { panic!("a table") };
    let table = table.relid;
    (stmt, table)
}

fn did(loops: u64, rows: u64, second: u64, detail: Detail) -> NodeReport {
    let mut did = NodeReport { loops, rows, ..NodeReport::default() };
    did.facts.second = second;
    did.facts.detail = detail;
    did
}

const QUIET: &str = "explain (analyze, costs off, timing off, summary off, buffers off)";

pub fn check_conflicts(cases: &'static str) {
    with_session(move |s| {
        let (stmt, table) = change(cases, "on conflict (id) do update set c = excluded.c");
        let mut top = did(1, 0, 2, Detail::None);
        top.facts.filtered = [1, 0];
        let nodes = [(0, top), (1, did(1, 6, 0, Detail::None))].into_iter().collect();
        let trigger = |name: &str, calls| TriggerReport {
            relation: table,
            name: name.to_owned(),
            constraint: Oid::INVALID,
            time: 1500,
            calls,
        };
        let triggers = vec![trigger("tr", 6), trigger("a", 2), trigger("quiet", 0)];
        let report = Report { nodes, triggers };
        let mut tell = |statement: &str| {
            explained(s, statement, (stmt.clone(), report.clone()), Default::default()).unwrap()
        };
        let text = tell(QUIET);
        let wanted = "Insert on keyed k (actual rows=0.00 loops=1)
  Conflict Resolution: UPDATE
  Conflict Arbiter Indexes: keyed_pkey
  Conflict Filter: (k.d > 3)
  Rows Removed by Conflict Filter: 1
  Tuples Inserted: 4
  Conflicting Tuples: 2
  ->  Result (actual rows=6.00 loops=1)
Trigger a: calls=2
Trigger tr: calls=6";
        assert_eq!(text, wanted);
        let timed = tell("explain (analyze, costs off, summary off, buffers off)");
        assert!(timed.ends_with("Trigger a: time=1.500 calls=2\nTrigger tr: time=1.500 calls=6"));
        let json =
            tell("explain (analyze, costs off, timing off, summary off, buffers off, format json)");
        let triggers = "    \"Triggers\": [\n      {\n        \"Trigger Name\": \"a\",
        \"Relation\": \"keyed\",\n        \"Calls\": 2\n      },\n      {
        \"Trigger Name\": \"tr\",\n        \"Relation\": \"keyed\",
        \"Calls\": 6\n      }\n    ]\n  }\n]";
        assert!(json.ends_with(triggers), "{json}");
        let counts = "      \"Tuples Inserted\": 4,\n      \"Conflicting Tuples\": 2,\n";
        assert!(json.contains(counts), "{json}");
    });
}

pub fn check_constraints(cases: &'static str) {
    with_session(move |s| {
        let (stmt, table) = change(cases, "insert into tiny values (1, 2)");
        let catalog = s.catalog();
        let row = catalog.scan(s, pg_constraint::CONSTRAINT_RELATION_ID, &[]).unwrap().remove(0);
        let constraint = row.oid(pg_constraint::OID).unwrap();
        let name = row.str(pg_constraint::CONNAME).unwrap().to_owned();
        let trigger = |relation| TriggerReport {
            relation,
            name: "RI_ConstraintTrigger_c_1".to_owned(),
            constraint,
            time: 0,
            calls: 2,
        };
        let mut tell = |statement: &str, relation| {
            let report = Report { triggers: vec![trigger(relation)], ..Report::default() };
            explained(s, statement, (stmt.clone(), report), Default::default()).unwrap()
        };
        let text = tell(QUIET, table);
        assert!(text.ends_with(&format!("\nTrigger for constraint {name}: calls=2")), "{text}");
        let verbose = QUIET.replace("analyze", "analyze, verbose");
        let text = tell(&verbose, table);
        let line = format!("\nTrigger RI_ConstraintTrigger_c_1 for constraint {name}: calls=2");
        assert!(text.ends_with(&line), "{text}");
        // One of a table that the statement does not name says of which it is.
        let (_, other) = change(cases, "insert into keyed values (1, 2, 'b', 3, 4) on conflict do");
        let text = tell(QUIET, other);
        let line = format!("\nTrigger for constraint {name} on keyed: calls=2");
        assert!(text.ends_with(&line), "{text}");
        let json = tell(&QUIET.replace(")", ", format json)"), table);
        let line = format!("\"Constraint Name\": \"{name}\",\n        \"Relation\": \"tiny\",");
        assert!(json.contains(&line), "{json}");
    });
}

pub fn check_merge(cases: &'static str) {
    with_session(move |s| {
        let (stmt, _) = change(cases, "merge into small s using tiny t");
        let top = did(1, 0, 0, Detail::Merge(2, 2, 1));
        let child = stmt.plan_tree.as_ref().and_then(Node::plan).and_then(|p| p.lefttree.as_ref());
        let child = child.and_then(Node::plan).expect("a child").plan_node_id;
        let nodes = [(0, top), (child, did(1, 18, 0, Detail::None))].into_iter().collect();
        let report = Report { nodes, ..Report::default() };
        let mut tell = |statement: &str| {
            explained(s, statement, (stmt.clone(), report.clone()), Default::default()).unwrap()
        };
        let text = tell(QUIET);
        let line = "\n  Tuples: inserted=2 updated=2 deleted=1 skipped=13\n";
        assert!(text.contains(line), "{text}");
        let json = tell(&QUIET.replace(")", ", format json)"));
        let counts = "      \"Tuples Inserted\": 2,\n      \"Tuples Updated\": 2,
      \"Tuples Deleted\": 1,\n      \"Tuples Skipped\": 13,\n";
        assert!(json.contains(counts), "{json}");
    });
}

pub fn check_usage(cases: &'static str) {
    with_session(move |s| {
        let (stmt, _) = change(cases, "insert into tiny values (1, 2)");
        let shared = BlockUsage { hit: 2, ..BlockUsage::default() };
        let local =
            BlockUsage { hit: 1, read: 1, dirtied: 3, written: 2, read_time: 1500, ..shared };
        let usage = Usage { shared, local, log_records: 1, log_bytes: 72, ..Usage::default() };
        let top = NodeReport { usage, ..did(1, 0, 0, Detail::None) };
        let nodes = [(0, top)].into_iter().collect();
        let report = Report { nodes, ..Report::default() };
        let mut tell = |statement: &str| {
            explained(s, statement, (stmt.clone(), report.clone()), Default::default()).unwrap()
        };
        let text = tell("explain (analyze, costs off, timing off, summary off, wal)");
        let wanted = "Insert on tiny (actual rows=0.00 loops=1)
  Buffers: shared hit=2, local hit=1 read=1 dirtied=3 written=2
  I/O Timings: local read=1.500
  WAL: records=1 bytes=72
  ->  Result (never executed)";
        assert_eq!(text, wanted);
        let json = tell(&QUIET.replace(")", ", wal, format json)"));
        let log = "      \"WAL Records\": 1,\n      \"WAL FPI\": 0,\n      \"WAL Bytes\": 72,
      \"WAL FPI Bytes\": 0,\n      \"WAL Buffers Full\": 0,\n";
        assert!(json.contains(log), "{json}");
    });
}

/// A wrapper that says all it was asked.
struct Far;

impl ForeignAccess for Far {
    fn open(&self, _: &mut Session, _: &ForeignCall<'_>) -> SqlResult<Box<dyn ForeignRows>> {
        Err(SqlError::internal("nothing is read"))
    }

    fn explain(
        &self,
        _: &mut Session,
        asked: &ForeignExplain<'_>,
    ) -> SqlResult<Vec<(String, ForeignFact)>> {
        assert_eq!(asked.range.len(), asked.names.len());
        let names = asked.names.iter().flatten().map(|n| &**n).collect::<Vec<_>>();
        let name = asked.relation.map_or_else(|| names.join(" and "), |r| r.name.clone());
        let mut facts = vec![("Foreign File".to_owned(), ForeignFact::Text(name))];
        if asked.costs {
            facts.push(("Foreign File Size".to_owned(), ForeignFact::Integer(35, "b")));
        }
        if asked.verbose {
            facts.push(("Batch Size".to_owned(), ForeignFact::Integer(10, "")));
        }
        Ok(facts)
    }

    fn explain_change(
        &self,
        _: &mut Session,
        asked: &ForeignChangeExplain<'_>,
    ) -> SqlResult<Vec<(String, ForeignFact)>> {
        assert_eq!((asked.operation, asked.costs), (CmdType::CmdInsert, false));
        let [Node::String(sql)] = asked.private else { panic!("what is in the plan") };
        let batch = ForeignFact::Integer(if asked.one_by_one { 1 } else { 10 }, "");
        let sql = format!("{sql} {}", asked.relation.name);
        Ok(vec![("Remote SQL".to_owned(), ForeignFact::Text(sql)), ("Batch Size".into(), batch)])
    }
}

fn far_table(relid: Oid, name: &str) -> Node {
    let eref = Alias { aliasname: Some(name.into()), colnames: vec![] };
    let relkind = pg_class::RELKIND_FOREIGN_TABLE;
    let eref = Some(Box::new(eref));
    let rtekind = RTEKind::RteRelation;
    RangeTblEntry { rtekind, relid, relkind, eref, ..RangeTblEntry::default() }.into()
}

pub fn check_foreign() {
    const SERVER: Oid = Oid(70_000);
    on_a_thread(|| {
        let mut kit = kit(TABLES);
        let table = kit.table("far", &[("a", pg_type::INT4OID)], &[]);
        kit.foreign(table, SERVER);
        let s = &mut kit.session;
        s.slot::<ForeignAccesses>().add("boolin", Rc::new(Far));
        let tell = |s: &mut Session, statement: &str, scanrelid| {
            let scan = Scan { scanrelid, ..Scan::default() };
            let fs_base_relids = if scanrelid == 0 { 1..=2 } else { 1..=1 }.collect();
            let operation = CmdType::CmdSelect;
            let node = ForeignScan {
                operation,
                scan,
                fs_server: SERVER,
                fs_base_relids,
                ..ForeignScan::default()
            };
            let (plan_tree, rtable) =
                (Some(node.into()), vec![far_table(table, "far"), far_table(table, "far")]);
            let command_type = CmdType::CmdSelect;
            let stmt = PlannedStmt { command_type, plan_tree, rtable, ..PlannedStmt::default() };
            explained(s, statement, (stmt, Report::default()), Default::default()).unwrap()
        };
        let text = tell(s, "explain (costs off)", 1);
        assert_eq!(text, "Foreign Scan on far\n  Foreign File: far");
        let text = tell(s, "explain (verbose)", 1);
        let facts = "\n  Foreign File: far\n  Foreign File Size: 35 b\n  Batch Size: 10";
        assert!(text.ends_with(facts), "{text}");
        let json = tell(s, "explain (format json)", 1);
        let facts = "\"Foreign File\": \"far\",\n      \"Foreign File Size\": 35\n";
        assert!(json.contains(facts), "{json}");
        // A scan of several tables asks the wrapper of their server.
        let text = tell(s, "explain (costs off)", 0);
        assert_eq!(text, "Foreign Scan\n  Foreign File: far and far_1");
    });
}

pub fn check_foreign_changes() {
    const SERVER: Oid = Oid(70_000);
    on_a_thread(|| {
        let mut kit = kit(TABLES);
        let mut table = |name: &str| {
            let table = kit.table(name, &[("a", pg_type::INT4OID)], &[]);
            kit.foreign(table, SERVER);
            table
        };
        let (one, other) = (table("one"), table("other"));
        let s = &mut kit.session;
        s.slot::<ForeignAccesses>().add("boolin", Rc::new(Far));
        let change = |tables: i32, returning_lists: Vec<Node>, direct: bool| {
            let private = Node::List(vec![Node::String("INSERT INTO".into())]);
            let node = ModifyTable {
                operation: CmdType::CmdInsert,
                nominal_relation: 1,
                result_relations: (1..=tables).map(Node::IntItem).collect(),
                fdw_priv_lists: vec![private; 2],
                fdw_direct_modify_plans: (0..usize::from(direct)).collect(),
                returning_lists,
                ..ModifyTable::default()
            };
            let rtable = vec![far_table(one, "one"), far_table(other, "other")];
            let plan_tree = Some(node.into());
            PlannedStmt { plan_tree, rtable, ..PlannedStmt::default() }
        };
        let mut tell = |stmt: PlannedStmt| {
            let given = (stmt, Report::default());
            explained(s, "explain (costs off)", given, Default::default()).unwrap()
        };
        let text = tell(change(1, Vec::new(), false));
        let facts = "\n  Remote SQL: INSERT INTO one\n  Batch Size: 10";
        assert_eq!(text, format!("Insert on one{facts}"));
        // A row that something here has to see goes by itself.
        let returning = Node::List(vec![Node::Null]);
        let text = tell(change(1, vec![returning], false));
        assert!(text.ends_with("\n  Batch Size: 1"), "{text}");
        assert_eq!(tell(change(1, Vec::new(), true)), "Insert on one");
        let wanted = "Insert on one
  Foreign Insert on one
    Remote SQL: INSERT INTO one
    Batch Size: 10
  Foreign Insert on other
    Remote SQL: INSERT INTO other
    Batch Size: 10";
        assert_eq!(tell(change(2, Vec::new(), false)), wanted);
    });
}
