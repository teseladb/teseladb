//! The plans that a file has, shown by `EXPLAIN` with the texts of this crate.

use std::rc::Rc;

use teseladb_rel_core::{Row, Session, SqlResult, TupleDesc};
use teseladb_rel_nodes::instrument::Report;
use teseladb_rel_nodes::pipeline::{Collect, Dest, Execution, Params, Pipeline};
use teseladb_rel_nodes::{
    CmdType, CustomScan, DefElem, ExplainStmt, Node, PlannedStmt, Query, Scan, from_text,
};
use teseladb_rel_plan::explain::explain;

use super::replay::{Replay, error_text, text};

/// The plan the planner gives next.
#[derive(Default)]
struct Given(PlannedStmt);

/// The execution of a plan that is only shown.
struct Idle;

impl Execution for Idle {
    fn desc(&self) -> Rc<TupleDesc> {
        Rc::default()
    }

    fn run(&mut self, _: &mut Session, _: bool, _: u64, _: &mut dyn Dest) -> SqlResult<u64> {
        Ok(0)
    }

    fn finish(&mut self, _: &mut Session) -> SqlResult<()> {
        Ok(())
    }

    fn report(&self) -> Report {
        Report::default()
    }
}

/// `EXPLAIN (VERBOSE, COSTS OFF)` of a plan.
fn shown(s: &mut Session, plan: PlannedStmt) -> SqlResult<String> {
    s.slot::<Given>().0 = plan;
    let pipeline = s.slot::<Pipeline>();
    pipeline.rewrite = |_, query| Ok(vec![query]);
    pipeline.plan = |s, _, _, _| Ok(std::mem::take(&mut s.slot::<Given>().0));
    pipeline.execute = |_, _, _| Ok(Box::new(Idle));
    let option = |name: &str, value: Option<&str>| {
        let arg = value.map(|value| Node::String(value.to_owned()));
        Node::from(DefElem { defname: Some(name.to_owned()), arg, ..DefElem::default() })
    };
    let query = Query { command_type: CmdType::CmdSelect, ..Query::default() };
    let options = vec![option("verbose", None), option("costs", Some("off"))];
    let stmt = ExplainStmt { query: Some(query.into()), options };
    let mut lines = Collect::default();
    explain(s, &stmt, "", &Params::from([]), &mut lines)?;
    let line = |row: &Row| match &row.0[0] {
        Some(line) => Ok(line.as_str()?.to_owned()),
        None => Ok(String::new()),
    };
    Ok(lines.rows.iter().map(line).collect::<SqlResult<Vec<_>>>()?.join("\n"))
}

/// What a line of the file has, with the plan also as a part by columns, which must give the same
/// expressions: which statement it is, what is shown now and what the reference shows.
pub fn plan(replay: &mut Replay, line: &str) -> (String, String, String) {
    let parts: Vec<&str> = line.split('\t').collect();
    let [_, _, place, _, plan, expected] = parts[..] else { panic!("not a plan: {line}") };
    let plan = from_text::<PlannedStmt>(&text(plan).unwrap_or_default()).expect("a plan");
    let mut found = shown(&mut replay.kit.session, plan).unwrap_or_else(error_text);
    if let Some((given, of_plan)) = by_columns(replay, line)
        && given != of_plan
    {
        found = format!("by columns {given} and not {of_plan}");
    }
    (place.to_owned(), found, text(expected).unwrap_or_default())
}

/// What a part by columns over the plan of a line gives, and what that plan gives: the same expressions.
fn by_columns(replay: &mut Replay, line: &str) -> Option<(String, String)> {
    let plan = line.split('\t').nth(4).and_then(text).expect("a plan");
    let mut plan = from_text::<PlannedStmt>(&plan).expect("a plan");
    let mut top = plan.plan_tree.take().filter(|top| !matches!(top, Node::ModifyTable(_)))?;
    let mut own = top.plan().expect("a plan").clone();
    (own.lefttree, own.righttree) = (None, None);
    own.qual.clear();
    top.plan_mut().expect("a plan").init_plan.clear();
    let scan = Scan { plan: own, scanrelid: 0 };
    let over = CustomScan { scan, custom_plans: vec![top], ..CustomScan::default() };
    plan.plan_tree = Some(over.into());
    let found = shown(&mut replay.kit.session, plan).unwrap_or_else(error_text);
    let mut given = found.lines().filter_map(|line| line.trim_start().strip_prefix("Output: "));
    let own = given.next().unwrap_or(&found).to_owned();
    let of_plan = found.lines().find_map(|line| line.strip_prefix("        Output: "));
    Some((own, of_plan?.to_owned()))
}
