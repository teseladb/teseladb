//! Translated from the estimates of the hash, GiST, SP-GiST and BRIN methods in utils/adt/selfuncs.c of the reference and of
//! those of hnsw.c and ivfflat.c of the extension `vector` (see NOTICE): what a scan of an index that is not a B-tree costs.

use teseladb_rel_core::ids::{pg_am, pg_statistic};
use teseladb_rel_core::index_method::{DistanceMethod, ExtensionMethod};
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult};

use super::clausesel::{Within, index_selectivity};
use super::cost::{IndexCost, cpu_index_tuple_cost, random_page_cost, seq_page_cost};
use super::gin_cost::gin_cost;
use super::index_cost::{Known, PAGE_CPU, Scanned, btree_cost, generic_cost, operands_cost};
use crate::info::rel::IndexOptInfo;
use crate::info::{Planner, RootId};
use crate::stats::slot::{SLOT_NUMBERS, stats_slot};
use crate::util::cost::cpu_operator_cost;

/// What a method says a scan costs: its `amcostestimate`. `None` is for a scan that would not give what is asked, or that
/// nobody would choose.
pub fn cost_estimate(
    p: &mut Planner<'_>,
    root: RootId,
    of: &Scanned<'_>,
) -> SqlResult<Option<IndexCost>> {
    match (&of.index.extension, of.index.relam) {
        (Some(ExtensionMethod::Distance(method)), _) => distance_cost(p, root, of, method),
        (Some(ExtensionMethod::Search(_)), _) => search_cost(p, root, of).map(Some),
        (None, pg_am::BTREE_AM_OID) => btree_cost(p, root, of).map(Some),
        (None, pg_am::HASH_AM_OID) => {
            let known = Known { non_leaf: 1.0, ..Known::default() };
            Ok(Some(generic_cost(p, root, of, known)?.cost))
        }
        (None, pg_am::GIST_AM_OID) => tree_cost(p, root, of, Known::default()).map(Some),
        (None, pg_am::SPGIST_AM_OID) => {
            tree_cost(p, root, of, Known { non_leaf: 1.0, ..Known::default() }).map(Some)
        }
        (None, pg_am::GIN_AM_OID) => gin_cost(p, root, of).map(Some),
        (None, pg_am::BRIN_AM_OID) => brin_cost(p, root, of).map(Some),
        (None, other) => {
            Err(SqlError::internal(format!("the access method {other} has no estimate of cost")))
        }
    }
}

/// `gistcostestimate` and `spgcostestimate`: the way down the tree, whose height is guessed.
fn tree_cost(
    p: &mut Planner<'_>,
    root: RootId,
    of: &Scanned<'_>,
    known: Known,
) -> SqlResult<IndexCost> {
    let generic = generic_cost(p, root, of, known)?;
    let (mut cost, scans) = (generic.cost, generic.scans);
    let height =
        if of.index.pages > 1.0 { (of.index.pages.ln() / 100f64.ln()).trunc() } else { 0.0 };
    let operator = cpu_operator_cost(p.s);
    if of.index.tuples > 1.0 {
        let descent = of.index.tuples.ln().ceil() * operator;
        cost.startup += descent;
        cost.total += scans * descent;
    }
    let descent = (height + 1.0) * PAGE_CPU * operator;
    cost.startup += descent;
    cost.total += scans * descent;
    Ok(cost)
}

/// `brincostestimate`.
fn brin_cost(p: &mut Planner<'_>, root: RootId, of: &Scanned<'_>) -> SqlResult<IndexCost> {
    /// `BRIN_DEFAULT_PAGES_PER_RANGE`.
    const PAGES_PER_RANGE: f64 = 128.0;
    /// `REVMAP_PAGE_MAXITEMS`: the ranges a page that says where they are has.
    const RANGES_PER_PAGE: f64 = 1360.0;
    let index = of.index;
    let quals = of.quals();
    let per_range = index.option("pages_per_range").unwrap_or(PAGES_PER_RANGE);
    let ranges = (p.st[of.rel].pages / per_range).ceil().max(1.0);
    // The first of those pages is not counted.
    let maps = ((ranges - 1.0) / RANGES_PER_PAGE).trunc();
    let relid = p.st[of.rel].relid;
    let table = p.st[root].rte(relid)?.relid;
    let mut correlation = 0f64;
    for clause in of.clauses {
        let column = index.indexkeys[clause.indexcol];
        let whose = match column {
            0 => (index.indexoid, clause.indexcol as i16 + 1),
            _ => (table, column),
        };
        correlation = correlation.max(correlation_of(p.s, whose)?);
    }
    let within = Within { var_relid: relid, ..Within::SCAN };
    // The predicate is not looked at.
    let part = index_selectivity(p, root, &[], &quals, within)?;
    let least = (ranges * part).ceil();
    let read = if correlation < 1.0e-10 { ranges } else { (least / correlation).min(ranges) };
    let operands = operands_cost(p, root, &quals)?;
    let startup = seq_page_cost(p.s) * maps * of.loop_count + operands;
    let pages = random_page_cost(p.s) * (index.pages - maps) * of.loop_count;
    let marks = 0.1 * cpu_operator_cost(p.s) * read * per_range;
    Ok(IndexCost {
        startup,
        total: startup + pages + marks,
        selectivity: (read / ranges).clamp(0.0, 1.0),
        correlation,
        pages: index.pages,
    })
}

