//! Translated from optimizer/path/costsize.c of the reference (see NOTICE): what a path costs. Here are the scans and the
//! sort.

use teseladb_rel_core::ids::{pg_database, pg_tablespace};
use teseladb_rel_core::{CacheId, Oid, Session, SqlResult};
use teseladb_rel_nodes::Node;

use super::clausesel::{Within, clauselist_selectivity};
use crate::distributed::workers::{compute_parallel_worker, max_workers, share};
use crate::info::clause::PathKey;
use crate::info::path::{Path, PathKind};
use crate::info::{PathId, Planner, RelId, RinfoId, RootId, Seen, State};
use crate::selfuncs::clamp_row_est;
use crate::selfuncs::groups::estimate_num_groups;
use crate::selfuncs::variable::DEFAULT_NUM_DISTINCT;
use crate::util::cost::{QualCost, cost_qual_eval, cpu_operator_cost, estimate_array_length};
use crate::util::plancat::read_options;
use crate::util::restrict::rinfos_cost;
use crate::util::var::pull_varnos;
use crate::util::width::ROW_HEADER;

/// The bytes of a page.
pub const BLCKSZ: f64 = 8192.0;

/// Which kinds of paths are wanted: the `PGS_*` bits of nodes/pathnodes.h.
#[allow(missing_docs)]
pub mod pgs {
    pub const SEQSCAN: u64 = 1 << 0;
    pub const INDEXSCAN: u64 = 1 << 1;
    pub const INDEXONLYSCAN: u64 = 1 << 2;
    pub const BITMAPSCAN: u64 = 1 << 3;
    pub const TIDSCAN: u64 = 1 << 4;
    pub const FOREIGNJOIN: u64 = 1 << 5;
    pub const MERGEJOIN_PLAIN: u64 = 1 << 6;
    pub const MERGEJOIN_MATERIALIZE: u64 = 1 << 7;
    pub const NESTLOOP_PLAIN: u64 = 1 << 8;
    pub const NESTLOOP_MATERIALIZE: u64 = 1 << 9;
    pub const NESTLOOP_MEMOIZE: u64 = 1 << 10;
    pub const HASHJOIN: u64 = 1 << 11;
    pub const APPEND: u64 = 1 << 12;
    pub const MERGE_APPEND: u64 = 1 << 13;
    pub const GATHER: u64 = 1 << 14;
    pub const GATHER_MERGE: u64 = 1 << 15;
    pub const CONSIDER_INDEXONLY: u64 = 1 << 16;
    pub const CONSIDER_PARTITIONWISE: u64 = 1 << 17;
    pub const CONSIDER_NONPARTIAL: u64 = 1 << 18;
}

/// `seq_page_cost`.
pub fn seq_page_cost(s: &Session) -> f64 {
    s.guc.real("seq_page_cost", 1.0)
}

/// `random_page_cost`.
pub fn random_page_cost(s: &Session) -> f64 {
    s.guc.real("random_page_cost", 4.0)
}

/// `get_tablespace_page_costs`: what reading a page of a tablespace costs in any place and after the one before it. 0 is the
/// tablespace of the database.
pub fn page_costs(p: &mut Planner<'_>, tablespace: Oid) -> SqlResult<(f64, f64)> {
    if let Some(known) = p.st.glob.page_costs.get(&tablespace) {
        return Ok(*known);
    }
    let mut of = tablespace;
    if !of.is_valid() {
        let database = p.s.database;
        if let Some(row) = p.s.lookup(CacheId::Databaseoid, &[database.into()])? {
            of = row.oid(pg_database::DATTABLESPACE)?;
        }
    }
    let row = p.s.lookup(CacheId::Tablespaceoid, &[of.into()])?;
    let options = match row.as_ref().and_then(|row| row.get(pg_tablespace::SPCOPTIONS)) {
        Some(given) => read_options(given)?,
        None => Vec::new(),
    };
    let option = |name: &str| {
        let (_, value) = options.iter().find(|(given, _)| given == name)?;
        value.parse::<f64>().ok().filter(|cost| *cost >= 0.0)
    };
    let random = option("random_page_cost").unwrap_or_else(|| random_page_cost(p.s));
    let sequential = option("seq_page_cost").unwrap_or_else(|| seq_page_cost(p.s));
    p.st.glob.page_costs.insert(tablespace, (random, sequential));
    Ok((random, sequential))
}

