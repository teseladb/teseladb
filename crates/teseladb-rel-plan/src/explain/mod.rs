//! `EXPLAIN`: the plan of a statement in words, and what it did when it runs (FR-010). Translated from commands/explain.c and
//! `ExplainExecuteQuery` of commands/prepare.c of the reference (see NOTICE).
//!
//! The options that an extension adds, and what it does with a plan or with a node, have no place here: no extension that
//! TeselaDB brings has them.

mod detail;
mod did;
mod format;
mod keys;
mod modify;
mod node;
mod serialize;
mod state;
mod subplans;
mod target;
mod title;
mod triggers;
mod usage;
mod workers;

use std::rc::Rc;

use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::usage::Usage;
use teseladb_rel_core::{Attribute, Datum, HashSet, Row, Session, SqlError, SqlResult, TupleDesc};
use teseladb_rel_nodes::explain::{Explaining, MemoryUse, Purpose};
use teseladb_rel_nodes::instrument::{Measure, Report};
use teseladb_rel_nodes::pipeline::{Dest, Execution, Params, Pipeline};
use teseladb_rel_nodes::{
    Bitmapset, CURSOR_OPT_PARALLEL_OK, CmdType, CreateTableAsStmt, ExecuteStmt, ExplainStmt,
    IntoClause, Node, ObjectType, PlannedStmt, Query, RTEKind,
};

use self::format::{Format, Output};
use self::node::{Writer, children, plan_of, planned};
use self::serialize::{Metrics, Serializer};
use self::state::{Options, Serialize, options};
use self::subplans::{Ready, subplans};
use self::usage::{buffers, has_buffers, memory, millis};

/// What it took to make a plan.
#[derive(Clone, Copy, Default)]
struct Planning {
    time: u64,
    usage: Usage,
    memory: MemoryUse,
}

/// A statement being explained.
struct Explain<'a> {
    o: Options,
    out: Output,
    /// The text of the statement.
    text: &'a str,
}

/// Rows nobody wants.
struct Nowhere;

impl Dest for Nowhere {
    fn start(&mut self, _: &mut Session, _: &Rc<TupleDesc>) -> SqlResult<()> {
        Ok(())
    }

    fn row(&mut self, _: &mut Session, _: &Row) -> SqlResult<bool> {
        Ok(true)
    }
}

/// Runs an `EXPLAIN` and gives its lines, or the whole report in one row in the formats for programs: `ExplainQuery`. The
/// text is that of the statement, and the parameters are those of whoever runs it.
pub fn explain(
    s: &mut Session,
    stmt: &ExplainStmt,
    text: &str,
    params: &Params,
    dest: &mut dyn Dest,
) -> SqlResult<()> {
    let o = options(s, stmt, text)?;
    let mut explain = Explain { o, out: Output::new(o.format), text };
    let queries = explain.rewritten(s, stmt.query.as_ref())?;
    explain.out.begin();
    if queries.is_empty() && explain.out.is_text() {
        explain.out.push("Query rewrites to nothing\n");
    }
    for (i, query) in queries.into_iter().enumerate() {
        if i > 0 {
            explain.out.separate();
        }
        explain.query(s, query, CURSOR_OPT_PARALLEL_OK, None, params)?;
    }
    explain.out.end();
    give(s, &explain.out, dest)
}

/// Gives the report.
fn give(s: &mut Session, out: &Output, dest: &mut dyn Dest) -> SqlResult<()> {
    let type_oid = match out.format {
        Format::Xml => pg_type::XMLOID,
        Format::Json => pg_type::JSONOID,
        Format::Text | Format::Yaml => pg_type::TEXTOID,
    };
    let collation = s.type_info(type_oid)?.collation;
    let column = Attribute::new("QUERY PLAN", type_oid, -1, collation);
    dest.start(s, &Rc::new(TupleDesc::new(vec![column])))?;
    let mut line = |text: &str| dest.row(s, &Row(vec![Some(Datum::text(text))]));
    if !out.is_text() {
        return line(&out.text).map(|_| ());
    }
    for text in out.text.lines() {
        if !line(text)? {
            break;
        }
    }
    Ok(())
}

