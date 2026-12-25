//! Translated from optimizer/path/costsize.c and from `ExecChooseHashTableSize` of executor/nodeHash.c of the reference (see
//! NOTICE): what the joins cost. Each has a first cost, that is never more than the true one and is quick, and the last.

use teseladb_rel_core::{Session, SqlError, SqlResult};
use teseladb_rel_nodes::JoinType;

use super::clausesel::{Within, clauselist_selectivity};
use super::cost::{
    BLCKSZ, cost_incremental_sort, cost_sort, cpu_tuple_cost, pgs, relation_byte_size,
    seq_page_cost, work_mem,
};
use super::ec_join::is_redundant_with_index;
use super::group::hash_memory_limit;
use crate::distributed::network;
use crate::distributed::workers::{divisor, share};
use crate::info::clause::{PathKey, SpecialJoinInfo};
use crate::info::path::{JoinPath, Path, PathKind, PlainScan};
use crate::info::{PathId, Planner, RelId, Relids, RinfoId, RootId, State};
use crate::plan::deconstruct::two_args;
use crate::selfuncs::clamp_row_est;
use crate::selfuncs::groups::groups_and_guess;
use crate::selfuncs::join::{hash_bucket_stats, merge_scan_sel};
use crate::selfuncs::ndistinct::bucket_size;
use crate::util::cost::cpu_operator_cost;
use crate::util::restrict::{is_movable_into, rinfos_cost};
use crate::util::width::node_width;

/// What is worked out once for all the paths of two sides: `JoinPathExtraData`.
#[derive(Clone, Debug)]
pub struct Extra {
    /// The conditions of the join.
    pub restrictlist: Vec<RinfoId>,
    /// Those that can merge.
    pub mergeclauses: Vec<RinfoId>,
    /// Whether a row of the outer side has at most one of the inner.
    pub inner_unique: bool,
    /// The join.
    pub sjinfo: SpecialJoinInfo,
    /// The part of the outer rows with some pair, and how many each of them has: `SemiAntiJoinFactors`.
    pub factors: (f64, f64),
    /// Those worth taking parameters from.
    pub param_source_rels: Relids,
    /// The outer joins worked out here.
    pub ojrelids: Relids,
    /// The kinds of path allowed.
    pub pgs_mask: u64,
}

/// The first cost: `JoinCostWorkspace`.
#[derive(Clone, Copy, Debug, Default)]
pub struct Work {
    /// The nodes that are not allowed.
    pub disabled_nodes: i32,
    /// Until the first row.
    pub startup: f64,
    /// Of all of them.
    pub total: f64,
    run: f64,
    inner_run: f64,
    inner_rescan_run: f64,
    outer_rows: f64,
    inner_rows: f64,
    outer_skip: f64,
    inner_skip: f64,
    buckets: f64,
    batches: f64,
    /// The inner rows of all the workers.
    inner_total: f64,
}

fn is_semi(jointype: JoinType, extra: &Extra) -> bool {
    matches!(jointype, JoinType::JoinSemi | JoinType::JoinAnti) || extra.inner_unique
}

/// `RELATION_WAS_MADE_UNIQUE`: whether the equal rows of a side of a semijoin were removed to join it as any other.
pub fn was_made_unique(st: &State, rel: RelId, sj: &SpecialJoinInfo, jointype: JoinType) -> bool {
    jointype == JoinType::JoinInner
        && sj.jointype == JoinType::JoinSemi
        && sj.syn_righthand == st[rel].relids
}

/// `init_dummy_sjinfo`: a join without anything special.
pub fn plain_join(left: &Relids, right: &Relids) -> SpecialJoinInfo {
    SpecialJoinInfo {
        min_lefthand: left.clone(),
        min_righthand: right.clone(),
        syn_lefthand: left.clone(),
        syn_righthand: right.clone(),
        jointype: JoinType::JoinInner,
        ..SpecialJoinInfo::default()
    }
}

/// The rows a join gives, with its parameters or without.
fn join_rows(st: &State, path: &Path) -> f64 {
    path.param_info.as_ref().map_or(st[path.parent].rows, |i| i.rows)
}

fn at_least_one(rows: f64) -> f64 {
    if rows <= 0.0 { 1.0 } else { rows }
}

fn finish(p: &Planner<'_>, path: &mut Path, (startup, run): (f64, f64)) {
    let target = path.target.cost;
    path.rows = join_rows(p.st, path);
    share(p.s, path, &mut 0.0);
    path.startup_cost = startup + target.startup;
    path.total_cost = path.startup_cost + (run + target.per_tuple * path.rows);
}

