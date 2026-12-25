//! Translated from the parts of optimizer/path/allpaths.c and costsize.c of the reference (see NOTICE) for `TABLESAMPLE`, and
//! from what each sampling method says of a table in access/tablesample/ and contrib/.

use teseladb_rel_core::{Oid, SqlError, SqlResult};
use teseladb_rel_nodes::{Node, TableSampleClause};

use super::cost::pgs;
use super::cost::{cpu_tuple_cost, disabled, page_costs, restriction_cost, scan_rows};
use super::make::{material, offer, path};
use crate::info::path::{Path, PathKind, PlainScan};
use crate::info::{Planner, RelId, Relids, RootId};
use crate::selfuncs::clamp_row_est;
use crate::util::const_fold::estimate_expression_value;
use crate::util::joinrel::baserel_param_info;

/// The rows and the milliseconds taken when nothing is known of the argument.
const DEFAULT_LIMIT: f64 = 1000.0;
/// The part of a table taken in the same case.
const DEFAULT_PART: f32 = 0.1;

/// The methods there are.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Method {
    /// Each row by itself.
    Bernoulli,
    /// Whole pages.
    System,
    /// Pages until there are some rows.
    Rows,
    /// Pages for some time.
    Time,
}

impl Method {
    /// `GetTsmRoutine`.
    fn of(p: &mut Planner<'_>, handler: Oid) -> SqlResult<Method> {
        Ok(match &*p.s.function(handler)?.source {
            "tsm_bernoulli_handler" => Method::Bernoulli,
            "tsm_system_handler" => Method::System,
            "tsm_system_rows_handler" => Method::Rows,
            "tsm_system_time_handler" => Method::Time,
            _ => {
                return Err(SqlError::internal(format!(
                    "tablesample handler function {handler} did not return a TsmRoutine struct"
                )));
            }
        })
    }
}

fn clause(p: &Planner<'_>, root: RootId, rel: RelId) -> SqlResult<TableSampleClause> {
    let sample = p.st[root].rte(p.st[rel].relid)?.tablesample.as_deref();
    sample.cloned().ok_or_else(|| SqlError::internal("a table without its sample"))
}

/// `SampleScanGetSampleSize`: the pages that are read and the rows that are taken become those of the table.
pub(super) fn set_sample_size(p: &mut Planner<'_>, root: RootId, rel: RelId) -> SqlResult<()> {
    let sample = clause(p, root, rel)?;
    let method = Method::of(p, sample.tsmhandler)?;
    let arg = sample.args.into_iter().next().unwrap_or_default();
    let params = p.st.glob.bound_params.clone();
    let known = match estimate_expression_value(p.s, params.as_ref(), arg)? {
        Node::Const(c) => c.constvalue,
        _ => None,
    };
    let (pages, tuples) = (p.st[rel].pages, p.st[rel].tuples);
    let has_size = tuples > 0.0 && pages > 0.0;
    let (pages, tuples) = match method {
        Method::Bernoulli | Method::System => {
            let percent = known.map(|v| v.as_f32()).transpose()?;
            let part = percent.filter(|v| (0.0..=100.0).contains(v)).map(|v| v / 100.0);
            let part = f64::from(part.unwrap_or(DEFAULT_PART));
            let read = if method == Method::System { clamp_row_est(pages * part) } else { pages };
            (read, clamp_row_est(tuples * part))
        }
        Method::Rows => {
            let limit = known.map(|v| v.as_i64()).transpose()?;
            let limit = limit.filter(|v| *v >= 0).map_or(DEFAULT_LIMIT, |v| v as f64);
            let taken = clamp_row_est(limit.min(tuples.trunc()));
            let read = if has_size { taken / (tuples / pages) } else { taken };
            (clamp_row_est(read.min(pages)), taken)
        }
        Method::Time => {
            let limit = known.map(|v| v.as_f64()).transpose()?;
            let limit = limit.filter(|v| *v >= 0.0).unwrap_or(DEFAULT_LIMIT);
            // The cost of a page is taken for the milliseconds it needs.
            let (page, _) = page_costs(p, p.st[rel].reltablespace)?;
            let read = if page > 0.0 { limit / page } else { limit };
            let read = clamp_row_est(read.min(pages));
            let taken = if has_size { read * (tuples / pages) } else { read };
            (read, clamp_row_est(taken.min(tuples)))
        }
    };
    (p.st[rel].pages, p.st[rel].tuples) = (pages, tuples);
    Ok(())
}

/// `set_tablesample_rel_pathlist`.
pub(super) fn set_sample_paths(p: &mut Planner<'_>, root: RootId, rel: RelId) -> SqlResult<()> {
    let handler = clause(p, root, rel)?.tsmhandler;
    let method = Method::of(p, handler)?;
    let outer = p.st[rel].lateral_relids.clone();
    let mut scan = sample_scan(p, root, rel, &outer)?;
    // One that would not give the same rows the second time is kept when a join could read it twice.
    let of = &p.st[root];
    if method == Method::Time && (of.query_level > 1 || of.all_query_rels.single().is_none()) {
        let id = p.st.add_path_node(scan);
        scan = material(p, rel, id);
    }
    offer(p.st, scan);
    Ok(())
}

/// `create_samplescan_path`.
pub(super) fn sample_scan(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    outer: &Relids,
) -> SqlResult<Path> {
    let handler = clause(p, root, rel)?.tsmhandler;
    let method = Method::of(p, handler)?;
    let mut scan = path(p, rel, p.st[rel].reltarget.clone(), PathKind::Scan(PlainScan::Sample));
    scan.param_info = baserel_param_info(p, root, rel, outer)?;
    cost_samplescan(p, root, &mut scan, method)?;
    Ok(scan)
}

/// `cost_samplescan`.
fn cost_samplescan(
    p: &mut Planner<'_>,
    root: RootId,
    path: &mut Path,
    method: Method,
) -> SqlResult<()> {
    let (pages, tuples) = (p.st[path.parent].pages, p.st[path.parent].tuples);
    path.rows = scan_rows(p.st, path);
    // Those that choose the pages go from one to another.
    let (random, sequential) = page_costs(p, p.st[path.parent].reltablespace)?;
    let page = if method == Method::Bernoulli { sequential } else { random };
    let qual = restriction_cost(p, root, path)?;
    let target = path.target.cost;
    let cpu = cpu_tuple_cost(p.s) + qual.per_tuple;
    path.disabled_nodes = disabled(p.st, path.parent, pgs::CONSIDER_NONPARTIAL);
    path.startup_cost = qual.startup + target.startup;
    path.total_cost =
        path.startup_cost + (page * pages + cpu * tuples + target.per_tuple * path.rows);
    Ok(())
}
