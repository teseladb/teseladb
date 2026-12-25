//! Translated from the parts of optimizer/util/pathnode.c, optimizer/path/costsize.c and executor/nodeAgg.c of the reference
//! (see NOTICE) that say what grouping costs: by a table of hashes or with the rows in order.

use std::rc::Rc;

use teseladb_rel_core::{Session, SqlResult};
use teseladb_rel_nodes::{AggSplit, AggStrategy, Node};

use super::clausesel::{Within, nodes_selectivity};
use super::cost::{
    cost_sort, cpu_tuple_cost, random_page_cost, relation_byte_size, seq_page_cost, work_mem,
};
use super::make::over;
use crate::info::path::{Path, PathKind, RollupData};
use crate::info::target::PathTarget;
use crate::info::{PathId, Planner, RelId, RootId, State};
use crate::prep::agg::AggCosts;
use crate::selfuncs::clamp_row_est;
use crate::util::cost::{cost_qual_eval, cpu_operator_cost};

const PAGE: f64 = 8192.0;

/// What is asked of a grouping.
#[derive(Clone, Debug)]
#[allow(missing_docs)]
pub struct Grouping {
    pub strategy: AggStrategy,
    pub clause: Vec<Node>,
    pub qual: Vec<Node>,
    pub groups: f64,
}

/// `create_agg_path`.
pub fn aggregate(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    subpath: PathId,
    target: Rc<PathTarget>,
    grouping: Grouping,
    costs: &AggCosts,
) -> SqlResult<Path> {
    let whole = (grouping, AggSplit::AggsplitSimple);
    aggregate_part(p, root, (rel, subpath), target, whole, costs)
}

/// The same of one of the phases of the groups.
pub fn aggregate_part(
    p: &mut Planner<'_>,
    root: RootId,
    (rel, subpath): (RelId, PathId),
    target: Rc<PathTarget>,
    (grouping, split): (Grouping, AggSplit),
    costs: &AggCosts,
) -> SqlResult<Path> {
    let Grouping { strategy, clause, qual, groups } = grouping;
    let keys = clause.len() as f64;
    let kind = PathKind::Agg {
        subpath,
        strategy,
        split,
        num_groups: groups,
        transition_space: costs.space,
        clause,
        qual: qual.clone(),
    };
    let mut path = over(p, rel, subpath, target, kind);
    if strategy == AggStrategy::AggSorted {
        path.pathkeys.truncate(p.st[root].num_groupby_pathkeys);
    } else {
        path.pathkeys.clear();
    }
    let input = Input::of(p.st, subpath);
    let cost = agg_cost(p, root, (strategy, keys, groups), costs, &qual, input)?;
    cost.give(&mut path);
    Ok(with_target(path))
}

/// What the rows that are grouped cost, and what the groups do.
#[derive(Clone, Copy)]
struct Input {
    disabled: i32,
    startup: f64,
    total: f64,
    rows: f64,
    width: i32,
}

impl Input {
    fn of(st: &State, id: PathId) -> Input {
        let path = &st[id];
        Input {
            disabled: path.disabled_nodes,
            startup: path.startup_cost,
            total: path.total_cost,
            rows: path.rows,
            width: path.target.width,
        }
    }

    fn give(self, path: &mut Path) {
        path.disabled_nodes = self.disabled;
        path.startup_cost = self.startup;
        path.total_cost = self.total;
        path.rows = self.rows;
    }
}

/// `cost_agg`.
fn agg_cost(
    p: &mut Planner<'_>,
    root: RootId,
    (strategy, keys, groups): (AggStrategy, f64, f64),
    costs: &AggCosts,
    quals: &[Node],
    input: Input,
) -> SqlResult<Input> {
    // Rows in order have to cost the same as hashes to the last bit, so both add the same things one by one and in the same
    // order. The one that gives rows sooner wins then.
    let work = |from: f64| {
        let moved = from + costs.transition.startup + costs.transition.per_tuple * input.rows;
        moved + cpu_operator_cost(p.s) * keys * input.rows + costs.last.startup
    };
    let give = |from: f64| from + costs.last.per_tuple * groups + cpu_tuple_cost(p.s) * groups;
    let mut made = Input { rows: groups, ..input };
    match strategy {
        AggStrategy::AggPlain => {
            let moved = input.total + costs.transition.startup;
            let moved = moved + costs.transition.per_tuple * input.rows;
            made.startup = moved + costs.last.startup + costs.last.per_tuple;
            made.total = made.startup + cpu_tuple_cost(p.s);
            made.rows = 1.0;
        }
        AggStrategy::AggSorted | AggStrategy::AggMixed => made.total = give(work(input.total)),
        AggStrategy::AggHashed => {
            made.startup = work(input.total);
            made.total = give(made.startup);
        }
    }
    if matches!(strategy, AggStrategy::AggHashed | AggStrategy::AggMixed) {
        made.disabled += i32::from(!p.s.guc.on("enable_hashagg", true));
        let entry = hash_entry_size(p.st[root].aggtransinfos.len(), input.width, costs.space);
        let spill = spill_cost(p.s, entry, groups, input.rows, input.width);
        made.startup += spill.0;
        made.total += spill.1;
    }
    filter_groups(p, root, &mut made, quals)?;
    Ok(made)
}

