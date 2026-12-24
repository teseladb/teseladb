//! How many rows a scan of another server gives and what it costs: `estimate_path_cost_size`.

use std::rc::Rc;

use teseladb_rel_core::remote::Tuples;
use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_rel_nodes::Node;
use teseladb_rel_plan::foreign::{ForeignCosts, ForeignPath, foreign_path};
use teseladb_rel_plan::info::clause::PathKey;
use teseladb_rel_plan::info::rel::RelKind;
use teseladb_rel_plan::info::target::PathTarget;
use teseladb_rel_plan::info::{Planner, RelId, Relids, RinfoId, RootId};
use teseladb_rel_plan::path::clausesel::{Within, clauselist_selectivity};
use teseladb_rel_plan::path::cost::{cost_sort, cpu_tuple_cost, seq_page_cost};
use teseladb_rel_plan::path::keys::pathkeys_contained_in;
use teseladb_rel_plan::path::make;
use teseladb_rel_plan::plan::grouping::exprs_of;
use teseladb_rel_plan::prep::agg::{AggCosts, agg_costs};
use teseladb_rel_plan::selfuncs::clamp_row_est;
use teseladb_rel_plan::selfuncs::groups::estimate_num_groups;
use teseladb_rel_plan::util::cost::{QualCost, cost_qual_eval, cpu_operator_cost};
use teseladb_rel_plan::util::restrict::rinfos_cost;

use super::super::connection::connection;
use super::super::deparse::classify;
use super::super::deparse::{Select, select, tlist_to_deparse};
use super::super::info::{Info, change, info};

/// How much more a scan is thought to cost when its rows come in order.
const SORT_MULTIPLIER: f64 = 1.2;
/// What the limit of a query takes from the cost, at most, for it to be left to the other server.
const LIMIT_BONUS: f64 = 0.05;

/// What a scan does after its rows are read or joined: `PgFdwPathExtraData`.
#[derive(Clone, Debug, Default)]
pub struct Extra {
    /// What it gives.
    pub target: Option<Rc<PathTarget>>,
    /// Whether it gives them in the order of the query.
    pub has_final_sort: bool,
    /// Whether it has the limit of the query.
    pub has_limit: bool,
    /// The rows wanted with those left out before them.
    pub limit_tuples: f64,
    /// The rows wanted.
    pub count: i64,
    /// The rows left out before them.
    pub offset: i64,
}

/// What is thought of a scan.
#[derive(Clone, Copy, Debug, Default)]
pub struct Estimate {
    /// The rows it gives.
    pub rows: f64,
    /// How wide they are.
    pub width: i32,
    /// The cost until the first one.
    pub startup: f64,
    /// The cost of all.
    pub total: f64,
    /// The rows that come from the other server.
    retrieved: f64,
}

impl Estimate {
    /// The same for a path with an order.
    pub fn costs(&self, pathkeys: Vec<PathKey>) -> ForeignCosts {
        ForeignCosts {
            rows: self.rows,
            disabled_nodes: 0,
            startup_cost: self.startup,
            total_cost: self.total,
            pathkeys,
        }
    }

    /// Keeps it as what is thought of the relation itself.
    pub fn keep(&self, info: &mut Info) {
        (info.rows, info.width, info.disabled_nodes) = (self.rows, self.width, 0);
        (info.startup_cost, info.total_cost) = (self.startup, self.total);
    }
}

/// The cost of looking at some expressions once for each row.
pub fn cost_of(p: &mut Planner<'_>, root: RootId, nodes: &[Node]) -> SqlResult<QualCost> {
    cost_qual_eval(p.s, Some(&mut p.st.view(root)), nodes)
}

