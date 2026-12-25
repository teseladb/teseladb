//! Translated from optimizer/path/allpaths.c of the reference (see NOTICE): the paths of the relations of the `FROM`.

use teseladb_rel_core::ids::pg_class;
use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_rel_nodes::{JoinType, RTEKind};

use super::append::{set_append_paths, set_append_size};
use super::clausesel::{Within, clauselist_selectivity};
use super::eager;
use super::functions::set_function_size;
use super::index::{check_index_predicates, create_index_paths};
use super::joinrels::make_rel_from_joinlist;
use super::make::{
    dummy, named_rows_scan, offer, result_scan, seqscan, set_cheapest, table_function_scan,
    values_scan,
};
use super::sample::{set_sample_paths, set_sample_size};
use super::subquery::{set_cte_paths, set_function_paths, set_subquery_paths};
use super::tid::create_tid_paths;
use crate::distributed::{gather::generate_useful, partial, remote};
use crate::foreign;
use crate::info::clause::SpecialJoinInfo;
use crate::info::path::PathKind;
use crate::info::rel::RelKind;
use crate::info::{Planner, RelId, RootId, State};
use crate::plan::deconstruct::JoinList;
use crate::selfuncs::clamp_row_est;
use crate::util::exclude::is_excluded;
use crate::util::restrict::rinfos_cost;
use crate::util::width::set_rel_width;

/// `make_one_rel`: the relation of all the `FROM`, with its paths.
pub fn make_one_rel(p: &mut Planner<'_>, root: RootId, joinlist: &JoinList) -> SqlResult<RelId> {
    let rels: Vec<_> = p.st[root].base_rels().filter(|r| p.st[*r].kind == RelKind::Base).collect();
    for rel in rels.iter().copied() {
        // With a semijoin or an antijoin a path with parameters may be worth it for its first row.
        let alone = p.st[rel].relids.clone();
        let of = |sj: &SpecialJoinInfo| {
            matches!(sj.jointype, JoinType::JoinSemi | JoinType::JoinAnti)
                && sj.syn_righthand == alone
        };
        let semi = p.st[root].join_info_list.iter().any(|id| of(&p.st[*id]));
        p.st[rel].consider_param_startup |= semi;
    }
    for rel in rels.iter().copied() {
        partial::consider(p, root, rel)?;
        set_size(p, root, rel)?;
    }
    eager::group_base_rels(p, root)?;
    let with_rows = rels.iter().copied().filter(|r| !is_dummy(p.st, *r));
    let with_rows: Vec<_> = with_rows.collect();
    let all = p.st[root].base_rels().filter(|r| !is_dummy(p.st, *r));
    let pages = all.map(|r| p.st[r].pages).sum();
    p.st[root].total_table_pages = pages;
    for rel in with_rows {
        set_paths(p, root, rel)?;
    }
    make_rel_from_joinlist(p, root, joinlist)
}

/// `is_dummy_rel`: whether it is known that a relation has no rows.
pub fn is_dummy(st: &State, rel: RelId) -> bool {
    let mut path = st[rel].pathlist.first().copied();
    while let Some(id) = path {
        match st[id].kind {
            PathKind::Projection { subpath, .. } | PathKind::ProjectSet { subpath } => {
                path = Some(subpath);
            }
            _ => return st[id].is_dummy_append(),
        }
    }
    false
}

/// `set_rel_size`.
pub(super) fn set_size(p: &mut Planner<'_>, root: RootId, rel: RelId) -> SqlResult<()> {
    // The children were looked at with their parent.
    if p.st[rel].kind == RelKind::Base && is_excluded(p, root, rel)? {
        return set_dummy(p, rel);
    }
    let rte = p.st[root].rte(p.st[rel].relid)?;
    if rte.inh {
        return set_append_size(p, root, rel);
    }
    match rte.rtekind {
        RTEKind::RteRelation if rte.relkind == pg_class::RELKIND_PARTITIONED_TABLE => {
            // It has no partitions.
            return set_dummy(p, rel);
        }
        RTEKind::RteRelation if rte.relkind == pg_class::RELKIND_FOREIGN_TABLE => {
            return foreign::set_size(p, root, rel);
        }
        RTEKind::RteRelation if rte.tablesample.is_some() => {
            check_index_predicates(p, root, rel)?;
            set_sample_size(p, root, rel)?;
        }
        RTEKind::RteRelation => check_index_predicates(p, root, rel)?,
        RTEKind::RteValues => {
            let rows = rte.values_lists.len() as f64;
            p.st[rel].tuples = rows;
        }
        // `set_tablefunc_size_estimates`: nothing is known of what it gives.
        RTEKind::RteTablefunc => p.st[rel].tuples = 100.0,
        RTEKind::RteResult => p.st[rel].tuples = 1.0,
        RTEKind::RteSubquery => return set_subquery_paths(p, root, rel),
        RTEKind::RteCte => return set_cte_paths(p, root, rel),
        RTEKind::RteFunction => return set_function_size(p, root, rel),
        // `set_namedtuplestore_size_estimates`.
        RTEKind::RteNamedtuplestore => {
            let rows = if rte.enrtuples < 0.0 { 1000.0 } else { rte.enrtuples };
            p.st[rel].tuples = rows;
        }
        kind => {
            return Err(SqlError::internal(format!("unexpected rtekind: {}", kind as i32)));
        }
    }
    set_baserel_size(p, root, rel)
}