/// The logarithm in base 2 as the reference works it out, so that two costs that are the same there are the same here.
pub fn log2(n: f64) -> f64 {
    /// 0.693147180559945, not the nearest number to the logarithm of 2.
    const LN_2: f64 = 693_147_180_559_945.0 / 1.0e15;
    n.ln() / LN_2
}

/// `cpu_tuple_cost`.
pub fn cpu_tuple_cost(s: &Session) -> f64 {
    s.guc.real("cpu_tuple_cost", 0.01)
}

/// `cpu_index_tuple_cost`.
pub fn cpu_index_tuple_cost(s: &Session) -> f64 {
    s.guc.real("cpu_index_tuple_cost", 0.005)
}

/// `work_mem` in bytes.
pub fn work_mem(s: &Session) -> f64 {
    s.guc.int("work_mem", 4096) as f64 * 1024.0
}

/// 1 when some of the bits are not wanted, which is what `disabled_nodes` counts.
pub(crate) fn disabled(st: &State, rel: RelId, mask: u64) -> i32 {
    i32::from(st[rel].pgs_mask & mask != mask)
}

/// The same of a path, which may not be wanted because no other session does a part of it.
fn not_wanted(st: &State, path: &Path, mask: u64) -> i32 {
    let alone = if path.parallel_workers == 0 { pgs::CONSIDER_NONPARTIAL } else { 0 };
    disabled(st, path.parent, mask | alone)
}

fn param_clauses(path: &Path) -> &[RinfoId] {
    path.param_info.as_ref().map_or(&[], |p| &p.clauses)
}

/// The rows a scan of a relation gives.
pub(super) fn scan_rows(st: &State, path: &Path) -> f64 {
    path.param_info.as_ref().map_or(st[path.parent].rows, |p| p.rows)
}

/// `get_restriction_qual_cost`.
pub(super) fn restriction_cost(
    p: &mut Planner<'_>,
    root: RootId,
    path: &Path,
) -> SqlResult<QualCost> {
    let mut cost = rinfos_cost(p, root, param_clauses(path))?;
    let base = p.st[path.parent].baserestrictcost;
    cost.startup += base.startup;
    cost.per_tuple += base.per_tuple;
    Ok(cost)
}

/// About how many ranges have some part of the rows of a table, or of the entries of an index of it.
fn touched(st: &State, rel: RelId, part: f64) -> f64 {
    (st[rel].ranges * part).ceil().max(1.0)
}

/// `cost_seqscan`.
pub fn cost_seqscan(p: &mut Planner<'_>, root: RootId, path: &mut Path) -> SqlResult<()> {
    cost_scan(p, root, path, 1.0)
}

/// The cost of reading a whole table when only a part of it comes through the network.
pub fn cost_scan(
    p: &mut Planner<'_>,
    root: RootId,
    path: &mut Path,
    brought: f64,
) -> SqlResult<()> {
    let (pages, tuples) = (p.st[path.parent].pages, p.st[path.parent].tuples);
    path.rows = scan_rows(p.st, path);
    let qual = restriction_cost(p, root, path)?;
    let target = path.target.cost;
    let startup = qual.startup + target.startup;
    let (_, sequential) = page_costs(p, p.st[path.parent].reltablespace)?;
    let mut cpu = (cpu_tuple_cost(p.s) + qual.per_tuple) * tuples + target.per_tuple * path.rows;
    // Every range is asked, whatever it sends.
    let network = p.st.glob.network;
    cpu += network.trip() * p.st[path.parent].ranges + network.pages(pages * brought);
    share(p.s, path, &mut cpu);
    path.disabled_nodes = not_wanted(p.st, path, pgs::SEQSCAN);
    path.startup_cost = startup;
    path.total_cost = startup + cpu + sequential * pages;
    Ok(())
}

