//! Which parts of a plan work on columns instead of rows (034 FR-007). The executor says which ones can, by their operators and
//! the functions they call; here they are the ones that read enough rows for it to be worth it.

use teseladb_rel_core::columns::BATCH_ROWS;
use teseladb_rel_core::{HashMap, Oid, SqlResult};
use teseladb_rel_exec::{by_columns, vectorizes};
use teseladb_rel_nodes::{AggStrategy, Node};

use crate::info::{Planner, State};

/// The rows a part has to read. With fewer than one batch, nothing is gained for making the columns.
const ENOUGH_ROWS: f64 = BATCH_ROWS as f64;

/// A scan alone gives its rows back one by one, so that only what its conditions leave out is gained.
const FEW_LEFT: f64 = 0.1;

/// Puts by columns the parts of a finished plan for which it is worth it. `whole` says that all its rows are wanted: when
/// whoever reads it can stop before, only what has to read everything before its first row is worth it.
pub fn choose(p: &mut Planner<'_>, plan: &mut Node, whole: bool) -> SqlResult<()> {
    let rows = table_rows(p.st);
    walk(p, &rows, plan, Asked { whole, marked: false })
}

/// How many rows each table has, as they were estimated.
fn table_rows(st: &State) -> HashMap<Oid, f64> {
    let mut rows = HashMap::default();
    for root in st.roots() {
        for (rti, rel) in root.simple_rels.iter().enumerate() {
            let (Some(rel), Ok(rte)) = (rel, root.rte(rti as i32)) else { continue };
            if rte.relid.is_valid() {
                rows.insert(rte.relid, st[*rel].tuples);
            }
        }
    }
    rows
}

/// What is said of a node by who reads it.
#[derive(Clone, Copy)]
struct Asked {
    /// All its rows are read.
    whole: bool,
    /// It has to go back to a place that was marked, which only some nodes by rows do.
    marked: bool,
}

const WHOLE: Asked = Asked { whole: true, marked: false };
const SOME: Asked = Asked { whole: false, marked: false };

fn walk(
    p: &mut Planner<'_>,
    tables: &HashMap<Oid, f64>,
    node: &mut Node,
    asked: Asked,
) -> SqlResult<()> {
    p.s.check_stack()?;
    if !asked.marked && is_worth_it(p.st, tables, node, asked.whole) && vectorizes(p.s, node)? {
        let id = p.st.glob.last_plan_node_id;
        p.st.glob.last_plan_node_id += 1;
        let plan = std::mem::replace(node, Node::Null);
        *node = by_columns(plan, id)?;
        return Ok(());
    }
    let same = Asked { marked: false, ..asked };
    let (left, right) = match node {
        Node::Agg(n) if reads_first(n.aggstrategy) => (WHOLE, WHOLE),
        Node::Sort(_) | Node::Hash(_) => (WHOLE, WHOLE),
        Node::Limit(_) => (SOME, SOME),
        Node::NestLoop(_) | Node::LookupJoin(_) => (same, SOME),
        Node::MergeJoin(n) => (SOME, Asked { whole: false, marked: !n.skip_mark_restore }),
        _ => (same, same),
    };
    match node {
        // What its ranges are asked for is read in the plan below.
        Node::RemoteScan(_) => return Ok(()),
        Node::Append(n) => {
            n.appendplans.iter_mut().try_for_each(|plan| walk(p, tables, plan, same))?;
        }
        Node::MergeAppend(n) => {
            n.mergeplans.iter_mut().try_for_each(|plan| walk(p, tables, plan, same))?;
        }
        Node::SubqueryScan(n) => {
            n.subplan.iter_mut().try_for_each(|plan| walk(p, tables, plan, same))?;
        }
        _ => {}
    }
    let Some(plan) = node.plan_mut() else { return Ok(()) };
    if let Some(plan) = &mut plan.lefttree {
        walk(p, tables, plan, left)?;
    }
    plan.righttree.as_mut().map_or(Ok(()), |plan| walk(p, tables, plan, right))
}

/// Whether the groups are given after all the rows were read.
fn reads_first(strategy: AggStrategy) -> bool {
    matches!(strategy, AggStrategy::AggPlain | AggStrategy::AggHashed)
}

/// Whether a node, if it can, is better by columns.
fn is_worth_it(st: &State, tables: &HashMap<Oid, f64>, node: &Node, whole: bool) -> bool {
    let is_scan = match node {
        Node::Agg(n) if reads_first(n.aggstrategy) => false,
        Node::Sort(_) => false,
        Node::HashJoin(_) if whole => false,
        Node::SeqScan(_) | Node::Append(_) if whole => true,
        _ => return false,
    };
    let read = rows_read(st, tables, node);
    let given = node.plan().map_or(0.0, |plan| plan.plan_rows);
    read >= ENOUGH_ROWS && (!is_scan || given <= read * FEW_LEFT)
}

/// How many rows the scans of a plan read.
fn rows_read(st: &State, tables: &HashMap<Oid, f64>, node: &Node) -> f64 {
    let Some(plan) = node.plan() else { return 0.0 };
    if let Node::SeqScan(n) = node {
        let table = match st.glob.finalrtable.get(n.scan.scanrelid as usize - 1) {
            Some(Node::RangeTblEntry(rte)) => tables.get(&rte.relid).copied(),
            _ => None,
        };
        return table.unwrap_or(plan.plan_rows);
    }
    let below = match node {
        Node::Append(n) => &n.appendplans[..],
        _ => &[],
    };
    if below.is_empty() && plan.lefttree.is_none() {
        return plan.plan_rows;
    }
    let children = below.iter().chain(&plan.lefttree).chain(&plan.righttree);
    children.map(|node| rows_read(st, tables, node)).sum()
}