/// What it costs to keep rows that do not fit in memory, for each time they are read.
fn read_again(s: &Session, rows: f64, width: i32, per_row: f64) -> f64 {
    let mut run = per_row * rows;
    let bytes = relation_byte_size(rows, width);
    if bytes > work_mem(s) {
        run += seq_page_cost(s) * (bytes / BLCKSZ).ceil();
    }
    run
}

/// `cost_rescan`: what it costs to start again a path that ran before.
fn cost_rescan(p: &mut Planner<'_>, root: RootId, id: PathId) -> SqlResult<(f64, f64)> {
    let path = &p.st[id];
    let (startup, total) = (path.startup_cost, path.total_cost);
    let (rows, width) = (path.rows, path.target.width);
    Ok(match path.kind {
        PathKind::Scan(PlainScan::Function) => (0.0, total - startup),
        PathKind::Hash { num_batches: 1, .. } => (0.0, total - startup),
        PathKind::Scan(PlainScan::Cte | PlainScan::WorkTable) => {
            (0.0, read_again(p.s, rows, width, cpu_tuple_cost(p.s)))
        }
        PathKind::Material { .. } | PathKind::Sort { .. } => {
            (0.0, read_again(p.s, rows, width, cpu_operator_cost(p.s)))
        }
        PathKind::Memoize { .. } => cost_memoize_rescan(p, root, id)?,
        _ => (startup, total),
    })
}

/// `cost_memoize_rescan`, that also writes in the path what the plan says of the cache.
fn cost_memoize_rescan(p: &mut Planner<'_>, root: RootId, id: PathId) -> SqlResult<(f64, f64)> {
    /// The bytes of an entry with its key, and of each row.
    const ENTRY: f64 = 48.0;
    const ROW: f64 = 16.0;
    let PathKind::Memoize { subpath, param_exprs, est_calls: calls, .. } = &p.st[id].kind else {
        return Err(SqlError::internal("a path that keeps nothing"));
    };
    let (subpath, param_exprs, calls) = (*subpath, param_exprs.clone(), *calls);
    let sub = &p.st[subpath];
    let (startup, total, rows) = (sub.startup_cost, sub.total_cost, sub.rows);
    let mut bytes = relation_byte_size(rows, sub.target.width) + ENTRY + ROW * rows;
    for expr in &param_exprs {
        bytes += f64::from(node_width(p, root, expr)?);
    }
    let fit = (hash_memory_limit(p.s) / bytes).floor();
    let (mut distinct, guessed) = groups_and_guess(p, root, &param_exprs, calls)?;
    if guessed {
        // With no idea of it, the worst is taken.
        distinct = calls;
    }
    let evicted = 1.0 - fit.min(distinct) / distinct;
    let hits = ((calls - distinct) / calls) * (fit / distinct.max(fit));
    if let PathKind::Memoize { est_entries, est_unique_keys, est_hit_ratio, .. } =
        &mut p.st[id].kind
    {
        *est_unique_keys = distinct;
        *est_entries = distinct.min(fit).min(f64::from(u32::MAX)) as u32;
        *est_hit_ratio = hits;
    }
    let (tuple, operator) = (cpu_tuple_cost(p.s), cpu_operator_cost(p.s));
    let mut all = total * (1.0 - hits) + operator;
    all += tuple * evicted;
    all += operator / 10.0 * evicted * rows;
    all += tuple + operator * rows;
    Ok((startup * (1.0 - hits) + tuple, all))
}

/// `initial_cost_nestloop`.
pub fn initial_nestloop(
    p: &mut Planner<'_>,
    root: RootId,
    jointype: JoinType,
    mask: u64,
    (outer, inner): (PathId, PathId),
    extra: &Extra,
) -> SqlResult<Work> {
    let (again_startup, again_total) = cost_rescan(p, root, inner)?;
    let saved = network::saved(p, (outer, inner));
    let (outer, inner) = (&p.st[outer], &p.st[inner]);
    let disabled = i32::from(extra.pgs_mask & mask != mask);
    let startup = outer.startup_cost + inner.startup_cost;
    let mut run = outer.total_cost - outer.startup_cost;
    let more = outer.rows - 1.0;
    if outer.rows > 1.0 {
        run += more * again_startup;
    }
    let inner_run = inner.total_cost - inner.startup_cost;
    let inner_rescan_run = again_total - again_startup;
    if !is_semi(jointype, extra) {
        run += inner_run;
        if outer.rows > 1.0 {
            run += more * inner_rescan_run;
        }
    }
    run -= saved;
    Ok(Work {
        disabled_nodes: disabled + inner.disabled_nodes + outer.disabled_nodes,
        startup,
        total: startup + run,
        run,
        inner_run,
        inner_rescan_run,
        ..Work::default()
    })
}