/// `cost_tidrangescan`: the first page is read as any other, and the next ones in order.
pub fn cost_tidrangescan(
    p: &mut Planner<'_>,
    root: RootId,
    path: &mut Path,
    quals: &[RinfoId],
) -> SqlResult<()> {
    let rel = path.parent;
    path.rows = scan_rows(p.st, path);
    let within = Within { var_relid: p.st[rel].relid, ..Within::SCAN };
    let part = clauselist_selectivity(p, root, quals, within)?;
    let pages = (part * p.st[rel].pages).ceil().max(1.0);
    let tuples = part * p.st[rel].tuples;
    let own = rinfos_cost(p, root, quals)?;
    let (random, sequential) = page_costs(p, p.st[rel].reltablespace)?;
    let disk = random + sequential * (pages - 1.0);
    let qual = restriction_cost(p, root, path)?;
    let target = path.target.cost;
    let mut cpu = (cpu_tuple_cost(p.s) + qual.per_tuple - own.per_tuple) * tuples;
    cpu += target.per_tuple * path.rows;
    share(p.s, path, &mut cpu);
    path.disabled_nodes = not_wanted(p.st, path, pgs::TIDSCAN);
    path.startup_cost = qual.startup + own.per_tuple + target.startup;
    path.total_cost = path.startup_cost + cpu + disk;
    Ok(())
}

/// `cost_valuesscan`.
pub fn cost_valuesscan(p: &mut Planner<'_>, root: RootId, path: &mut Path) -> SqlResult<()> {
    let tuples = p.st[path.parent].tuples;
    path.rows = scan_rows(p.st, path);
    let qual = restriction_cost(p, root, path)?;
    let target = path.target.cost;
    // Working out a list of values is charged as an operator.
    let cpu = cpu_operator_cost(p.s) + (cpu_tuple_cost(p.s) + qual.per_tuple);
    path.disabled_nodes = disabled(p.st, path.parent, pgs::CONSIDER_NONPARTIAL);
    path.startup_cost = qual.startup + target.startup;
    path.total_cost = path.startup_cost + cpu * tuples + target.per_tuple * path.rows;
    Ok(())
}

/// `cost_namedtuplestorescan`.
pub fn cost_named_rows(p: &mut Planner<'_>, root: RootId, path: &mut Path) -> SqlResult<()> {
    let tuples = p.st[path.parent].tuples;
    path.rows = scan_rows(p.st, path);
    let qual = restriction_cost(p, root, path)?;
    let tuple = cpu_tuple_cost(p.s);
    path.disabled_nodes = disabled(p.st, path.parent, pgs::CONSIDER_NONPARTIAL);
    path.startup_cost = qual.startup;
    path.total_cost = qual.startup + (tuple + (tuple + qual.per_tuple)) * tuples;
    Ok(())
}

/// `cost_resultscan`: a row without columns.
pub fn cost_resultscan(p: &mut Planner<'_>, root: RootId, path: &mut Path) -> SqlResult<()> {
    let tuples = p.st[path.parent].tuples;
    path.rows = scan_rows(p.st, path);
    let qual = restriction_cost(p, root, path)?;
    path.disabled_nodes = disabled(p.st, path.parent, pgs::CONSIDER_NONPARTIAL);
    path.startup_cost = qual.startup;
    path.total_cost = qual.startup + (cpu_tuple_cost(p.s) + qual.per_tuple) * tuples;
    Ok(())
}

/// `cost_subqueryscan`. `is_trivial` says that the columns are those of the subquery, as they are.
pub fn cost_subqueryscan(
    p: &mut Planner<'_>,
    root: RootId,
    path: &mut Path,
    subpath: PathId,
    is_trivial: bool,
) -> SqlResult<()> {
    let mut quals = param_clauses(path).to_vec();
    quals.extend(&p.st[path.parent].baserestrictinfo);
    let (startup, total, rows, disabled_below) = {
        let sub = &p.st[subpath];
        (sub.startup_cost, sub.total_cost, sub.rows, sub.disabled_nodes)
    };
    let part = clauselist_selectivity(p, root, &quals, Within::SCAN)?;
    path.rows = clamp_row_est(rows * part);
    path.disabled_nodes = disabled_below + disabled(p.st, path.parent, pgs::CONSIDER_NONPARTIAL);
    path.startup_cost = startup;
    path.total_cost = total;
    if quals.is_empty() && is_trivial {
        // The node will go away.
        return Ok(());
    }
    let qual = restriction_cost(p, root, path)?;
    let target = path.target.cost;
    let startup = qual.startup + target.startup;
    let run = (cpu_tuple_cost(p.s) + qual.per_tuple) * rows + target.per_tuple * path.rows;
    path.startup_cost += startup;
    path.total_cost += startup + run;
    Ok(())
}