/// `estimate_hashagg_tablesize`.
pub fn agg_table_size(
    p: &Planner<'_>,
    root: RootId,
    path: PathId,
    costs: &AggCosts,
    groups: f64,
) -> f64 {
    let states = p.st[root].aggtransinfos.len();
    hash_entry_size(states, p.st[path].target.width, costs.space) * groups
}

/// `create_groupingsets_path`: the first of the chains takes the rows as they come, and each other one after it sorts them
/// again or has its tables of hashes.
pub fn grouping_sets(
    p: &mut Planner<'_>,
    root: RootId,
    (rel, subpath): (RelId, PathId),
    qual: Vec<Node>,
    (mut strategy, rollups): (AggStrategy, Vec<RollupData>),
    costs: &AggCosts,
) -> SqlResult<Path> {
    if let [only] = &rollups[..] {
        strategy = match strategy {
            AggStrategy::AggSorted if only.group_clause.is_empty() => AggStrategy::AggPlain,
            AggStrategy::AggMixed => AggStrategy::AggHashed,
            other => other,
        };
    }
    let input = Input::of(p.st, subpath);
    let keys = |rollup: &RollupData| rollup.gsets.first().map_or(0, Vec::len) as f64;
    let mut whole: Option<Input> = None;
    // The first chain that is not of hashes has the rows in its order already.
    let mut in_order = true;
    for rollup in &rollups {
        let count = (keys(rollup), rollup.num_groups);
        if let Some(all) = &mut whole {
            let mut again = Input { disabled: 0, startup: 0.0, total: 0.0, ..input };
            if !rollup.is_hashed && !in_order {
                (again.startup, again.total) = cost_sort(p.s, 0.0, input.rows, input.width, -1.0);
                again.disabled = i32::from(!p.s.guc.on("enable_sort", true));
            }
            let how =
                if rollup.is_hashed { AggStrategy::AggHashed } else { AggStrategy::AggSorted };
            let more = agg_cost(p, root, (how, count.0, count.1), costs, &qual, again)?;
            all.disabled += more.disabled;
            all.total += more.total;
            all.rows += more.rows;
        } else {
            whole = Some(agg_cost(p, root, (strategy, count.0, count.1), costs, &qual, input)?);
        }
        in_order &= rollup.is_hashed;
    }
    let has_order = strategy == AggStrategy::AggSorted && rollups.len() == 1;
    let kind =
        PathKind::GroupingSets { subpath, strategy, rollups, qual, transition_space: costs.space };
    let mut path = over(p, rel, subpath, p.st[rel].reltarget.clone(), kind);
    path.pathkeys = if has_order { p.st[root].group_pathkeys.clone() } else { Vec::new() };
    whole.unwrap_or(input).give(&mut path);
    Ok(with_target(path))
}

/// The conditions of `HAVING`.
fn filter_groups(
    p: &mut Planner<'_>,
    root: RootId,
    groups: &mut Input,
    quals: &[Node],
) -> SqlResult<()> {
    if quals.is_empty() {
        return Ok(());
    }
    let cost = cost_qual_eval(p.s, Some(&mut p.st.view(root)), quals)?;
    groups.startup += cost.startup;
    groups.total += cost.startup + groups.rows * cost.per_tuple;
    groups.rows = clamp_row_est(groups.rows * nodes_selectivity(p, root, quals, Within::SCAN)?);
    Ok(())
}

fn with_target(mut path: Path) -> Path {
    let cost = path.target.cost;
    path.startup_cost += cost.startup;
    path.total_cost += cost.startup + cost.per_tuple * path.rows;
    path
}