/// How alike the order of a column and that of its table are, whichever way.
fn correlation_of(s: &mut Session, (relation, column): (Oid, i16)) -> SqlResult<f64> {
    let key = [relation.into(), column.into(), false.into()];
    let Some(row) = s.lookup(CacheId::Statrelattinh, &key)? else { return Ok(0.0) };
    let kind = pg_statistic::STATISTIC_KIND_CORRELATION;
    let slot = stats_slot(s, &row, kind, None, SLOT_NUMBERS)?;
    Ok(slot.and_then(|slot| slot.numbers.first().copied()).map_or(0.0, |n| f64::from(n).abs()))
}

/// What part of an index by distance is read before its first row.
fn part_before(s: &Session, method: &DistanceMethod, index: &IndexOptInfo) -> f64 {
    let option = |name: &str| {
        let known = method.options.iter().find(|o| o.name == name);
        index.option(name).or(known.map(|o| f64::from(o.default))).unwrap_or(1.0)
    };
    if let Some(groups) = method.groups {
        // Some of the groups.
        let lists = option(groups);
        let probes = match s.guc.int(&format!("{}.probes", method.name), -1) {
            -1 => lists.sqrt().round(),
            probes => probes as f64,
        };
        return (probes / lists).min(1.0);
    }
    if index.tuples <= 0.0 {
        return 1.0;
    }
    // Some rows in each level of the graph and those that are looked at in the last one, but for those already seen.
    const SEEN_AGAIN: f64 = 0.55;
    let links = option("m");
    let candidates = s.guc.int(&format!("{}.ef_search", method.name), 40) as f64;
    let levels = (index.tuples.ln() * (1.0 / links.ln())).trunc();
    let last = links * 2.0 * candidates;
    let new = SEEN_AGAIN * index.tuples.ln() / (links.ln() * (1.0 + candidates.ln()));
    ((levels * links + last * new) / index.tuples).min(1.0)
}

/// `hnswcostestimate` and `ivfflatcostestimate`: they only serve the first rows by distance.
fn distance_cost(
    p: &mut Planner<'_>,
    root: RootId,
    of: &Scanned<'_>,
    method: &DistanceMethod,
) -> SqlResult<Option<IndexCost>> {
    // The part of the pages of a group that are one after another.
    const TOGETHER: f64 = 0.5;
    // It may give fewer rows than there are.
    let wants_all = p.st[root].tuple_fraction <= 0.0 && p.s.guc.on("enable_seqscan", true);
    if of.orderbys.is_empty() || wants_all {
        return Ok(None);
    }
    let mut cost = generic_cost(p, root, of, Known::default())?.cost;
    let part = part_before(p.s, method, of.index);
    let (random, sequential) = (random_page_cost(p.s), seq_page_cost(p.s));
    let mut far = 1.0;
    if method.groups.is_some() {
        cost.total -= TOGETHER * cost.pages * (random - sequential);
        far = 1.0 - TOGETHER;
    }
    cost.startup += (cost.total - cost.startup) * part;
    let (before, pages) = (cost.pages * part, p.st[of.rel].pages);
    if before > pages && part < 0.5 {
        // The values kept outside the table are not counted when it is read whole.
        cost.startup -= far * before * (random - sequential);
        cost.startup -= (before - pages) * sequential;
    }
    Ok(Some(cost))
}

/// A search goes to the lists of its words, scores the rows they have and gives them in the order of their score.
fn search_cost(p: &mut Planner<'_>, root: RootId, of: &Scanned<'_>) -> SqlResult<IndexCost> {
    /// What it costs to open the lists, in operators.
    const OPENING: f64 = 100.0;
    let quals = of.quals();
    let within = Within { var_relid: p.st[of.rel].relid, ..Within::SCAN };
    let selectivity = index_selectivity(p, root, &of.index.indpred, &quals, within)?;
    let found = selectivity * of.index.tuples;
    let steps = OPENING + of.index.tuples.max(1.0).ln() + found;
    let startup = operands_cost(p, root, &quals)? + steps * cpu_operator_cost(p.s);
    let total = startup + found * cpu_index_tuple_cost(p.s);
    let pages = (selectivity * of.index.pages).ceil();
    Ok(IndexCost { startup, total, selectivity, correlation: 0.0, pages })
}