/// `has_indexed_join_quals`: whether an index of the inner side answers all that joins it.
fn has_indexed_quals(st: &State, joinrel: RelId, join: &JoinPath) -> bool {
    let inner = &st[join.inner];
    let Some(info) = inner.param_info.as_ref().filter(|_| join.restrictinfo.is_empty()) else {
        return false;
    };
    let clauses = match &inner.kind {
        PathKind::Index(scan) => &scan.clauses,
        PathKind::BitmapHeap { qual } => match &st[*qual].kind {
            PathKind::Index(scan) => &scan.clauses,
            _ => return false,
        },
        _ => return false,
    };
    let relids = &st[inner.parent].relids;
    let of_join =
        info.clauses.iter().filter(|r| is_movable_into(&st[**r], relids, &st[joinrel].relids));
    let mut found = false;
    for rinfo in of_join {
        if !is_redundant_with_index(st, *rinfo, clauses) {
            return false;
        }
        found = true;
    }
    found
}

/// `final_cost_nestloop`.
pub fn final_nestloop(
    p: &mut Planner<'_>,
    root: RootId,
    path: &mut Path,
    work: Work,
    extra: &Extra,
) -> SqlResult<()> {
    let PathKind::Nest(join) = &path.kind else {
        return Err(SqlError::internal("not a nested loop"));
    };
    path.disabled_nodes = work.disabled_nodes;
    let outer_rows = at_least_one(p.st[join.outer].rows);
    let inner_rows = at_least_one(p.st[join.inner].rows);
    let mut run = work.run;
    let mut tuples = outer_rows * inner_rows;
    if is_semi(join.jointype, extra) {
        let (part, count) = extra.factors;
        let mut matched = (outer_rows * part).round_ties_even();
        let mut unmatched = outer_rows - matched;
        // A row of the outer side stops at its first pair.
        let scanned = 2.0 / (count + 1.0);
        tuples = matched * inner_rows * scanned;
        if has_indexed_quals(p.st, path.parent, join) {
            // One without pairs finds it at once.
            run += work.inner_run * scanned;
            if matched > 1.0 {
                run += (matched - 1.0) * work.inner_rescan_run * scanned;
            }
            run += unmatched * work.inner_rescan_run / inner_rows;
        } else {
            tuples += unmatched * inner_rows;
            run += work.inner_run;
            if unmatched >= 1.0 {
                unmatched -= 1.0;
            } else {
                matched -= 1.0;
            }
            if matched > 0.0 {
                run += matched * work.inner_rescan_run * scanned;
            }
            if unmatched > 0.0 {
                run += unmatched * work.inner_rescan_run;
            }
        }
    }
    let qual = rinfos_cost(p, root, &join.restrictinfo.clone())?;
    run += (cpu_tuple_cost(p.s) + qual.per_tuple) * tuples;
    finish(p, path, (work.startup + qual.startup, run));
    Ok(())
}

/// How the sides of a merge join are sorted; empty when a side comes in order.
#[derive(Clone, Debug, Default)]
pub struct SortKeys {
    /// Those of the outer side.
    pub outer: Vec<PathKey>,
    /// Those of the inner side.
    pub inner: Vec<PathKey>,
    /// How many of the first ones of the outer side come in order.
    pub outer_presorted: usize,
}