/// Something that starts at a moment.
struct Clock(i64);

impl Clock {
    fn start(s: &Session) -> Clock {
        Clock(s.env().now())
    }

    fn took(&self, s: &Session) -> u64 {
        s.env().now().saturating_sub(self.0).max(0).unsigned_abs()
    }
}

impl Explain<'_> {
    /// The queries the rules make of the one inside a statement.
    fn rewritten(&self, s: &mut Session, query: Option<&Node>) -> SqlResult<Vec<Query>> {
        let Some(Node::Query(query)) = query else {
            return Err(SqlError::internal("a statement to explain has no query"));
        };
        let mut query = (**query).clone();
        let identify = s.slot::<Explaining>().identify;
        identify(s, &mut query, self.text)?;
        let rewrite = s.slot::<Pipeline>().rewrite;
        rewrite(s, query)
    }

    /// Does something that makes plans and counts what it took.
    fn planning<T>(
        &self,
        s: &mut Session,
        make: impl FnOnce(&mut Session) -> SqlResult<T>,
    ) -> SqlResult<(T, Planning)> {
        let memory = |s: &mut Session| -> SqlResult<MemoryUse> {
            let memory = s.slot::<Explaining>().memory;
            if self.o.memory { memory(s) } else { Ok(MemoryUse::default()) }
        };
        let (had, before) = (memory(s)?, *s.slot::<Usage>());
        let clock = Clock::start(s);
        let made = make(s)?;
        let time = clock.took(s);
        let has = memory(s)?;
        let memory = MemoryUse {
            used: has.used.saturating_sub(had.used),
            allocated: has.allocated.saturating_sub(had.allocated),
        };
        Ok((made, Planning { time, usage: s.slot::<Usage>().since(before), memory }))
    }

    /// `ExplainOneQuery`. `into` is the table of a `CREATE TABLE AS`.
    fn query(
        &mut self,
        s: &mut Session,
        query: Query,
        cursor: i32,
        into: Option<&IntoClause>,
        params: &Params,
    ) -> SqlResult<()> {
        if query.command_type == CmdType::CmdUtility {
            return self.utility(s, query.utility_stmt.as_ref(), into, params);
        }
        let plan = s.slot::<Pipeline>().plan;
        let (stmt, planning) =
            self.planning(s, |s| plan(s, query, cursor, Some(params.clone())))?;
        self.plan(s, &Rc::new(stmt), into, params, &planning)
    }

    fn says(&mut self, text: &str, group: &str) {
        if self.out.is_text() {
            self.out.push(&format!("{text}\n"));
        } else {
            self.out.dummy(group);
        }
    }

    /// `ExplainOneUtility`: the plan of the query inside a command that has one.
    fn utility(
        &mut self,
        s: &mut Session,
        stmt: Option<&Node>,
        into: Option<&IntoClause>,
        params: &Params,
    ) -> SqlResult<()> {
        match stmt {
            None => Ok(()),
            Some(Node::CreateTableAsStmt(stmt)) => self.create_table_as(s, stmt, params),
            Some(Node::DeclareCursorStmt(stmt)) => {
                let query = self.only_one(s, stmt.query.as_ref())?;
                self.query(s, query, stmt.options, None, params)
            }
            Some(Node::ExecuteStmt(stmt)) => self.execute(s, stmt, into, params),
            Some(Node::NotifyStmt(_)) => {
                self.says("NOTIFY", "Notify");
                Ok(())
            }
            Some(_) => {
                self.says("Utility statements have no plan structure", "Utility Statement");
                Ok(())
            }
        }
    }

    fn only_one(&self, s: &mut Session, query: Option<&Node>) -> SqlResult<Query> {
        let mut queries = self.rewritten(s, query)?;
        match (queries.pop(), queries.is_empty()) {
            (Some(query), true) => Ok(query),
            _ => Err(SqlError::internal("the query of a command is not one")),
        }
    }

    fn create_table_as(
        &mut self,
        s: &mut Session,
        stmt: &CreateTableAsStmt,
        params: &Params,
    ) -> SqlResult<()> {
        let exists = s.slot::<Explaining>().table_exists;
        if exists(s, stmt)? {
            match stmt.objtype {
                ObjectType::ObjectTable => self.out.dummy("CREATE TABLE AS"),
                ObjectType::ObjectMatview => self.out.dummy("CREATE MATERIALIZED VIEW"),
                other => {
                    let message = format!("unexpected object type: {}", other as i32);
                    return Err(SqlError::internal(message));
                }
            }
            return Ok(());
        }
        let query = self.only_one(s, stmt.query.as_ref())?;
        self.query(s, query, CURSOR_OPT_PARALLEL_OK, stmt.into.as_deref(), params)
    }

    /// `ExplainExecuteQuery`.
    fn execute(
        &mut self,
        s: &mut Session,
        stmt: &ExecuteStmt,
        into: Option<&IntoClause>,
        params: &Params,
    ) -> SqlResult<()> {
        let prepared = s.slot::<Explaining>().prepared;
        let ((plans, params), planning) =
            self.planning(s, |s| prepared(s, stmt, params, self.text))?;
        for (i, plan) in plans.iter().enumerate() {
            if i > 0 {
                self.out.separate();
            }
            if plan.command_type == CmdType::CmdUtility {
                self.utility(s, plan.utility_stmt.as_ref(), into, &params)?;
            } else {
                self.plan(s, plan, into, &params, &planning)?;
            }
        }
        Ok(())
    }

    /// Explains a plan, at a snapshot that sees what the queries before it did: `ExplainOnePlan`.
    fn plan(
        &mut self,
        s: &mut Session,
        stmt: &Rc<PlannedStmt>,
        into: Option<&IntoClause>,
        params: &Params,
        planning: &Planning,
    ) -> SqlResult<()> {
        let clock = Clock::start(s);
        let txn = s.txn();
        let snapshot = txn.active_snapshot(s)?;
        txn.push_snapshot(s, snapshot);
        let ran = self.run(s, stmt, into, params);
        txn.pop_snapshot(s);
        let (report, metrics) = ran?;
        if self.o.analyze {
            txn.command_counter_increment(s)?;
        }
        let took = clock.took(s);
        self.write(s, stmt, &report, planning, metrics.as_ref())?;
        if self.o.summary && self.o.analyze {
            self.out.float("Execution Time", Some("ms"), millis(took), 3);
        }
        self.out.close("Query", true);
        Ok(())
    }

    /// Runs a plan if it was asked for, or only makes it ready.
    fn run(
        &self,
        s: &mut Session,
        stmt: &Rc<PlannedStmt>,
        into: Option<&IntoClause>,
        params: &Params,
    ) -> SqlResult<(Report, Option<Metrics>)> {
        let skips = into.is_some_and(|into| into.skip_data);
        let purpose = match (self.o.generic, self.o.analyze && !skips) {
            (true, _) => Purpose::ShowGeneric,
            (false, false) => Purpose::Show,
            (false, true) => Purpose::Run,
        };
        let (on, time) = (self.o.analyze, self.o.analyze && self.o.timing);
        *s.slot::<Measure>() = Measure { on, time, usage: on && (self.o.buffers || self.o.wal) };
        *s.slot::<Purpose>() = purpose;
        let execute = s.slot::<Pipeline>().execute;
        let made = execute(s, stmt.clone(), params.clone());
        // Nothing that comes later is measured or only shown.
        *s.slot::<Measure>() = Measure::default();
        *s.slot::<Purpose>() = Purpose::default();
        let mut execution = made?;
        if !self.o.analyze {
            return Ok((execution.report(), None));
        }
        let mut serializer = Serializer::new(&self.o);
        if let Some(into) = into {
            let new_table = s.slot::<Explaining>().new_table;
            self.run_into(s, &mut *execution, &mut *new_table(into)?, skips)?;
        } else if self.o.serialize == Serialize::None {
            self.run_into(s, &mut *execution, &mut Nowhere, false)?;
        } else {
            self.run_into(s, &mut *execution, &mut serializer, false)?;
        }
        let serialized = self.o.serialize != Serialize::None;
        Ok((execution.report(), serialized.then_some(serializer.metrics)))
    }

    fn run_into(
        &self,
        s: &mut Session,
        execution: &mut dyn Execution,
        dest: &mut dyn Dest,
        skips: bool,
    ) -> SqlResult<()> {
        if skips {
            let desc = execution.desc();
            dest.start(s, &desc)?;
        } else {
            execution.run(s, true, 0, dest)?;
        }
        execution.finish(s)
    }

    /// Writes what is known of a plan, up to how long it took.
    fn write(
        &mut self,
        s: &mut Session,
        stmt: &PlannedStmt,
        report: &Report,
        planning: &Planning,
        serialized: Option<&Metrics>,
    ) -> SqlResult<()> {
        let timed_io = s.guc.on("track_io_timing", false);
        let o = self.o;
        self.out.open("Query", None, true);
        self.tree(s, stmt, report)?;
        self.settings(s)?;
        let regress = s.guc.get("compute_query_id") == Some("regress");
        if o.verbose && stmt.query_id != 0 && !regress {
            self.out.number("Query Identifier", None, stmt.query_id);
        }
        let out = &mut self.out;
        let reads = o.buffers && has_buffers(out, &planning.usage);
        if reads || o.memory {
            out.open("Planning", Some("Planning"), true);
            let deeper = usize::from(out.is_text());
            if out.is_text() {
                out.indent_text();
                out.push("Planning:\n");
            }
            out.indent += deeper;
            if o.buffers {
                buffers(out, &planning.usage, timed_io);
            }
            if o.memory {
                memory(out, planning.memory);
            }
            out.indent -= deeper;
            out.close("Planning", true);
        }
        if o.summary {
            out.float("Planning Time", Some("ms"), millis(planning.time), 3);
        }
        if o.analyze {
            triggers::print(s, out, &o, stmt, report)?;
        }
        if let Some(metrics) = serialized {
            serialize::print(&mut self.out, &o, metrics, timed_io);
        }
        Ok(())
    }

    /// The nodes: `ExplainPrintPlan`.
    fn tree(&mut self, s: &mut Session, stmt: &PlannedStmt, report: &Report) -> SqlResult<()> {
        let missing = || SqlError::internal("a statement to explain has no plan");
        let mut root = stmt.plan_tree.as_ref().ok_or_else(missing)?;
        let mut used = Bitmapset::new();
        mark_used(s, stmt, report, root, Ready::new(&self.o, stmt), &mut used)?;
        let open = s.slot::<Explaining>().texts;
        let texts = open(s, stmt, &used)?;
        // The table of the groups is not one that has columns of its own.
        let group =
            |e: &Node| matches!(e, Node::RangeTblEntry(e) if e.rtekind == RTEKind::RteGroup);
        let tables = stmt.rtable.len() - usize::from(stmt.rtable.iter().any(group));
        let mut hide_workers = false;
        if let Node::Gather(n) = root
            && n.invisible
        {
            root = n.plan.lefttree.as_ref().ok_or_else(missing)?;
            hide_workers = true;
        }
        let mut writer = Writer {
            o: self.o,
            out: &mut self.out,
            stmt,
            texts,
            report,
            many: tables > 1,
            printed: HashSet::default(),
            hide_workers,
            timed_io: s.guc.on("track_io_timing", false),
            workers: None,
        };
        writer.node(s, root, &[], (None, None))
    }

    /// `ExplainPrintSettings`.
    fn settings(&mut self, s: &mut Session) -> SqlResult<()> {
        if !self.o.settings {
            return Ok(());
        }
        let settings = s.slot::<Explaining>().settings;
        let settings = settings(s)?;
        if self.out.is_text() {
            let text = |(name, value): &(String, Option<String>)| match value {
                Some(value) => format!("{name} = '{value}'"),
                None => format!("{name} = NULL"),
            };
            let all: Vec<String> = settings.iter().map(text).collect();
            if !all.is_empty() {
                self.out.string("Settings", &all.join(", "));
            }
            return Ok(());
        }
        self.out.open("Settings", Some("Settings"), true);
        for (name, value) in &settings {
            self.out.string(name, value.as_deref().unwrap_or_default());
        }
        self.out.close("Settings", true);
        Ok(())
    }
}

