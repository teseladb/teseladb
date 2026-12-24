//! Translated from `create_bitmap_scan_plan` and `create_bitmap_subplan` of optimizer/plan/createplan.c of the reference (see
//! NOTICE): the nodes of a scan by bitmaps.

use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_rel_nodes::{BitmapAnd, BitmapHeapScan, BitmapIndexScan, BitmapOr, Node, Plan, Scan};

use super::create_scan::{index_quals, not_implied};
use super::params::replace_params;
use crate::info::path::{IndexPath, Path, PathKind};
use crate::info::{EcId, PathId, Planner, RinfoId, RootId};
use crate::selfuncs::clamp_row_est;
use crate::util::make::{and_clause, or_clause};
use crate::util::predtest::implied_by;
use crate::util::restrict::extract_actual_clauses;

/// A condition of a bitmap, with the one of the query it is, if it is one.
type Qual = (Node, Option<RinfoId>);

/// The node of a bitmap and what it says of the rows.
struct Bitmap {
    node: Node,
    /// What is true of every row in it.
    quals: Vec<Qual>,
    /// What the indexes look at.
    index_quals: Vec<Node>,
    /// The classes some of the conditions are of.
    classes: Vec<EcId>,
}

/// `create_bitmap_scan_plan`.
pub(super) fn bitmap_plan(
    p: &mut Planner<'_>,
    root: RootId,
    mut scan: Scan,
    path: &Path,
    qual: PathId,
    quals: &[RinfoId],
) -> SqlResult<Node> {
    let mut bitmap = subplan(p, root, qual)?;
    if path.parallel_aware {
        mark_shared(&mut bitmap.node)?;
    }
    let left = quals.iter().copied().filter(|rinfo| {
        let r = &p.st[*rinfo];
        !r.pseudoconstant
            && !bitmap.index_quals.contains(&r.clause)
            && !r.parent_ec.is_some_and(|class| bitmap.classes.contains(&class))
    });
    let left = left.collect();
    let left = not_implied(p, left, &bitmap.index_quals)?;
    // What is looked at in every row does not have to be looked at again.
    let again = bitmap.quals.into_iter().filter(|(_, of)| !of.is_some_and(|r| left.contains(&r)));
    let mut original: Vec<Node> = again.map(|(node, _)| node).collect();
    let mut qual = extract_actual_clauses(p.st, &left, false);
    if path.param_info.is_some() {
        replace_params(p, root, &mut qual)?;
        replace_params(p, root, &mut original)?;
    }
    scan.plan.qual = qual;
    scan.plan.lefttree = Some(bitmap.node);
    Ok(BitmapHeapScan { scan, bitmapqualorig: original }.into())
}

/// The costs of the node of a bitmap.
fn bitmap_costs(p: &Planner<'_>, path: &Path, (startup, total): (f64, f64), part: f64) -> Plan {
    Plan {
        startup_cost: startup,
        total_cost: total,
        plan_rows: clamp_row_est(part * p.st[path.parent].tuples),
        parallel_safe: path.parallel_safe,
        ..Plan::default()
    }
}

/// `make_ands_explicit`; nothing without conditions.
fn all_of(mut quals: Vec<Qual>) -> Option<Qual> {
    if quals.len() <= 1 {
        return quals.pop();
    }
    let args = quals.into_iter().map(|(node, _)| node).collect();
    Some((and_clause(args), None))
}

/// The `OR` of what each arm says; nothing when some arm says nothing.
fn any_of(arms: Vec<Option<Qual>>) -> Vec<Qual> {
    let Some(arms) = arms.into_iter().collect::<Option<Vec<_>>>() else { return Vec::new() };
    if arms.len() <= 1 {
        return arms;
    }
    vec![(or_clause(arms.into_iter().map(|(node, _)| node).collect()), None)]
}

/// `list_concat_unique`.
fn add_new<T>(list: &mut Vec<T>, new: Vec<T>, same: impl Fn(&T, &T) -> bool) {
    for item in new {
        if !list.iter().any(|old| same(old, &item)) {
            list.push(item);
        }
    }
}