/// `initial_cost_mergejoin`.
pub fn initial_mergejoin(
    p: &mut Planner<'_>,
    root: RootId,
    jointype: JoinType,
    clauses: &[RinfoId],
    (outer, inner): (PathId, PathId),
    keys: &SortKeys,
) -> SqlResult<Work> {
    let (outer, inner) = (p.st[outer].clone(), p.st[inner].clone());
    let (outer_all, inner_all) = (at_least_one(outer.rows), at_least_one(inner.rows));
    let (mut of_outer, mut of_inner) = ((0.0, 1.0), (0.0, 1.0));
    if let Some(first) = clauses.first().filter(|_| jointype != JoinType::JoinFull) {
        let key = |sorted: &[PathKey], path: &Path| {
            let keys = if sorted.is_empty() { &path.pathkeys[..] } else { sorted };
            keys.first().copied()
        };
        let (a, b) = (key(&keys.outer, &outer), key(&keys.inner, &inner));
        let (Some(a), Some(b)) = (a, b) else {
            return Err(SqlError::internal("a merge join of rows without order"));
        };
        if a.opfamily != b.opfamily
            || p.st[a.ec].collation != p.st[b.ec].collation
            || a.cmptype != b.cmptype
            || a.nulls_first != b.nulls_first
        {
            return Err(SqlError::internal("left and right pathkeys do not match in mergejoin"));
        }
        let sel = merge_scan_sel(p, root, *first, &a)?;
        let left = (sel.leftstartsel, sel.leftendsel);
        let right = (sel.rightstartsel, sel.rightendsel);
        let on_left = p.st[*first].left_relids.is_subset(&p.st[outer.parent].relids);
        (of_outer, of_inner) = if on_left { (left, right) } else { (right, left) };
        // A side whose rows are all given is all read.
        match jointype {
            JoinType::JoinLeft | JoinType::JoinAnti => of_outer = (0.0, 1.0),
            JoinType::JoinRight | JoinType::JoinRightAnti => of_inner = (0.0, 1.0),
            _ => {}
        }
    }
    let outer_skip = (outer_all * of_outer.0).round_ties_even();
    let inner_skip = (inner_all * of_inner.0).round_ties_even();
    let outer_rows = clamp_row_est(outer_all * of_outer.1);
    let inner_rows = clamp_row_est(inner_all * of_inner.1);
    let of_outer = (outer_skip / outer_all, outer_rows / outer_all);
    let of_inner = (inner_skip / inner_all, inner_rows / inner_all);
    let mut disabled_nodes = outer.disabled_nodes + inner.disabled_nodes;
    let not_sorted = i32::from(!p.s.guc.on("enable_sort", true));
    let mut outer_cost = (outer.startup_cost, outer.total_cost);
    if !keys.outer.is_empty() {
        let width = outer.target.width;
        let by_parts = keys.outer_presorted > 0 && p.s.guc.on("enable_incremental_sort", true);
        if by_parts {
            let presorted = &keys.outer[..keys.outer_presorted];
            outer_cost =
                cost_incremental_sort(p, root, presorted, outer_cost, outer_all, width, -1.0)?;
        } else {
            outer_cost = cost_sort(p.s, outer.total_cost, outer_all, width, -1.0);
            disabled_nodes += not_sorted;
        }
    }
    let mut inner_cost = (inner.startup_cost, inner.total_cost);
    if !keys.inner.is_empty() {
        inner_cost = cost_sort(p.s, inner.total_cost, inner_all, inner.target.width, -1.0);
        disabled_nodes += not_sorted;
    }
    let part = |(startup, total): (f64, f64), (from, to): (f64, f64)| {
        (startup, (total - startup) * from, (total - startup) * (to - from))
    };
    let (outer_startup, outer_first, run) = part(outer_cost, of_outer);
    let (inner_startup, inner_first, inner_run) = part(inner_cost, of_inner);
    let startup = outer_startup + outer_first + inner_startup + inner_first;
    Ok(Work {
        disabled_nodes,
        startup,
        total: startup + run + inner_run,
        run,
        inner_run,
        outer_rows,
        inner_rows,
        outer_skip,
        inner_skip,
        ..Work::default()
    })
}

/// `ExecSupportsMarkRestore`: whether a path can go back to a row it was at.
fn supports_mark(st: &State, path: PathId) -> bool {
    match &st[path].kind {
        PathKind::Index(scan) => scan.index.am.can_mark_pos,
        PathKind::Material { .. } | PathKind::Sort { .. } => true,
        PathKind::Projection { subpath, .. } => supports_mark(st, *subpath),
        PathKind::Append { subpaths, .. } | PathKind::MergeAppend { subpaths, .. } => {
            matches!(subpaths[..], [only] if supports_mark(st, only))
        }
        _ => false,
    }
}

/// `approx_tuple_count`: the pairs of rows some conditions keep, of a join of any kind.
fn approx_tuples(
    p: &mut Planner<'_>,
    root: RootId,
    join: &JoinPath,
    quals: &[RinfoId],
) -> SqlResult<f64> {
    let (outer, inner) = (&p.st[join.outer], &p.st[join.inner]);
    let rows = (outer.rows, inner.rows);
    let sjinfo = plain_join(&p.st[outer.parent].relids, &p.st[inner.parent].relids);
    let within = Within { sjinfo: Some(&sjinfo), ..Within::SCAN };
    let mut part = 1.0;
    for qual in quals {
        part *= clauselist_selectivity(p, root, &[*qual], within)?;
    }
    Ok(clamp_row_est(part * rows.0 * rows.1))
}

