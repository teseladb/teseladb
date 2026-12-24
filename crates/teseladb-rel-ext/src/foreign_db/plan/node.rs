//! The node of a scan of another server: `GetForeignPlan`.

use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_rel_nodes::{CmdType, ForeignScan, Join, JoinType, Node, Plan, ResultPlan, Scan};
use teseladb_rel_plan::foreign::ForeignPlanCall;
use teseladb_rel_plan::info::path::PathKind;
use teseladb_rel_plan::info::{Planner, RootId};
use teseladb_rel_plan::util::restrict::extract_actual_clauses;

use super::super::deparse::is_safe;
use super::super::deparse::{Select, select, tlist_to_deparse};
use super::super::info::{change, info};

/// What the scan finds in the plan: `FdwScanPrivateIndex`.
pub struct Private {
    /// The text of the statement.
    pub sql: String,
    /// The numbers of the columns that come.
    pub retrieved: Vec<i32>,
    /// How many rows come at a time.
    pub fetch_size: i32,
    /// The name of a join or of a step above, for `EXPLAIN`.
    pub name: Option<String>,
}

/// A list of numbers in a plan.
pub fn numbers(list: &[i32]) -> Node {
    Node::List(list.iter().copied().map(Node::Integer).collect())
}

/// The numbers of such a list.
pub fn read_numbers(node: &Node) -> Option<Vec<i32>> {
    let Node::List(list) = node else { return None };
    list.iter().map(|n| if let Node::Integer(n) = n { Some(*n) } else { None }).collect()
}

impl Private {
    /// As the plan has it.
    pub fn to_nodes(&self) -> Vec<Node> {
        let mut nodes = vec![
            Node::String(self.sql.clone()),
            numbers(&self.retrieved),
            Node::Integer(self.fetch_size),
        ];
        nodes.extend(self.name.clone().map(Node::String));
        nodes
    }

    /// Reads it from the plan.
    pub fn of(nodes: &[Node]) -> SqlResult<Private> {
        if let [Node::String(sql), retrieved, Node::Integer(fetch_size), name @ ..] = nodes
            && let Some(retrieved) = read_numbers(retrieved)
        {
            let name = match name {
                [Node::String(name)] => Some(name.clone()),
                _ => None,
            };
            return Ok(Private { sql: sql.clone(), retrieved, fetch_size: *fetch_size, name });
        }
        Err(SqlError::internal("the plan of a foreign scan is not of this wrapper"))
    }
}

/// The conditions of a scan of a table, there and here.
fn divide(p: &mut Planner<'_>, call: &ForeignPlanCall<'_>) -> SqlResult<(Vec<Node>, Vec<Node>)> {
    let kept = info(p, call.rel)?;
    let (mut there, mut here) = (Vec::new(), Vec::new());
    for rinfo in &call.clauses {
        if p.st[*rinfo].pseudoconstant {
            continue;
        }
        let clause = p.st[*rinfo].clause.clone();
        // One that is of neither joins the table to others.
        let goes = kept.remote_conds.contains(rinfo)
            || (!kept.local_conds.contains(rinfo) && is_safe(p, call.rel, &clause)?);
        if goes {
            there.push(clause);
        } else {
            here.push(clause);
        }
    }
    Ok((there, here))
}

/// The plan that looks at a row again, with the columns of the scan and without the conditions this one looks at.
fn again(mut plan: Node, conditions: &[Node], tlist: Vec<Node>) -> SqlResult<Node> {
    let take = |from: &mut Vec<Node>| {
        for condition in conditions {
            if let Some(at) = from.iter().position(|q| q == condition) {
                from.remove(at);
            }
        }
    };
    let of_join = |join: &mut Join| {
        if join.jointype == JoinType::JoinInner {
            take(&mut join.joinqual);
        }
    };
    let gives_others = match &mut plan {
        Node::NestLoop(n) => {
            of_join(&mut n.join);
            true
        }
        Node::MergeJoin(n) => {
            of_join(&mut n.join);
            true
        }
        Node::HashJoin(n) => {
            of_join(&mut n.join);
            true
        }
        Node::ResultPlan(_) => true,
        _ => false,
    };
    let base = plan.plan_mut().ok_or_else(|| SqlError::internal("a plan without its base"))?;
    take(&mut base.qual);
    if gives_others {
        base.targetlist = tlist;
        return Ok(plan);
    }
    if base.targetlist.len() == tlist.len() && base.targetlist == tlist {
        return Ok(plan);
    }
    let over = Plan {
        disabled_nodes: base.disabled_nodes,
        startup_cost: base.startup_cost,
        total_cost: base.total_cost,
        plan_rows: base.plan_rows,
        plan_width: base.plan_width,
        parallel_safe: base.parallel_safe,
        targetlist: tlist,
        lefttree: Some(plan),
        ..Plan::default()
    };
    Ok(ResultPlan { plan: over, ..ResultPlan::default() }.into())
}

/// `GetForeignPlan`
pub fn plan(
    p: &mut Planner<'_>,
    root: RootId,
    call: ForeignPlanCall<'_>,
) -> SqlResult<ForeignScan> {
    let rel = call.rel;
    let kept = info(p, rel)?;
    let (has_final_sort, has_limit) = match &call.path.kind {
        PathKind::Foreign(of) => match of.private.as_slice() {
            [Node::Boolean(sort), Node::Boolean(limit)] => (*sort, *limit),
            _ => (false, false),
        },
        _ => (false, false),
    };
    let mut scan = Scan::default();
    let mut node = ForeignScan { operation: CmdType::CmdSelect, ..ForeignScan::default() };
    let (there, here, tlist);
    if p.st[rel].is_simple() {
        scan.scanrelid = p.st[rel].relid as u32;
        (there, here) = divide(p, &call)?;
        // All that is looked at there has to be so again here when the row changed.
        node.fdw_recheck_quals = there.clone();
        tlist = Vec::new();
        scan.plan.lefttree = call.outer;
    } else {
        there = extract_actual_clauses(p.st, &kept.remote_conds, false);
        here = extract_actual_clauses(p.st, &kept.local_conds, false);
        tlist = tlist_to_deparse(p, rel)?;
        scan.plan.lefttree = match call.outer {
            Some(outer) => Some(again(outer, &here, tlist.clone())?),
            None => None,
        };
    }
    let what = Select {
        tlist: tlist.clone(),
        conditions: there.clone(),
        pathkeys: call.path.pathkeys.clone(),
        has_final_sort,
        has_limit,
    };
    let made = select(p, root, rel, &what, true)?;
    // The plan of a change that is made there needs them.
    change(p, rel, |info| info.final_remote_exprs = there)?;
    let private = Private {
        sql: made.sql,
        retrieved: made.retrieved,
        fetch_size: kept.fetch_size,
        name: (!p.st[rel].is_simple()).then(|| kept.name.clone()),
    };
    (scan.plan.targetlist, scan.plan.qual) = (call.tlist, here);
    node.scan = scan;
    node.fdw_exprs = made.params;
    node.fdw_private = private.to_nodes();
    node.fdw_scan_tlist = tlist;
    Ok(node)
}