/// `cost_functionscan`: a function gives all its rows before the first one is read.
pub fn cost_functionscan(p: &mut Planner<'_>, root: RootId, path: &mut Path) -> SqlResult<()> {
    let functions = p.st[root].rte(p.st[path.parent].relid)?.functions.clone();
    function_cost(p, root, path, &functions)
}

fn function_cost(
    p: &mut Planner<'_>,
    root: RootId,
    path: &mut Path,
    functions: &[Node],
) -> SqlResult<()> {
    let tuples = p.st[path.parent].tuples;
    path.rows = scan_rows(p.st, path);
    let own = cost_qual_eval(p.s, Some(&mut p.st.view(root)), functions)?;
    let qual = restriction_cost(p, root, path)?;
    let target = path.target.cost;
    let run = (cpu_tuple_cost(p.s) + qual.per_tuple) * tuples + target.per_tuple * path.rows;
    path.disabled_nodes = disabled(p.st, path.parent, pgs::CONSIDER_NONPARTIAL);
    path.startup_cost = own.startup + own.per_tuple + qual.startup + target.startup;
    path.total_cost = path.startup_cost + run;
    Ok(())
}

/// `cost_tablefuncscan`: a table function gives all its rows before the first one is read.
pub fn cost_tablefuncscan(p: &mut Planner<'_>, root: RootId, path: &mut Path) -> SqlResult<()> {
    let table = p.st[root].rte(p.st[path.parent].relid)?.tablefunc.clone().map(Node::TableFunc);
    function_cost(p, root, path, table.as_slice())
}

/// `cost_ctescan`, also for the rows so far of a recursive query. Keeping each row is charged as another one.
pub fn cost_ctescan(p: &mut Planner<'_>, root: RootId, path: &mut Path) -> SqlResult<()> {
    let tuples = p.st[path.parent].tuples;
    path.rows = scan_rows(p.st, path);
    let qual = restriction_cost(p, root, path)?;
    let target = path.target.cost;
    let tuple = cpu_tuple_cost(p.s);
    let run = (tuple + (tuple + qual.per_tuple)) * tuples + target.per_tuple * path.rows;
    path.disabled_nodes = disabled(p.st, path.parent, pgs::CONSIDER_NONPARTIAL);
    path.startup_cost = qual.startup + target.startup;
    path.total_cost = path.startup_cost + run;
    Ok(())
}

/// `cost_tidscan`.
pub fn cost_tidscan(
    p: &mut Planner<'_>,
    root: RootId,
    path: &mut Path,
    quals: &[RinfoId],
) -> SqlResult<()> {
    path.rows = scan_rows(p.st, path);
    let mut count = 0.0;
    for qual in quals {
        count += match &p.st[*qual].clause {
            Node::ScalarArrayOpExpr(e) => {
                let array = e.args.get(1).cloned().unwrap_or_default();
                estimate_array_length(p.s, Some(&mut p.st.view(root)), &array)?
            }
            _ => 1.0,
        };
    }
    let tid = rinfos_cost(p, root, quals)?;
    let qual = restriction_cost(p, root, path)?;
    let target = path.target.cost;
    // The conditions of the place are worked out once and not for each row.
    let per_tuple = cpu_tuple_cost(p.s) + qual.per_tuple - tid.per_tuple;
    let (random, _) = page_costs(p, p.st[path.parent].reltablespace)?;
    let run = random * count + per_tuple * count + target.per_tuple * path.rows;
    path.disabled_nodes = disabled(p.st, path.parent, pgs::CONSIDER_NONPARTIAL);
    path.startup_cost = qual.startup + tid.per_tuple + target.startup;
    path.total_cost = path.startup_cost + run;
    Ok(())
}

/// What the method of an index says of a scan.
#[derive(Clone, Copy, Debug, Default)]
#[allow(missing_docs)]
pub struct IndexCost {
    pub startup: f64,
    pub total: f64,
    pub selectivity: f64,
    pub correlation: f64,
    pub pages: f64,
}