/// `final_cost_mergejoin`.
pub fn final_mergejoin(
    p: &mut Planner<'_>,
    root: RootId,
    path: &mut Path,
    work: Work,
    extra: &Extra,
) -> SqlResult<()> {
    let PathKind::Merge {
        join, clauses, innersortkeys, skip_mark_restore, materialize_inner, ..
    } = &mut path.kind
    else {
        return Err(SqlError::internal("not a merge join"));
    };
    let inner_all = at_least_one(p.st[join.inner].rows);
    let merge_qual = rinfos_cost(p, root, clauses)?;
    let mut other_qual = rinfos_cost(p, root, &join.restrictinfo)?;
    other_qual.startup -= merge_qual.startup;
    other_qual.per_tuple -= merge_qual.per_tuple;
    // With at most one pair for each row, there is nothing to go back to.
    *skip_mark_restore = is_semi(join.jointype, extra) && join.restrictinfo.len() == clauses.len();
    let tuples = approx_tuples(p, root, join, clauses)?;
    let outer_parent = p.st[join.outer].parent;
    let mut again = 0.0;
    if !*skip_mark_restore && !was_made_unique(p.st, outer_parent, &extra.sjinfo, join.jointype) {
        again = (tuples - inner_all).max(0.0);
    }
    let ratio = 1.0 + again / work.inner_rows;
    let bare = work.inner_run * ratio;
    let kept = work.inner_run + cpu_operator_cost(p.s) * work.inner_rows * ratio;
    let can = |mask: u64| extra.pgs_mask & mask == mask;
    let width = p.st[join.inner].target.width;
    // A sort that does not fit in memory would have to keep it all to go back.
    let spills = !innersortkeys.is_empty() && relation_byte_size(inner_all, width) > work_mem(p.s);
    let is_worth =
        (kept < bare || !can(pgs::MERGEJOIN_PLAIN) || spills) && can(pgs::MERGEJOIN_MATERIALIZE);
    let cannot_go_back = innersortkeys.is_empty() && !supports_mark(p.st, join.inner);
    *materialize_inner = !*skip_mark_restore && (is_worth || cannot_go_back);
    let (inner_run, mask) = if *materialize_inner {
        (kept, pgs::MERGEJOIN_MATERIALIZE)
    } else {
        (bare, pgs::MERGEJOIN_PLAIN)
    };
    let alone = if path.parallel_workers == 0 { pgs::CONSIDER_NONPARTIAL } else { 0 };
    path.disabled_nodes = work.disabled_nodes + i32::from(!can(mask | alone));
    let mut startup = work.startup + merge_qual.startup;
    startup += merge_qual.per_tuple * (work.outer_skip + work.inner_skip * ratio);
    startup += other_qual.startup;
    let mut run = work.run + inner_run;
    run += merge_qual.per_tuple
        * ((work.outer_rows - work.outer_skip) + (work.inner_rows - work.inner_skip) * ratio);
    run += (cpu_tuple_cost(p.s) + other_qual.per_tuple) * tuples;
    finish(p, path, (startup, run));
    Ok(())
}

/// `ExecChooseHashTableSize`: the buckets and the batches of a table of hashes, in the memory of so many sessions if it all fits
/// in it.
fn hash_table_size(s: &Session, rows: f64, width: i32, sessions: f64) -> (f64, f64) {
    const POINTER: u64 = 8;
    /// The largest piece of memory, in pointers, as a power of two.
    const MOST: u64 = 1 << 26;
    let rows = if rows <= 0.0 { 1000.0 } else { rows };
    let tuple = 16 + 16 + (width.max(0) as u64).next_multiple_of(8);
    let bytes = rows * tuple as f64;
    let mut allowed = (hash_memory_limit(s) * sessions) as u64;
    let mut table = allowed;
    // A part is for the most common values.
    let per_value = tuple + 8 * POINTER + 4 + 16;
    table -= (table / per_value * 2 / 100) * per_value;
    let pointers = table / POINTER;
    let pointers = if pointers == 0 { 1 } else { 1 << pointers.ilog2() };
    let most = MOST.min(pointers);
    let mut buckets = (rows.ceil().min(most as f64) as u64).max(1024).next_power_of_two();
    let mut batches = 1u64;
    if bytes + (buckets * POINTER) as f64 > table as f64 {
        if sessions > 1.0 {
            return hash_table_size(s, rows, width, 1.0);
        }
        let bucket = tuple + POINTER;
        buckets = if table <= bucket { 1 } else { (table / bucket).next_power_of_two() };
        buckets = buckets.min(most).next_power_of_two();
        let count = (bytes / (table - buckets * POINTER) as f64).ceil().min(most as f64);
        batches = (count as u64).max(2).next_power_of_two();
    }
    // Many batches take more memory for their files than a larger table.
    while batches > 1 && buckets <= MOST && batches >= allowed / BLCKSZ as u64 {
        buckets *= 2;
        allowed *= 2;
        batches /= 2;
    }
    (buckets as f64, batches as f64)
}