/// Estimates a scan. `conditions` are those that depend on other relations, and `extra` what it does besides.
pub fn estimate(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    conditions: &[RinfoId],
    pathkeys: &[PathKey],
    extra: Option<&Extra>,
) -> SqlResult<Estimate> {
    let kept = info(p, rel)?;
    let mut e = if kept.use_remote_estimate {
        asked(p, root, rel, conditions, pathkeys, extra)?
    } else {
        guessed(p, root, rel, pathkeys, extra)?
    };
    if let Some((extra, target)) = extra.and_then(|e| Some((e, e.target.as_ref()?)))
        && extra.has_final_sort
        && !Rc::ptr_eq(target, &p.st[rel].reltarget)
    {
        let (old, new) = (p.st[rel].reltarget.cost, target.cost);
        e.startup += new.startup - old.startup;
        e.total += new.startup - old.startup;
        e.total += (new.per_tuple - old.per_tuple) * e.rows;
    }
    // What the joins and the steps above are worked out from, without bringing the rows.
    if pathkeys.is_empty() && conditions.is_empty() && extra.is_none() {
        change(p, rel, |info| {
            info.retrieved_rows = e.retrieved;
            (info.rel_startup_cost, info.rel_total_cost) = (e.startup, e.total);
        })?;
    }
    e.startup += kept.fdw_startup_cost;
    e.total += kept.fdw_startup_cost;
    e.total += kept.fdw_tuple_cost * e.retrieved;
    e.total += cpu_tuple_cost(p.s) * e.retrieved;
    if let Some(extra) = extra
        && !kept.use_remote_estimate
        && extra.has_limit
        && extra.limit_tuples > 0.0
        && extra.limit_tuples < kept.rows
    {
        // A limit looked at here would cost the same, and bring more rows.
        e.total -=
            (e.total - e.startup) * LIMIT_BONUS * (kept.rows - extra.limit_tuples) / kept.rows;
    }
    Ok(e)
}

/// What the other server says of the text of the scan.
fn asked(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    conditions: &[RinfoId],
    pathkeys: &[PathKey],
    extra: Option<&Extra>,
) -> SqlResult<Estimate> {
    let kept = info(p, rel)?;
    let (there, here) = classify(p, rel, conditions)?;
    let tlist = if p.st[rel].is_simple() { Vec::new() } else { tlist_to_deparse(p, rel)? };
    let conditions = there.iter().chain(&kept.remote_conds).map(|r| p.st[*r].clause.clone());
    let what = Select {
        tlist: tlist.clone(),
        conditions: conditions.collect(),
        pathkeys: pathkeys.to_vec(),
        has_final_sort: extra.is_some_and(|e| e.has_final_sort),
        has_limit: extra.is_some_and(|e| e.has_limit),
    };
    let sql = format!("EXPLAIN {}", select(p, root, rel, &what, false)?.sql);
    let user = kept.user.clone();
    let user = user.ok_or_else(|| SqlError::internal("nobody to ask the other server as"))?;
    let mut e = read(&connection(p.s, &user, false)?.rows(p.s, &sql)?)?;
    e.retrieved = e.rows;
    let within = Within { var_relid: p.st[rel].relid, ..Within::SCAN };
    let part = clauselist_selectivity(p, root, &here, within)? * kept.local_conds_sel;
    e.rows = clamp_row_est(e.rows * part);
    e.startup += kept.local_conds_cost.startup;
    e.total += kept.local_conds_cost.per_tuple * e.retrieved;
    let cost = rinfos_cost(p, root, &here)?;
    e.startup += cost.startup;
    e.total += cost.per_tuple * e.retrieved;
    let target = p.st[rel].reltarget.cost;
    e.startup += target.startup;
    e.total += target.startup;
    e.total += target.per_tuple * e.rows;
    if p.st[rel].kind == RelKind::Upper {
        // What groups the rows is worked out there.
        let cost = cost_of(p, root, &tlist)?;
        e.startup -= cost.startup;
        e.total -= cost.startup;
        e.total -= cost.per_tuple * e.rows;
    }
    Ok(e)
}