/// `create_bitmap_subplan`.
fn subplan(p: &mut Planner<'_>, root: RootId, id: PathId) -> SqlResult<Bitmap> {
    p.s.check_stack()?;
    let path = p.st[id].clone();
    let costs = (path.startup_cost, path.total_cost);
    match &path.kind {
        PathKind::BitmapAnd { quals: below, selectivity } => {
            let (mut nodes, mut quals) = (Vec::new(), Vec::new());
            let (mut index_quals, mut classes) = (Vec::new(), Vec::new());
            for id in below {
                let one = subplan(p, root, *id)?;
                nodes.push(one.node);
                add_new(&mut quals, one.quals, |a, b| a.0 == b.0);
                add_new(&mut index_quals, one.index_quals, |a, b| a == b);
                classes.extend(one.classes);
            }
            let plan = bitmap_costs(p, &path, costs, *selectivity);
            let node = BitmapAnd { plan, bitmapplans: nodes }.into();
            Ok(Bitmap { node, quals, index_quals, classes })
        }
        PathKind::BitmapOr { quals: below, selectivity } => {
            let (mut nodes, mut quals, mut index_quals) = (Vec::new(), Vec::new(), Vec::new());
            for id in below {
                let one = subplan(p, root, *id)?;
                nodes.push(one.node);
                quals.push(all_of(one.quals));
                index_quals.push(all_of(one.index_quals.into_iter().map(|q| (q, None)).collect()));
            }
            let node = if nodes.len() == 1 {
                nodes.remove(0)
            } else {
                let plan = bitmap_costs(p, &path, costs, *selectivity);
                BitmapOr { plan, isshared: false, bitmapplans: nodes }.into()
            };
            let index_quals = any_of(index_quals).into_iter().map(|(node, _)| node).collect();
            Ok(Bitmap { node, quals: any_of(quals), index_quals, classes: Vec::new() })
        }
        PathKind::Index(scan) => index_subplan(p, root, &path, scan),
        _ => Err(SqlError::internal("a path that gives no bitmap")),
    }
}

/// The part of `create_bitmap_subplan` for the bitmap of an index.
fn index_subplan(
    p: &mut Planner<'_>,
    root: RootId,
    path: &Path,
    scan: &IndexPath,
) -> SqlResult<Bitmap> {
    let (indexqual, indexqualorig, _) = index_quals(p, root, path, scan)?;
    let node = BitmapIndexScan {
        scan: Scan {
            plan: bitmap_costs(p, path, (0.0, scan.total_cost), scan.selectivity),
            scanrelid: p.st[path.parent].relid as u32,
        },
        indexid: scan.index.indexoid,
        isshared: false,
        indexqual,
        indexqualorig,
    };
    let (mut quals, mut index_quals) = (Vec::new(), Vec::new());
    let mut classes = Vec::new();
    for clause in &scan.clauses {
        let r = &p.st[clause.rinfo];
        quals.push((r.clause.clone(), Some(clause.rinfo)));
        classes.extend(r.parent_ec);
        index_quals.extend(clause.indexquals.iter().map(|q| p.st[*q].clause.clone()));
    }
    // The rows are looked at again with the predicate too, unless the conditions say it.
    for pred in &scan.index.indpred {
        let known: Vec<Node> = quals.iter().map(|(node, _)| node.clone()).collect();
        if !implied_by(p.s, std::slice::from_ref(pred), &known, false)? {
            quals.push((pred.clone(), None));
            index_quals.push(pred.clone());
        }
    }
    Ok(Bitmap { node: node.into(), quals, index_quals, classes })
}

/// `bitmap_subplan_mark_shared`: the workers put their rows in one bitmap.
fn mark_shared(node: &mut Node) -> SqlResult<()> {
    let first = match node {
        Node::BitmapAnd(n) => n.bitmapplans.first_mut(),
        Node::BitmapOr(n) => {
            n.isshared = true;
            n.bitmapplans.first_mut()
        }
        Node::BitmapIndexScan(n) => {
            n.isshared = true;
            None
        }
        _ => return Err(SqlError::internal("a node that gives no bitmap")),
    };
    first.map_or(Ok(()), mark_shared)
}