/// `page_size`: the pages some rows take.
fn page_size(rows: f64, width: i32) -> f64 {
    (relation_byte_size(rows, width) / BLCKSZ).ceil()
}

/// `initial_cost_hashjoin`. With `together` each worker gives a part of the inner rows, for a table of all of them.
pub fn initial_hashjoin(
    p: &Planner<'_>,
    clauses: usize,
    (outer, inner): (PathId, PathId),
    extra: &Extra,
    together: bool,
) -> Work {
    let (outer, inner) = (&p.st[outer], &p.st[inner]);
    let workers = outer.parallel_workers;
    let alone = if workers == 0 { pgs::CONSIDER_NONPARTIAL } else { 0 };
    let mask = pgs::HASHJOIN | alone;
    let disabled = i32::from(extra.pgs_mask & mask != mask);
    let hash = cpu_operator_cost(p.s) * clauses as f64;
    let mut startup = outer.startup_cost + inner.total_cost;
    startup += (hash + cpu_tuple_cost(p.s)) * inner.rows;
    let mut run = outer.total_cost - outer.startup_cost + hash * outer.rows;
    let (inner_total, sessions) = if together {
        (inner.rows * divisor(p.s, inner.parallel_workers), f64::from(workers) + 1.0)
    } else {
        (inner.rows, 1.0)
    };
    if together {
        // Each side goes to the workers by its keys.
        let network = p.st.glob.network;
        startup += network.rows(inner.rows, inner.target.width);
        run += network.rows(outer.rows, outer.target.width);
    }
    let (buckets, batches) = hash_table_size(p.s, inner_total, inner.target.width, sessions);
    if batches > 1.0 {
        // The rows of the other batches are written and read again.
        let outer_pages = page_size(outer.rows, outer.target.width);
        let inner_pages = page_size(inner.rows, inner.target.width);
        startup += seq_page_cost(p.s) * inner_pages;
        run += seq_page_cost(p.s) * (inner_pages + 2.0 * outer_pages);
    }
    Work {
        disabled_nodes: disabled + inner.disabled_nodes + outer.disabled_nodes,
        startup,
        total: startup + run,
        run,
        buckets,
        batches,
        inner_total,
        ..Work::default()
    }
}

/// The part of the inner rows of an average bucket and of the most common value, the least of what each condition says.
fn bucket_parts(
    p: &mut Planner<'_>,
    root: RootId,
    inner: RelId,
    clauses: &[RinfoId],
    buckets: f64,
) -> SqlResult<(f64, f64)> {
    let (mut bucket, clauses) = bucket_size(p, root, clauses)?;
    let mut common = 1.0f64;
    for clause in &clauses {
        let r = &p.st[*clause];
        let on_right = r.right_relids.is_subset(&p.st[inner].relids);
        let known = if on_right {
            r.right_mcvfreq.zip(r.right_bucketsize)
        } else {
            r.left_mcvfreq.zip(r.left_bucketsize)
        };
        let (mcv, size) = match known {
            Some(known) => known,
            None => {
                let sides = two_args(&r.clause).map(|(_, a, b)| if on_right { b } else { a });
                let key = sides.cloned().unwrap_or_default();
                let (mcv, size) = hash_bucket_stats(p, root, &key, buckets)?;
                let r = &mut p.st[*clause];
                if on_right {
                    (r.right_mcvfreq, r.right_bucketsize) = (Some(mcv), Some(size));
                } else {
                    (r.left_mcvfreq, r.left_bucketsize) = (Some(mcv), Some(size));
                }
                (mcv, size)
            }
        };
        bucket = bucket.min(size);
        if mcv > 0.0 {
            common = common.min(mcv);
        }
    }
    Ok((bucket, common))
}

