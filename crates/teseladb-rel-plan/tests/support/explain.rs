//! `EXPLAIN` of the plans of the reference server, compared with what it writes.

use std::rc::Rc;

use teseladb_names::rel::EXPLAIN_NAMESPACE;
use teseladb_rel_core::{Row, Session, SqlResult, TupleDesc};
use teseladb_rel_nodes::explain::Explaining;
use teseladb_rel_nodes::instrument::Report;
use teseladb_rel_nodes::pipeline::{Collect, Dest, Execution, Params, Pipeline};
use teseladb_rel_nodes::{CmdType, DefElem, ExplainStmt, Node, PlannedStmt, Query, from_text};
use teseladb_rel_plan::explain::explain;

use super::{TABLES, kit, on_a_thread};

/// The plan and what it did, for the stages of the session.
#[derive(Default)]
struct Given {
    stmt: PlannedStmt,
    report: Report,
    rows: Vec<Row>,
    desc: Rc<TupleDesc>,
}

struct Ran {
    report: Report,
    rows: Vec<Row>,
    desc: Rc<TupleDesc>,
}

impl Execution for Ran {
    fn desc(&self) -> Rc<TupleDesc> {
        self.desc.clone()
    }

    fn run(&mut self, s: &mut Session, _: bool, _: u64, dest: &mut dyn Dest) -> SqlResult<u64> {
        dest.start(s, &self.desc)?;
        for row in &self.rows {
            dest.row(s, row)?;
        }
        Ok(self.rows.len() as u64)
    }

    fn finish(&mut self, _: &mut Session) -> SqlResult<()> {
        Ok(())
    }

    fn report(&self) -> Report {
        self.report.clone()
    }
}

/// The options of a statement that has them between parentheses.
pub fn options(statement: &str) -> Vec<Node> {
    let Some(list) = statement.strip_prefix("explain (") else { return Vec::new() };
    let list = list.split_once(')').expect("the end of the options").0;
    let option = |text: &str| {
        let (name, value) = text.split_once(' ').unwrap_or((text, ""));
        let arg = (!value.is_empty()).then(|| Node::String(value.to_owned()));
        DefElem { defname: Some(name.to_owned()), arg, ..DefElem::default() }.into()
    };
    list.split(", ").map(option).collect()
}

/// What `EXPLAIN` gives of a plan that did that.
pub fn explained(
    s: &mut Session,
    statement: &str,
    (stmt, report): (PlannedStmt, Report),
    rows: (Rc<TupleDesc>, Vec<Row>),
) -> SqlResult<String> {
    *s.slot::<Given>() = Given { stmt, report, rows: rows.1, desc: rows.0 };
    let pipeline = s.slot::<Pipeline>();
    pipeline.rewrite = |_, query| Ok(vec![query]);
    pipeline.plan = |s, _, _, _| Ok(std::mem::take(&mut s.slot::<Given>().stmt));
    pipeline.execute = |s, _, _| {
        let Given { report, rows, desc, .. } = std::mem::take(s.slot::<Given>());
        Ok(Box::new(Ran { report, rows, desc }))
    };
    let asked = s.slot::<Explaining>();
    asked.identify = |_, _, _| Ok(());
    let query = Query { command_type: CmdType::CmdSelect, ..Query::default() };
    let stmt = ExplainStmt { query: Some(query.into()), options: options(statement) };
    let mut lines = Collect::default();
    explain(s, &stmt, statement, &Params::from([]), &mut lines)?;
    written(&lines)
}

/// The rows as a client shows them.
pub fn written(lines: &Collect) -> SqlResult<String> {
    let text = |row: &Row| Ok(row.0[0].as_ref().expect("a text").as_str()?.to_owned());
    Ok(lines.rows.iter().map(text).collect::<SqlResult<Vec<_>>>()?.join("\n"))
}

/// An execution that gives no rows.
pub fn ran(report: Report) -> Box<dyn Execution> {
    Box::new(Ran { report, rows: Vec::new(), desc: Rc::default() })
}

/// Checks the text of every plan of a file.
pub fn check_explained(cases: &'static str) {
    on_a_thread(move || {
        let mut kit = kit(TABLES);
        let mut wrong = Vec::new();
        for case in cases.trim_end().split("\n%%\n") {
            let parts: Vec<&str> = case.split("\n--\n").collect();
            let (statement, plan, shown) =
                (parts[0], parts[parts.len() - 2], parts[parts.len() - 1]);
            let stmt = from_text::<PlannedStmt>(plan).expect("a plan");
            let given = (stmt, Report::default());
            let made = explained(&mut kit.session, statement, given, Default::default());
            let made = made.unwrap_or_else(|error| error.message);
            let shown = &shown.replace("xmlns=\"@\"", &format!("xmlns=\"{EXPLAIN_NAMESPACE}\""));
            if *shown != made {
                wrong.push(format!("{statement}\nwanted\n{shown}\nmade\n{made}"));
            }
        }
        assert!(wrong.is_empty(), "{}\n{}", wrong.len(), wrong.join("\n\n"));
    });
}