/// `cost_index`, with the estimate of the method and the conditions the index does not answer. `index_pages` are the pages of
/// the index. A path several sessions know of leaves here with its workers, or with none and without its cost.
pub fn cost_index(
    p: &mut Planner<'_>,
    root: RootId,
    path: &mut Path,
    index: (IndexCost, f64),
    others: &[RinfoId],
    loop_count: f64,
) -> SqlResult<()> {
    let (cost, index_pages) = index;
    let PathKind::Index(scan) = &mut path.kind else { return Ok(()) };
    scan.total_cost = cost.total;
    scan.selectivity = cost.selectivity;
    let (only, is_primary) = (scan.only, scan.index.primary);
    let rel = &p.st[path.parent];
    let (pages, tuples, seen) = (rel.pages, rel.tuples, rel.allvisfrac);
    path.rows = scan_rows(p.st, path);
    let mask = if only { pgs::INDEXONLYSCAN } else { pgs::INDEXSCAN };
    let fetched = clamp_row_est(cost.selectivity * tuples);
    let (random, sequential) = page_costs(p, p.st[path.parent].reltablespace)?;
    // An index that is enough reads only the pages not everyone sees.
    let read = |n: f64| if only { (n * (1.0 - seen)).ceil() } else { n };
    let least = (cost.selectivity * pages).ceil();
    if path.parallel_aware {
        // An index that is enough reads few pages of the table, which says nothing of how many workers are worth it.
        let heap = index_pages_fetched(p, root, fetched, pages, index_pages);
        let heap = (!only).then_some(heap);
        path.parallel_workers = compute_parallel_worker(
            p.s,
            &p.st[path.parent],
            heap,
            Some(cost.pages),
            max_workers(p.s),
        );
        if path.parallel_workers <= 0 {
            return Ok(());
        }
    }
    path.disabled_nodes = not_wanted(p.st, path, mask);
    let (min_io, max_io) = if loop_count > 1.0 {
        let all = index_pages_fetched(p, root, fetched * loop_count, pages, index_pages);
        let few = index_pages_fetched(p, root, least * loop_count, pages, index_pages);
        (read(few) * random / loop_count, read(all) * random / loop_count)
    } else {
        let all = read(index_pages_fetched(p, root, fetched, pages, index_pages));
        let few = read(least);
        let min = if few > 0.0 { random + (few - 1.0).max(0.0) * sequential } else { 0.0 };
        (min, all * random)
    };
    let squared = cost.correlation * cost.correlation;
    let qual = rinfos_cost(p, root, others)?;
    let target = path.target.cost;
    path.startup_cost = cost.startup + qual.startup + target.startup;
    // The rows of another index are asked for in a second trip.
    let trips = if only || is_primary { 1.0 } else { 2.0 };
    path.startup_cost +=
        p.st.glob.network.trip() * trips * touched(p.st, path.parent, cost.selectivity);
    let mut cpu = (cpu_tuple_cost(p.s) + qual.per_tuple) * fetched;
    cpu += p.st.glob.network.pages(fetched * pages / tuples.max(1.0));
    cpu += target.per_tuple * path.rows;
    share(p.s, path, &mut cpu);
    let run = cost.total - cost.startup + (max_io + squared * (min_io - max_io)) + cpu;
    path.total_cost = path.startup_cost + run;
    Ok(())
}

/// `index_pages_fetched`: the pages read for some rows, when some are still in memory from before.
pub fn index_pages_fetched(
    p: &Planner<'_>,
    root: RootId,
    tuples: f64,
    pages: f64,
    index_pages: f64,
) -> f64 {
    let t = pages.max(1.0);
    let total = (p.st[root].total_table_pages + index_pages).max(1.0);
    let cache = p.s.guc.int("effective_cache_size", 524_288) as f64;
    let b = (cache * t / total).max(1.0).ceil();
    let once = 2.0 * t * tuples / (2.0 * t + tuples);
    if t <= b {
        return once.ceil().min(t);
    }
    let limit = 2.0 * t * b / (2.0 * t - b);
    if tuples <= limit { once.ceil() } else { (b + (tuples - limit) * (t - b) / t).ceil() }
}