/// `final_cost_hashjoin`.
pub fn final_hashjoin(
    p: &mut Planner<'_>,
    root: RootId,
    path: &mut Path,
    work: Work,
    extra: &Extra,
) -> SqlResult<()> {
    /// So much that any other plan is better: `disable_cost`.
    const DISABLED: f64 = 1.0e10;
    let PathKind::Hash { join, clauses, num_batches, inner_rows_total } = &mut path.kind else {
        return Err(SqlError::internal("not a hash join"));
    };
    path.disabled_nodes = work.disabled_nodes;
    let outer_rows = p.st[join.outer].rows;
    let (inner_rows, inner_parent) = (p.st[join.inner].rows, p.st[join.inner].parent);
    let width = p.st[join.inner].target.width;
    (*num_batches, *inner_rows_total) = (work.batches as i32, work.inner_total);
    let buckets = work.buckets * work.batches;
    let (bucket, common) = if was_made_unique(p.st, inner_parent, &extra.sjinfo, join.jointype) {
        (1.0 / buckets, 1.0 / work.inner_total)
    } else {
        bucket_parts(p, root, inner_parent, clauses, buckets)?
    };
    let mut startup = work.startup;
    // The rows of one value are all in one batch, so they have to fit.
    if relation_byte_size(clamp_row_est(inner_rows * common), width) > hash_memory_limit(p.s) {
        startup += DISABLED;
    }
    let hash_qual = rinfos_cost(p, root, clauses)?;
    let mut other_qual = rinfos_cost(p, root, &join.restrictinfo)?;
    other_qual.startup -= hash_qual.startup;
    other_qual.per_tuple -= hash_qual.per_tuple;
    startup += hash_qual.startup;
    let mut run = work.run;
    let tuples = if is_semi(join.jointype, extra) {
        let (part, count) = extra.factors;
        let matched = (outer_rows * part).round_ties_even();
        let scanned = 2.0 / (count + 1.0);
        run += hash_qual.per_tuple * matched * clamp_row_est(inner_rows * bucket * scanned) * 0.5;
        // One without pairs is in a bucket as full as any, and its hash is almost never that of others.
        run += hash_qual.per_tuple
            * (outer_rows - matched)
            * clamp_row_est(inner_rows / buckets)
            * 0.05;
        if join.jointype == JoinType::JoinAnti { outer_rows - matched } else { matched }
    } else {
        run += hash_qual.per_tuple * outer_rows * clamp_row_est(inner_rows * bucket) * 0.5;
        approx_tuples(p, root, join, clauses)?
    };
    startup += other_qual.startup;
    run += (cpu_tuple_cost(p.s) + other_qual.per_tuple) * tuples;
    finish(p, path, (startup, run));
    Ok(())
}

/// `compute_semi_anti_join_factors`: the part of the outer rows with some pair, and how many pairs each of them has.
pub fn semi_factors(
    p: &mut Planner<'_>,
    root: RootId,
    (joinrel, outer, inner): (RelId, RelId, RelId),
    jointype: JoinType,
    sjinfo: &SpecialJoinInfo,
    restrictlist: &[RinfoId],
) -> SqlResult<(f64, f64)> {
    let mut quals = restrictlist.to_vec();
    if is_outer_join(jointype) {
        let relids = &p.st[joinrel].relids;
        quals.retain(|r| !p.st[*r].is_pushed_down_in(relids));
    }
    let as_semi = if jointype == JoinType::JoinAnti { jointype } else { JoinType::JoinSemi };
    let within = Within { var_relid: 0, jointype: as_semi, sjinfo: Some(sjinfo), ..Within::SCAN };
    let matched = clauselist_selectivity(p, root, &quals, within)?;
    let plain = plain_join(&p.st[outer].relids, &p.st[inner].relids);
    let pairs =
        clauselist_selectivity(p, root, &quals, Within { sjinfo: Some(&plain), ..Within::SCAN })?;
    let count = if matched > 0.0 { (pairs * p.st[inner].rows / matched).max(1.0) } else { 1.0 };
    Ok((matched, count))
}

/// `IS_OUTER_JOIN`.
pub fn is_outer_join(jointype: JoinType) -> bool {
    matches!(
        jointype,
        JoinType::JoinLeft
            | JoinType::JoinFull
            | JoinType::JoinRight
            | JoinType::JoinAnti
            | JoinType::JoinRightAnti
    )
}