/// `get_remote_estimate`: the numbers of the first line of an `EXPLAIN`.
fn read(answer: &Tuples) -> SqlResult<Estimate> {
    let line = answer.rows.first().and_then(|row| row.first()?.as_deref()).unwrap_or_default();
    let line = String::from_utf8_lossy(line);
    let numbers = || {
        // From the end, as a name can have parentheses.
        let text = &line[line.rfind("(cost=")? + "(cost=".len()..];
        let (startup, text) = text.split_once("..")?;
        let (total, text) = text.split_once(" rows=")?;
        let (rows, text) = text.split_once(" width=")?;
        let width = text.split_once(')')?.0;
        Some(Estimate {
            rows: rows.parse().ok()?,
            width: width.parse().ok()?,
            startup: startup.parse().ok()?,
            total: total.parse().ok()?,
            retrieved: 0.0,
        })
    };
    numbers().ok_or_else(|| {
        SqlError::internal(format!("could not interpret EXPLAIN output: \"{line}\""))
    })
}

/// What is thought of it with what is known here.
fn guessed(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    pathkeys: &[PathKey],
    extra: Option<&Extra>,
) -> SqlResult<Estimate> {
    let kept = info(p, rel)?;
    // `total` is until the end what comes after the first row.
    let mut e = if kept.rel_startup_cost >= 0.0 && kept.rel_total_cost >= 0.0 {
        let mut e = Estimate {
            rows: kept.rows,
            width: kept.width,
            startup: kept.rel_startup_cost,
            total: kept.rel_total_cost - kept.rel_startup_cost,
            retrieved: kept.retrieved_rows,
        };
        if extra.is_some() && p.st[rel].kind != RelKind::Upper {
            // What was kept is of before the relation had what the query gives.
            let cost = p.st[rel].reltarget.cost;
            e.startup += cost.startup;
            e.total += cost.per_tuple * e.rows;
        }
        e
    } else if p.st[rel].is_join() {
        of_join(p, root, rel, &kept)?
    } else if p.st[rel].kind == RelKind::Upper {
        of_groups(p, root, rel, &kept)?
    } else {
        of_table(p, rel, &kept)
    };
    if !pathkeys.is_empty() {
        if p.st[rel].kind == RelKind::Upper {
            sort_groups(p, root, pathkeys, extra.map_or(-1.0, |e| e.limit_tuples), &mut e)?;
        } else {
            e.startup *= SORT_MULTIPLIER;
            e.total *= SORT_MULTIPLIER;
        }
    }
    e.total += e.startup;
    if let Some(extra) = extra.filter(|e| e.has_limit) {
        limit(p, root, rel, extra, &mut e)?;
        e.retrieved = e.rows;
    }
    Ok(e)
}

/// `adjust_limit_rows_costs`.
fn limit(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    extra: &Extra,
    e: &mut Estimate,
) -> SqlResult<()> {
    let (costs, kept) = (e.costs(Vec::new()), ForeignPath::default());
    let below = foreign_path(p, root, rel, None, costs, &Relids::new(), kept)?;
    let below = p.st.add_path_node(below);
    let limited = make::limit(p, rel, below, Default::default(), extra.offset, extra.count);
    (e.rows, e.startup, e.total) = (limited.rows, limited.startup_cost, limited.total_cost);
    Ok(())
}

/// What a scan of a table costs, as if it was read here from its start.
fn of_table(p: &Planner<'_>, rel: RelId, kept: &Info) -> Estimate {
    let r = &p.st[rel];
    let rows = r.rows;
    let conditions = r.baserestrictcost;
    let row = cpu_tuple_cost(p.s) + conditions.per_tuple;
    let cost = r.reltarget.cost;
    Estimate {
        rows,
        width: r.reltarget.width,
        retrieved: clamp_row_est(rows / kept.local_conds_sel).min(r.tuples),
        startup: conditions.startup + cost.startup,
        total: seq_page_cost(p.s) * r.pages + row * r.tuples + cost.per_tuple * rows,
    }
}