/// `create_group_path`: groups of rows in order, without aggregates.
pub fn group(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    subpath: PathId,
    grouping: Grouping,
) -> SqlResult<Path> {
    let Grouping { clause, qual, groups, .. } = grouping;
    let keys = clause.len() as f64;
    let target = p.st[rel].reltarget.clone();
    let mut path =
        over(p, rel, subpath, target, PathKind::Group { subpath, clause, qual: qual.clone() });
    path.param_info = None;
    let mut made = Input::of(p.st, subpath);
    made.total += cpu_operator_cost(p.s) * made.rows * keys;
    made.rows = groups;
    filter_groups(p, root, &mut made, &qual)?;
    made.give(&mut path);
    Ok(with_target(path))
}

/// `create_unique_path`: the first of each run of equal rows.
pub fn unique(p: &Planner<'_>, rel: RelId, subpath: PathId, numkeys: usize, groups: f64) -> Path {
    let target = p.st[subpath].target.clone();
    let mut path = over(p, rel, subpath, target, PathKind::Unique { subpath, numkeys });
    path.total_cost += cpu_operator_cost(p.s) * path.rows * numkeys as f64;
    path.rows = groups;
    path
}

/// `hash_agg_entry_size`: the bytes of a group in the table.
fn hash_entry_size(states: usize, width: i32, space: u64) -> f64 {
    /// The place in the table, the header of a row, that of a piece of memory and the state of an aggregate.
    const ENTRY: u64 = 16;
    const HEADER: u64 = 16;
    const CHUNK: u64 = 8;
    const STATE: u64 = 16;
    let row = (HEADER + width as u64).next_multiple_of(8);
    let kept = if space > 0 { CHUNK + space.next_power_of_two() } else { 0 };
    (ENTRY + row + states as u64 * STATE + kept) as f64
}

/// `get_hash_memory_limit`.
pub fn hash_memory_limit(s: &Session) -> f64 {
    (work_mem(s) * s.guc.real("hash_mem_multiplier", 2.0)).floor()
}

/// `hash_agg_set_limits`: the memory for the groups, how many go in it and the parts the rest is written in.
fn hash_limits(s: &Session, entry: f64, groups: f64) -> (f64, f64, f64) {
    let memory = hash_memory_limit(s);
    if groups * entry <= memory {
        return (memory, (memory / entry).floor(), 0.0);
    }
    let parts = hash_partitions(memory, entry, groups);
    // A page to read and one to write each part.
    let buffers = PAGE + PAGE * parts;
    let limit = if memory > 4.0 * buffers { memory - buffers } else { (memory * 0.75).floor() };
    let most = if limit > entry { (limit / entry).floor() } else { 1.0 };
    (limit, most, parts)
}

/// `hash_choose_num_partitions`.
fn hash_partitions(memory: f64, entry: f64, groups: f64) -> f64 {
    /// More parts than needed, so that each one goes in the memory.
    const FACTOR: f64 = 1.5;
    const LEAST: f64 = 4.0;
    const MOST: f64 = 1024.0;
    let limit = (memory * 0.25 - PAGE) / PAGE;
    let wanted = 1.0 + FACTOR * groups * entry / memory;
    let parts = wanted.min(limit).clamp(LEAST, MOST);
    (parts as u32).next_power_of_two().into()
}

/// What writing the groups that do not go in the memory adds to the first row and to the whole.
fn spill_cost(s: &Session, entry: f64, groups: f64, input: f64, width: i32) -> (f64, f64) {
    let (memory, most, parts) = hash_limits(s, entry, groups);
    let batches = (groups * entry / memory).max(groups / most).ceil().max(1.0);
    let depth = (batches.ln() / parts.max(2.0).ln()).ceil();
    let pages = relation_byte_size(input, width) / PAGE * depth * 2.0;
    let rows = depth * input * 2.0 * cpu_tuple_cost(s);
    let startup = pages * random_page_cost(s) + rows;
    (startup, startup + pages * seq_page_cost(s))
}

/// `EstimateTupleHashTableSpace`: the bytes of a table with some rows, and what is kept with each one.
pub fn tuple_table_size(rows: f64, width: i32, kept: f64) -> f64 {
    /// The bytes of a place of the table, and of the header of a row in it.
    const PLACE: f64 = 16.0;
    const HEADER: f64 = 16.0;
    const FILL: f64 = 0.9;
    let places = rows / FILL;
    if places >= f64::from(u32::MAX) + 1.0 {
        return f64::INFINITY;
    }
    let places = (places as u64).max(2).next_power_of_two();
    PLACE * places as f64 + rows * (HEADER + f64::from((width + 7) & !7) + kept)
}