/// `calc_joinrel_size_estimate`: the rows of a join of two sides with so many rows.
pub fn join_size(
    p: &mut Planner<'_>,
    root: RootId,
    (joinrel, outer, inner): (RelId, RelId, RelId),
    (outer_rows, inner_rows): (f64, f64),
    sjinfo: &SpecialJoinInfo,
    restrictlist: &[RinfoId],
) -> SqlResult<f64> {
    let jointype = sjinfo.jointype;
    let sides = (p.st[outer].relids.clone(), p.st[inner].relids.clone());
    let (by_key, quals) = foreign_key_selectivity(p, root, &sides, sjinfo, restrictlist)?;
    let relids = p.st[joinrel].relids.clone();
    let (pushed, own): (Vec<_>, Vec<_>) = quals
        .into_iter()
        .partition(|r| is_outer_join(jointype) && p.st[*r].is_pushed_down_in(&relids));
    let within = Within { var_relid: 0, jointype, sjinfo: Some(sjinfo), ..Within::SCAN };
    let own = clauselist_selectivity(p, root, &own, within)?;
    // Those of after the join apply also to the rows without pairs.
    let after = clauselist_selectivity(p, root, &pushed, within)?;
    let all = outer_rows * inner_rows * by_key * own;
    Ok(clamp_row_est(match jointype {
        JoinType::JoinInner => all,
        JoinType::JoinLeft => all.max(outer_rows) * after,
        JoinType::JoinFull => all.max(outer_rows).max(inner_rows) * after,
        JoinType::JoinSemi => outer_rows * by_key * own,
        JoinType::JoinAnti => outer_rows * (1.0 - by_key * own) * after,
        other => return Err(SqlError::internal(format!("unrecognized join type: {other:?}"))),
    }))
}

/// `get_foreign_key_join_selectivity`: what the conditions that are a foreign key keep, and the ones that are left.
fn foreign_key_selectivity(
    p: &mut Planner<'_>,
    root: RootId,
    (outer, inner): &(Relids, Relids),
    sjinfo: &SpecialJoinInfo,
    restrictlist: &[RinfoId],
) -> SqlResult<(f64, Vec<RinfoId>)> {
    let mut part = 1.0;
    let mut left = restrictlist.to_vec();
    let semi = matches!(sjinfo.jointype, JoinType::JoinSemi | JoinType::JoinAnti);
    for key in p.st[root].fkey_list.clone() {
        let has = |side: &Relids, relid: i32| side.contains(relid as usize);
        let ref_is_outer = if has(outer, key.con_relid) && has(inner, key.ref_relid) {
            false
        } else if has(outer, key.ref_relid) && has(inner, key.con_relid) {
            true
        } else {
            continue;
        };
        // Other joins would change how many rows of the referenced table have a pair.
        if semi && (ref_is_outer || inner.len() != 1) {
            continue;
        }
        let of_key = |rinfo: &RinfoId| match p.st[*rinfo].parent_ec {
            Some(ec) => key.columns.iter().any(|c| c.eclass.is_some_and(|(e, _)| e == ec)),
            None => key.columns.iter().any(|c| c.rinfos.contains(rinfo)),
        };
        let (removed, kept): (Vec<_>, Vec<_>) = left.iter().copied().partition(|r| of_key(r));
        // Every column has to be there, less the ones that are a constant in both tables.
        if removed.is_empty() || removed.len() != key.matched_ec - key.const_ec + key.matched_ri {
            left = kept.into_iter().chain(removed).collect();
            continue;
        }
        left = kept;
        let referenced = &p.st[p.st[root].base_rel(key.ref_relid)?];
        let tuples = referenced.tuples.max(1.0);
        part *= if semi { referenced.rows / tuples } else { 1.0 / tuples };
        for (ec, em) in key.columns.iter().filter_map(|c| c.eclass) {
            if !p.st[ec].has_const {
                continue;
            }
            // The condition with the constant is counted in its table and in the key.
            if let Some(rinfo) = super::ec_join::clause_with_constant(p.st, ec, em) {
                let within = Within {
                    var_relid: 0,
                    jointype: sjinfo.jointype,
                    sjinfo: Some(sjinfo),
                    ..Within::SCAN
                };
                let known = clauselist_selectivity(p, root, &[rinfo], within)?;
                if known > 0.0 {
                    part /= known;
                }
            }
        }
    }
    Ok((part.clamp(0.0, 1.0), left))
}