/// The tables the plan names, by their number: `ExplainPreScanNode`. Those that it does not name leave their names to others.
fn mark_used(
    s: &Session,
    stmt: &PlannedStmt,
    report: &Report,
    node: &Node,
    ready: Ready<'_>,
    used: &mut Bitmapset,
) -> SqlResult<()> {
    s.check_stack()?;
    let plan = plan_of(node)?;
    let scanned = match node {
        Node::SeqScan(n) => Some(&n.scan),
        Node::RemoteScan(n) => Some(&n.scan),
        Node::SampleScan(n) => Some(&n.scan),
        Node::IndexScan(n) => Some(&n.scan),
        Node::IndexOnlyScan(n) => Some(&n.scan),
        Node::BitmapHeapScan(n) => Some(&n.scan),
        Node::TidScan(n) => Some(&n.scan),
        Node::TidRangeScan(n) => Some(&n.scan),
        Node::SubqueryScan(n) => Some(&n.scan),
        Node::FunctionScan(n) => Some(&n.scan),
        Node::TableFuncScan(n) => Some(&n.scan),
        Node::ValuesScan(n) => Some(&n.scan),
        Node::CteScan(n) => Some(&n.scan),
        Node::NamedTuplestoreScan(n) => Some(&n.scan),
        Node::WorkTableScan(n) => Some(&n.scan),
        _ => None,
    };
    let several = match node {
        Node::ForeignScan(n) => Some(&n.fs_base_relids),
        Node::CustomScan(n) => Some(&n.custom_relids),
        Node::Append(n) => Some(&n.apprelids),
        Node::MergeAppend(n) => Some(&n.apprelids),
        Node::ResultPlan(n) => Some(&n.relids),
        _ => None,
    };
    if let Some(scan) = scanned {
        used.insert(scan.scanrelid as usize);
    }
    if let Some(several) = several {
        *used = used.union(several);
    }
    if let Node::ModifyTable(n) = node {
        used.insert(n.nominal_relation as usize);
        if n.excl_rel_rti != 0 {
            used.insert(n.excl_rel_rti as usize);
        }
        // The columns of `RETURNING` are those of the first table.
        if let (false, Some(Node::IntItem(first))) =
            (plan.targetlist.is_empty(), n.result_relations.first())
        {
            used.insert(usize::try_from(*first).unwrap_or_default());
        }
    }
    let nothing = Default::default();
    let did = report.nodes.get(&plan.plan_node_id).unwrap_or(&nothing);
    for (_, child) in children(node, did) {
        mark_used(s, stmt, report, child, ready, used)?;
    }
    for sub in plan.init_plan.iter().chain(&subplans(node, ready)) {
        if let Node::SubPlan(sub) = sub {
            mark_used(s, stmt, report, planned(stmt, sub)?, ready, used)?;
        }
    }
    Ok(())
}