/// `cost_bitmap_heap_scan`.
pub fn cost_bitmap_heap_scan(
    p: &mut Planner<'_>,
    root: RootId,
    path: &mut Path,
    qual: PathId,
    loop_count: f64,
) -> SqlResult<()> {
    let pages = p.st[path.parent].pages;
    path.rows = scan_rows(p.st, path);
    let (fetched_pages, index_cost, fetched) = bitmap_pages(p, root, path.parent, qual, loop_count);
    let t = pages.max(1.0);
    let (random, sequential) = page_costs(p, p.st[path.parent].reltablespace)?;
    // One trip to the index and another one to the rows.
    let network = p.st.glob.network;
    let part = fetched / p.st[path.parent].tuples.max(1.0);
    let (brought, ranges) = (part * pages, touched(p.st, path.parent, part));
    // Many pages of a table in order are almost a scan of it.
    let per_page = if fetched_pages >= 2.0 {
        random - (random - sequential) * (fetched_pages / t).sqrt()
    } else {
        random
    };
    let cost = restriction_cost(p, root, path)?;
    let target = path.target.cost;
    let mut cpu = (cpu_tuple_cost(p.s) + cost.per_tuple) * fetched;
    share(p.s, path, &mut cpu);
    let run =
        fetched_pages * per_page + cpu + target.per_tuple * path.rows + network.pages(brought);
    path.disabled_nodes = not_wanted(p.st, path, pgs::BITMAPSCAN);
    path.startup_cost = index_cost + cost.startup + target.startup;
    path.startup_cost += 2.0 * network.trip() * ranges;
    path.total_cost = path.startup_cost + run;
    Ok(())
}

/// `cost_bitmap_tree_node`: the cost of a bitmap and the part of the rows in it.
pub fn bitmap_cost(p: &Planner<'_>, path: PathId) -> (f64, f64) {
    let path = &p.st[path];
    match &path.kind {
        // Besides reading the index there is the cost of the bitmap, so that a scan of one row by an index is less.
        PathKind::Index(scan) => {
            (scan.total_cost + 0.1 * cpu_operator_cost(p.s) * path.rows, scan.selectivity)
        }
        PathKind::BitmapAnd { selectivity, .. } | PathKind::BitmapOr { selectivity, .. } => {
            (path.total_cost, *selectivity)
        }
        _ => (path.total_cost, 1.0),
    }
}

/// The pages of the indexes of a bitmap.
fn bitmap_index_pages(st: &State, path: PathId) -> f64 {
    match &st[path].kind {
        PathKind::Index(scan) => scan.index.pages,
        PathKind::BitmapAnd { quals, .. } | PathKind::BitmapOr { quals, .. } => {
            quals.iter().map(|q| bitmap_index_pages(st, *q)).sum()
        }
        _ => 0.0,
    }
}

/// `compute_bitmap_pages`: the pages read, the cost of the bitmap and the rows looked at.
pub fn bitmap_pages(
    p: &Planner<'_>,
    root: RootId,
    rel: RelId,
    qual: PathId,
    loop_count: f64,
) -> (f64, f64, f64) {
    let (cost, selectivity) = bitmap_cost(p, qual);
    let (pages, all) = (p.st[rel].pages, p.st[rel].tuples);
    let mut tuples = clamp_row_est(selectivity * all);
    let t = pages.max(1.0);
    let mut fetched = 2.0 * t * tuples / (2.0 * t + tuples);
    let heap = fetched.min(pages);
    let most = bitmap_entries(work_mem(p.s));
    if loop_count > 1.0 {
        let index_pages = bitmap_index_pages(p.st, qual);
        fetched =
            index_pages_fetched(p, root, tuples * loop_count, pages, index_pages) / loop_count;
    }
    fetched = if fetched >= t { t } else { fetched.ceil() };
    if most < heap {
        // What does not fit is kept by page, and every row of those pages is looked at.
        let lossy = (heap - most / 2.0).max(0.0);
        if lossy > 0.0 {
            let exact = heap - lossy;
            tuples = clamp_row_est(selectivity * (exact / heap) * all + (lossy / heap) * all);
        }
    }
    (fetched, cost, tuples)
}

/// `tbm_calculate_entries`: the pages a bitmap of some bytes holds.
fn bitmap_entries(bytes: f64) -> f64 {
    /// The bytes of the entry of a page, with the two pointers of its place in the table.
    const ENTRY: f64 = 64.0;
    (bytes / ENTRY).floor().clamp(16.0, f64::from(i32::MAX - 1))
}