/// What a join costs: that of its sides, and that of the conditions on all the pairs of rows.
fn of_join(p: &mut Planner<'_>, root: RootId, rel: RelId, kept: &Info) -> SqlResult<Estimate> {
    let sides = kept.sides()?;
    let (inner, outer) = (info(p, sides.inner)?, info(p, sides.outer)?);
    let rows = p.st[rel].rows;
    let pairs = inner.rows * outer.rows;
    let retrieved = clamp_row_est(rows / kept.local_conds_sel).min(pairs);
    let conditions = rinfos_cost(p, root, &kept.remote_conds)?;
    let join = rinfos_cost(p, root, &kept.joinclauses)?;
    let target = p.st[rel].reltarget.clone();
    let mut startup = inner.rel_startup_cost + outer.rel_startup_cost;
    startup += join.startup;
    startup += conditions.startup;
    startup += kept.local_conds_cost.startup;
    let mut run = inner.rel_total_cost - inner.rel_startup_cost;
    run += outer.rel_total_cost - outer.rel_startup_cost;
    run += pairs * join.per_tuple;
    run += clamp_row_est(pairs * kept.joinclause_sel) * conditions.per_tuple;
    run += kept.local_conds_cost.per_tuple * retrieved;
    startup += target.cost.startup;
    run += target.cost.per_tuple * rows;
    Ok(Estimate { rows, width: target.width, startup, total: run, retrieved })
}

/// What grouping the rows costs. It is not known how the other server does it: all that can be done before the first row
/// counts as such.
fn of_groups(p: &mut Planner<'_>, root: RootId, rel: RelId, kept: &Info) -> SqlResult<Estimate> {
    let input = kept.outer()?;
    let below = info(p, input)?;
    let input_rows = below.rows;
    let has_aggs = p.st[root].parse.has_aggs;
    let aggs = if has_aggs { agg_costs(p, root)? } else { AggCosts::default() };
    let clauses = p.st[root].processed_group_clause.clone();
    let columns = exprs_of(&clauses, &kept.grouped_tlist)?;
    let groups = estimate_num_groups(p, root, &columns, input_rows)?;
    let has_having = p.st[root].has_having_qual;
    let (mut rows, mut retrieved) = (groups, groups);
    if has_having {
        let part = clauselist_selectivity(p, root, &kept.remote_conds, Within::SCAN)?;
        retrieved = clamp_row_est(groups * part);
        rows = clamp_row_est(retrieved * kept.local_conds_sel);
    }
    let from = p.st[input].reltarget.cost;
    let target = p.st[rel].reltarget.clone();
    let mut startup = below.rel_startup_cost;
    startup += from.startup;
    startup += aggs.transition.startup;
    startup += aggs.transition.per_tuple * input_rows;
    startup += aggs.last.startup;
    startup += cpu_operator_cost(p.s) * clauses.len() as f64 * input_rows;
    let mut run = below.rel_total_cost - below.rel_startup_cost;
    run += from.per_tuple * input_rows;
    run += aggs.last.per_tuple * groups;
    run += cpu_tuple_cost(p.s) * groups;
    if has_having {
        let there = rinfos_cost(p, root, &kept.remote_conds)?;
        startup += there.startup;
        run += there.per_tuple * groups;
        startup += kept.local_conds_cost.startup;
        run += kept.local_conds_cost.per_tuple * retrieved;
    }
    startup += target.cost.startup;
    run += target.cost.per_tuple * rows;
    Ok(Estimate { rows, width: target.width, startup, total: run, retrieved })
}

/// `adjust_foreign_grouping_path_cost`: what the order of the groups adds.
fn sort_groups(
    p: &Planner<'_>,
    root: RootId,
    pathkeys: &[PathKey],
    limit_tuples: f64,
    e: &mut Estimate,
) -> SqlResult<()> {
    let r = &p.st[root];
    let is_sortable = |c: &Node| match c {
        Node::SortGroupClause(c) => c.sortop.is_valid(),
        _ => false,
    };
    if r.processed_group_clause.iter().all(is_sortable)
        && pathkeys_contained_in(pathkeys, &r.group_pathkeys)
    {
        let multiplier = 1.0 + (SORT_MULTIPLIER - 1.0) * 0.25;
        e.startup *= multiplier;
        e.total *= multiplier;
        return Ok(());
    }
    let (startup, total) = cost_sort(p.s, e.startup + e.total, e.retrieved, e.width, limit_tuples);
    (e.startup, e.total) = (startup, total - startup);
    Ok(())
}
