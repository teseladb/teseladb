//! Translated from the part of optimizer/plan/setrefs.c of the reference (see NOTICE) for the scans whose columns are not those
//! of a table: a subquery, an index alone and a foreign scan.

use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_rel_nodes::{
    Bitmapset, ElidedNode, ForeignScan, INDEX_VAR, IndexOnlyScan, Node, Plan, SubqueryScan,
    SubqueryScanStatus,
};

use super::parts::take_place;
use super::{At, Nulling, Vars, fix_list, fix_scan, set_plan_references};
use crate::info::Planner;
use crate::info::target::entry;
use crate::plan::create::base;

/// `set_subqueryscan_references`: finishes the plan of a subquery. One whose rows come out as they are takes the place of the
/// node, and is given back.
pub(super) fn fix_subquery(
    p: &mut Planner<'_>,
    n: &mut SubqueryScan,
    at: At,
) -> SqlResult<Option<Node>> {
    let missing = || SqlError::internal("a subquery that is not planned");
    let rel = p.st[at.root].base_rel(n.scan.scanrelid as i32)?;
    let subroot = p.st[rel].subroot.ok_or_else(missing)?;
    let mut subplan = n.subplan.take().ok_or_else(missing)?;
    set_plan_references(p, subroot, &mut subplan)?;
    let is_trivial = is_trivial(n, base(&mut subplan)?);
    n.scan.scanrelid += at.offset as u32;
    if !is_trivial {
        n.scanstatus = SubqueryScanStatus::SubqueryScanNontrivial;
        n.subplan = Some(subplan);
        fix_scan(p, &mut n.scan.plan, at)?;
        return Ok(None);
    }
    let below = base(&mut subplan)?;
    take_place(&mut n.scan.plan, below)?;
    let gone = ElidedNode {
        plan_node_id: below.plan_node_id,
        relids: Bitmapset::singleton(n.scan.scanrelid as usize),
        child_append_relid_sets: Vec::new(),
    };
    p.st.glob.elided_nodes.push(gone.into());
    Ok(Some(subplan))
}

/// `trivial_subqueryscan`: whether the node only gives the rows of the subquery, as they are.
pub(in crate::plan) fn is_trivial(n: &SubqueryScan, below: &Plan) -> bool {
    match n.scanstatus {
        SubqueryScanStatus::SubqueryScanTrivial => return true,
        SubqueryScanStatus::SubqueryScanNontrivial => return false,
        SubqueryScanStatus::SubqueryScanUnknown => {}
    }
    let (ours, theirs) = (&n.scan.plan.targetlist, &below.targetlist);
    let columns = ours.iter().filter_map(entry).zip(theirs.iter().filter_map(entry));
    n.scan.plan.qual.is_empty()
        && ours.len() == theirs.len()
        && columns.enumerate().all(|(i, (our, their))| {
            our.resjunk == their.resjunk
                && match &our.expr {
                    Some(Node::Var(v)) => v.varattno as usize == i + 1,
                    Some(Node::Const(_)) => our.expr == their.expr,
                    _ => false,
                }
        })
}

/// `set_indexonlyscan_references`: the columns are those of the index.
pub(super) fn fix_index_only(p: &mut Planner<'_>, n: &mut IndexOnlyScan, at: At) -> SqlResult<()> {
    let given = |node: &&Node| entry(node).is_some_and(|e| !e.resjunk);
    let tlist: Vec<_> = n.indextlist.iter().filter(given).cloned().collect();
    let vars = Vars::Below { tlist: &tlist, varno: INDEX_VAR, nulling: Nulling::Equal };
    n.scan.scanrelid += at.offset as u32;
    let each = at.tlist(n.scan.plan.plan_rows);
    fix_list(p, &mut n.scan.plan.targetlist, each, vars)?;
    fix_list(p, &mut n.scan.plan.qual, at, vars)?;
    fix_list(p, &mut n.recheckqual, at, vars)?;
    fix_list(p, &mut n.indexqual, at.once(), Vars::Scan)?;
    fix_list(p, &mut n.indexorderby, at.once(), Vars::Scan)?;
    fix_list(p, &mut n.indextlist, each, Vars::Scan)
}

/// `set_foreignscan_references`.
pub(super) fn fix_foreign(p: &mut Planner<'_>, n: &mut ForeignScan, at: At) -> SqlResult<()> {
    let up = at.offset as u32;
    let is_table = n.scan.scanrelid > 0;
    if is_table {
        n.scan.scanrelid += up;
    }
    let each = at.tlist(n.scan.plan.plan_rows);
    let tlist = n.fdw_scan_tlist.clone();
    let vars = if tlist.is_empty() && is_table {
        Vars::Scan
    } else {
        Vars::Below { tlist: &tlist, varno: INDEX_VAR, nulling: Nulling::Equal }
    };
    fix_list(p, &mut n.scan.plan.targetlist, each, vars)?;
    for list in [&mut n.scan.plan.qual, &mut n.fdw_exprs, &mut n.fdw_recheck_quals] {
        fix_list(p, list, at, vars)?;
    }
    fix_list(p, &mut n.fdw_scan_tlist, each, Vars::Scan)?;
    for relids in [&mut n.fs_relids, &mut n.fs_base_relids] {
        *relids = relids.iter().map(|r| r + at.offset as usize).collect();
    }
    if n.result_relation > 0 {
        n.result_relation += up;
    }
    Ok(())
}