/// `set_dummy_rel_pathlist`.
pub(crate) fn set_dummy(p: &mut Planner<'_>, rel: RelId) -> SqlResult<()> {
    p.st[rel].rows = 0.0;
    std::rc::Rc::make_mut(&mut p.st[rel].reltarget).width = 0;
    p.st[rel].pathlist.clear();
    let path = dummy(p, rel);
    offer(p.st, path);
    set_cheapest(p.st, rel)
}

/// `set_baserel_size_estimates`.
pub(super) fn set_baserel_size(p: &mut Planner<'_>, root: RootId, rel: RelId) -> SqlResult<()> {
    let conditions = p.st[rel].baserestrictinfo.clone();
    let part = clauselist_selectivity(p, root, &conditions, Within::SCAN)?;
    p.st[rel].rows = clamp_row_est(p.st[rel].tuples * part);
    p.st[rel].baserestrictcost = rinfos_cost(p, root, &conditions)?;
    set_rel_width(p, root, rel)
}

/// `set_rel_pathlist`.
pub(super) fn set_paths(p: &mut Planner<'_>, root: RootId, rel: RelId) -> SqlResult<()> {
    if is_dummy(p.st, rel) {
        return Ok(());
    }
    if p.st[root].rte(p.st[rel].relid)?.inh {
        set_append_paths(p, root, rel)?;
    } else {
        set_plain_paths(p, root, rel)?;
    }
    // Those of a child are put together first.
    if p.st[rel].kind == RelKind::Base && p.st[rel].relids != p.st[root].all_query_rels {
        generate_useful(p, root, rel, false)?;
    }
    set_cheapest(p.st, rel)?;
    eager::set_grouped_paths(p, root, rel)
}

fn set_plain_paths(p: &mut Planner<'_>, root: RootId, rel: RelId) -> SqlResult<()> {
    match p.st[rel].rtekind {
        // They have them since their size was looked for.
        RTEKind::RteSubquery | RTEKind::RteCte => return Ok(()),
        RTEKind::RteFunction => return set_function_paths(p, root, rel),
        RTEKind::RteValues => {
            let path = values_scan(p, root, rel)?;
            offer(p.st, path);
            return Ok(());
        }
        RTEKind::RteTablefunc => {
            let path = table_function_scan(p, root, rel)?;
            offer(p.st, path);
            return Ok(());
        }
        RTEKind::RteNamedtuplestore => {
            let path = named_rows_scan(p, root, rel)?;
            offer(p.st, path);
            return Ok(());
        }
        RTEKind::RteResult => {
            let outer = p.st[rel].lateral_relids.clone();
            let path = result_scan(p, root, rel, &outer)?;
            offer(p.st, path);
            return Ok(());
        }
        _ => {}
    }
    if p.st[rel].wrapper.is_some() {
        return foreign::set_paths(p, root, rel);
    }
    if p.st[root].rte(p.st[rel].relid)?.tablesample.is_some() {
        return set_sample_paths(p, root, rel);
    }
    if create_tid_paths(p, root, rel)? {
        return Ok(());
    }
    let outer = p.st[rel].lateral_relids.clone();
    let path = seqscan(p, root, rel, &outer)?;
    offer(p.st, path);
    let sent = remote::offer_table(p, root, rel)?;
    partial::offer_table(p, root, rel, sent)?;
    create_index_paths(p, root, rel)
}