/// `relation_byte_size`.
pub fn relation_byte_size(tuples: f64, width: i32) -> f64 {
    tuples * f64::from((width + 7) / 8 * 8 + ROW_HEADER)
}

/// `cost_tuplesort`: the cost of the first row and that of the rest.
fn cost_tuplesort(s: &Session, tuples: f64, width: i32, limit_tuples: f64) -> (f64, f64) {
    let input = relation_byte_size(tuples, width);
    let memory = work_mem(s);
    let tuples = tuples.max(2.0);
    let comparison = 2.0 * cpu_operator_cost(s);
    let (output_tuples, output) = if limit_tuples > 0.0 && limit_tuples < tuples {
        (limit_tuples, relation_byte_size(limit_tuples, width))
    } else {
        (tuples, input)
    };
    let startup = if output > memory {
        let pages = (input / BLCKSZ).ceil();
        let runs = input / memory;
        let order = merge_order(memory);
        let passes = if runs > order { (runs.ln() / order.ln()).ceil() } else { 1.0 };
        let accesses = 2.0 * pages * passes;
        comparison * tuples * log2(tuples)
            + accesses * (seq_page_cost(s) * 0.75 + random_page_cost(s) * 0.25)
    } else if tuples > 2.0 * output_tuples || input > memory {
        // Only the first ones are kept, in a heap.
        comparison * tuples * log2(2.0 * output_tuples)
    } else {
        comparison * tuples * log2(tuples)
    };
    (startup, cpu_operator_cost(s) * tuples)
}

/// `tuplesort_merge_order`: how many runs are merged at once.
fn merge_order(memory: f64) -> f64 {
    ((memory / (2.0 * BLCKSZ + 32.0 * BLCKSZ)).floor()).clamp(6.0, 500.0)
}

/// What a sort adds to the cost of its input: the total of the input is its first row.
pub fn cost_sort(
    s: &Session,
    input_total: f64,
    tuples: f64,
    width: i32,
    limit_tuples: f64,
) -> (f64, f64) {
    let (startup, run) = cost_tuplesort(s, tuples, width, limit_tuples);
    (input_total + startup, input_total + startup + run)
}

/// `cost_material`: whether what is read is kept in memory or in a file.
pub fn cost_material(s: &Session, input: (f64, f64), tuples: f64, width: i32) -> (f64, f64) {
    let (startup, total) = input;
    let bytes = relation_byte_size(tuples, width);
    let mut run = total - startup + 2.0 * cpu_operator_cost(s) * tuples;
    if bytes > work_mem(s) {
        run += seq_page_cost(s) * (bytes / BLCKSZ).ceil();
    }
    (startup, startup + run)
}

/// `cost_incremental_sort`: the sort of an input that comes in order by its first keys, `presorted`.
pub fn cost_incremental_sort(
    p: &mut Planner<'_>,
    root: RootId,
    presorted: &[PathKey],
    (input_startup, input_total): (f64, f64),
    tuples: f64,
    width: i32,
    limit_tuples: f64,
) -> SqlResult<(f64, f64)> {
    let tuples = tuples.max(2.0);
    let mut exprs = Vec::new();
    for key in presorted {
        let first = p.st[key.ec].members[0];
        exprs.push(p.st[first].expr.clone());
    }
    let mut unknown = false;
    for expr in &exprs {
        // A column of no relation is of the result of a set operation, and nothing is known of it.
        unknown |= pull_varnos(Some(&Seen { st: p.st, root }), expr)?.contains(0);
    }
    let groups = if unknown {
        tuples.min(DEFAULT_NUM_DISTINCT)
    } else {
        estimate_num_groups(p, root, &exprs, tuples)?
    };
    let input_run = (input_total - input_startup) / groups;
    let (group_startup, group_run) = cost_tuplesort(p.s, tuples / groups, width, limit_tuples);
    let startup = group_startup + input_startup + input_run;
    let mut run =
        group_run + (group_run + group_startup) * (groups - 1.0) + input_run * (groups - 1.0);
    run += cpu_tuple_cost(p.s) * tuples;
    run += 2.0 * cpu_tuple_cost(p.s) * groups;
    Ok((startup, startup + run))
}
