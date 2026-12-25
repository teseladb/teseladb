//! The tables whose ranges do a part of the work (034 FR-006): they look at the conditions they know, so that the rows that do not
//! meet them do not come through the network, or they group their rows and only the groups come.

use teseladb_rel_core::ids::pg_class;
use teseladb_rel_core::{Oid, SqlError, SqlResult};
use teseladb_rel_exec::{adds_up, sends};
use teseladb_rel_nodes::{AggSplit, AggStrategy, Node, Plan, RTEKind, RemoteScan, Scan};

use crate::info::path::{Path, PathKind, PlainScan};
use crate::info::rel::RelKind;
use crate::info::{PathId, Planner, RelId, RinfoId, RootId};
use crate::path::clausesel::{Within, clauselist_selectivity};
use crate::path::cost::cost_scan;
use crate::path::group::{Grouping, aggregate_part};
use crate::path::keys::group_clause;
use crate::path::make::{offer, path};
use crate::plan::create::{plan_of, recurse, targetlist};
use crate::plan::grouping::{group_count, is_hashable};
use crate::prep::agg::AggCosts;
use crate::util::catalog;

/// Whether the rows of a relation are in ranges of other nodes too.
fn has_ranges(p: &mut Planner<'_>, root: RootId, rel: RelId) -> SqlResult<bool> {
    let r = &p.st[rel];
    if !p.st.glob.network.is_there() || r.rtekind != RTEKind::RteRelation || r.wrapper.is_some() {
        return Ok(false);
    }
    let rte = p.st[root].rte(r.relid)?;
    let is_table = matches!(rte.relkind, pg_class::RELKIND_RELATION | pg_class::RELKIND_MATVIEW);
    if !is_table || rte.inh || rte.tablesample.is_some() {
        return Ok(false);
    }
    let table = rte.relid;
    Ok(catalog::rel_persistence(p.s, table)? != pg_class::RELPERSISTENCE_TEMP)
}

/// The conditions of a table that its ranges can look at.
pub fn sent(p: &mut Planner<'_>, table: i32, quals: &[RinfoId]) -> SqlResult<Vec<RinfoId>> {
    let mut found = Vec::new();
    for qual in quals {
        let r = &p.st[*qual];
        if !r.pseudoconstant && sends(p.s, table as u32, &r.clause)? {
            found.push(*qual);
        }
    }
    Ok(found)
}

/// Offers the scan whose ranges look at some of the conditions. Gives the part of the rows they send.
pub fn offer_table(p: &mut Planner<'_>, root: RootId, rel: RelId) -> SqlResult<Option<f64>> {
    if !p.st[rel].lateral_relids.is_empty() || !has_ranges(p, root, rel)? {
        return Ok(None);
    }
    let (table, quals) = (p.st[rel].relid, p.st[rel].baserestrictinfo.clone());
    let sent = sent(p, table, &quals)?;
    if sent.is_empty() {
        return Ok(None);
    }
    let part = clauselist_selectivity(p, root, &sent, Within::SCAN)?;
    let target = p.st[rel].reltarget.clone();
    let mut new = path(p, rel, target, PathKind::Scan(PlainScan::Remote));
    cost_scan(p, root, &mut new, part)?;
    offer(p.st, new);
    Ok(Some(part))
}

/// Whether the rows to group are those of one table, and its ranges can look at all of its conditions.
pub fn is_grouped_table(p: &mut Planner<'_>, root: RootId, input: RelId) -> SqlResult<bool> {
    if p.st[input].kind != RelKind::Base || !has_ranges(p, root, input)? {
        return Ok(false);
    }
    let (table, quals) = (p.st[input].relid, p.st[input].baserestrictinfo.clone());
    Ok(sent(p, table, &quals)?.len() == quals.len())
}

/// Offers the first phase of the groups of a table done by its ranges, among the paths of `partial`.
pub fn offer_groups(
    p: &mut Planner<'_>,
    root: RootId,
    (table, partial): (RelId, RelId),
    costs: &AggCosts,
) -> SqlResult<()> {
    let clause = p.st[root].processed_group_clause.clone();
    let target = p.st[partial].reltarget.clone();
    let mut groups: Vec<(Node, Oid)> = Vec::with_capacity(clause.len());
    for (i, expr) in target.exprs.iter().enumerate() {
        let reference = target.sortgroupref(i);
        let mut of = clause.iter().filter_map(|c| group_clause(c).ok());
        if reference != 0
            && let Some(c) = of.find(|c| c.tle_sort_group_ref == reference)
        {
            groups.push((expr.clone(), c.eqop));
        }
    }
    let relid = p.st[table].relid as u32;
    if !is_hashable(&clause)? || !adds_up(p.s, relid, &groups, &target.exprs)? {
        return Ok(());
    }
    // What comes through the network are the groups of each node.
    let cheapest = p.st[table].cheapest_total_path;
    let cheapest = cheapest.ok_or_else(|| SqlError::internal("a relation without a path"))?;
    let read = p.st[cheapest].target.clone();
    let mut scan = path(p, table, read, PathKind::Scan(PlainScan::Seq));
    cost_scan(p, root, &mut scan, 0.0)?;
    let rows = scan.rows;
    let scan = p.st.add_path_node(scan);
    let nodes = p.st.glob.network.nodes();
    let tlist = p.st[root].processed_tlist.clone();
    let groups = (group_count(p, root, rows, &tlist)? * nodes).min(rows.max(1.0));
    let strategy = if clause.is_empty() { AggStrategy::AggPlain } else { AggStrategy::AggHashed };
    let grouping = Grouping { strategy, clause, qual: Vec::new(), groups };
    let split = AggSplit::AggsplitInitialSerial;
    let below = aggregate_part(p, root, (partial, scan), target, (grouping, split), costs)?;
    let network = p.st.glob.network;
    let added = network.rows(below.rows, below.target.width);
    let new = Path {
        total_cost: below.total_cost + added,
        parallel_safe: false,
        param_info: None,
        ..below.clone()
    };
    let subpath = p.st.add_path_node(below);
    offer(p.st, Path { kind: PathKind::RemoteGroups { subpath, table }, ..new });
    Ok(())
}

/// The plan of the groups. The one below is what is done when the ranges cannot, and says what they are asked for.
pub fn groups_plan(
    p: &mut Planner<'_>,
    root: RootId,
    path: &Path,
    (subpath, table): (PathId, RelId),
) -> SqlResult<Node> {
    let below = recurse(p, root, subpath, 0)?;
    let plan = plan_of(path, targetlist(&below));
    let scan =
        Scan { plan: Plan { lefttree: Some(below), ..plan }, scanrelid: p.st[table].relid as u32 };
    Ok(RemoteScan { scan, remotequal: Vec::new() }.into())
}
