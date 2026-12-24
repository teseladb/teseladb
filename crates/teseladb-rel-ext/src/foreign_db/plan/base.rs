//! The ways to read a table of another server: `GetForeignRelSize` and `GetForeignPaths`.

use std::rc::Rc;

use teseladb_rel_catalog::foreign::{mapping, server, table};
use teseladb_rel_core::ids::pg_opfamily;
use teseladb_rel_core::{Oid, Session, SqlResult};
use teseladb_rel_nodes::{CompareType, Node};
use teseladb_rel_plan::foreign::{ForeignPath, foreign_path};
use teseladb_rel_plan::info::clause::PathKey;
use teseladb_rel_plan::info::path::ParamPathInfo;
use teseladb_rel_plan::info::{EcId, PathId, Planner, RelId, RinfoId, RootId};
use teseladb_rel_plan::path::clausesel::{Within, clauselist_selectivity};
use teseladb_rel_plan::path::cost::BLCKSZ;
use teseladb_rel_plan::path::ec_join::{implied_for_column, useful_for_merging};
use teseladb_rel_plan::path::keys::{canonical, pathkeys_contained_in};
use teseladb_rel_plan::path::make::{offer, projection, sort};
use teseladb_rel_plan::path::merge_keys::update_classes;
use teseladb_rel_plan::selfuncs::clamp_row_est;
use teseladb_rel_plan::util::joinrel::baserel_param_info;
use teseladb_rel_plan::util::restrict::{is_movable_to, rinfos_cost};
use teseladb_rel_plan::util::var::{
    Pull, PullFlags, pull_var_clause, pull_var_clauses, pull_varattnos,
};

use super::super::deparse::{classify, find_member, is_pathkey, is_safe};
use super::super::info::{Info, change, info, keep};
use super::super::options;
use super::super::shippable::Shippable;
use super::cost::estimate;

const STARTUP_COST: f64 = 100.0;
const TUPLE_COST: f64 = 0.2;
/// How many rows come at a time.
pub const FETCH_SIZE: i32 = 100;
/// The pages a table that nobody has looked at is taken to have.
const UNKNOWN_PAGES: i32 = 10;
/// The header of a row, as the reference aligns it.
const ROW_HEADER: i32 = 24;

/// `apply_server_options` and `apply_table_options`: those of the table are over those of the server.
fn apply(
    s: &mut Session,
    info: &mut Info,
    given: &[(String, String)],
    of_server: bool,
) -> SqlResult<()> {
    for (name, value) in given {
        match name.as_str() {
            "use_remote_estimate" => {
                info.use_remote_estimate = options::boolean(name, Some(value))?;
            }
            "async_capable" => info.async_capable = options::boolean(name, Some(value))?,
            "fetch_size" => {
                info.fetch_size = options::count(s, value)?.unwrap_or(info.fetch_size);
            }
            "fdw_startup_cost" if of_server => {
                info.fdw_startup_cost = options::cost(s, value)?.unwrap_or(info.fdw_startup_cost);
            }
            "fdw_tuple_cost" if of_server => {
                info.fdw_tuple_cost = options::cost(s, value)?.unwrap_or(info.fdw_tuple_cost);
            }
            "extensions" if of_server => {
                info.shippable.extensions = options::extensions(s, value, false)?;
            }
            _ => {}
        }
    }
    Ok(())
}

/// `GetForeignRelSize`
pub fn size(p: &mut Planner<'_>, root: RootId, rel: RelId, of: Oid) -> SqlResult<()> {
    let table = table(p.s, of)?;
    let server = server(p.s, table.server)?;
    let relid = p.st[rel].relid;
    let mut kept = Info {
        is_safe: true,
        fdw_startup_cost: STARTUP_COST,
        fdw_tuple_cost: TUPLE_COST,
        fetch_size: FETCH_SIZE,
        shippable: Shippable { server: server.oid, ..Shippable::default() },
        // They are not known until the first estimate.
        retrieved_rows: -1.0,
        rel_startup_cost: -1.0,
        rel_total_cost: -1.0,
        name: relid.to_string(),
        relation_index: relid,
        ..Info::default()
    };
    apply(p.s, &mut kept, &server.options, true)?;
    apply(p.s, &mut kept, &table.options, false)?;
    if kept.use_remote_estimate {
        let user = p.st[rel].userid;
        let user = if user.is_valid() { user } else { p.s.user };
        kept.user = Some(Rc::new(mapping(p.s, user, server.oid)?));
    }
    (kept.table, kept.server) = (Some(Rc::new(table)), Some(Rc::new(server)));
    keep(p, rel, kept);

    let conditions = p.st[rel].baserestrictinfo.clone();
    let (there, here) = classify(p, rel, &conditions)?;
    let mut used = teseladb_rel_nodes::Bitmapset::new();
    let read = p.st[rel].reltarget.exprs.iter().chain(here.iter().map(|r| &p.st[*r].clause));
    for expr in read {
        pull_varattnos(expr, relid, &mut used)?;
    }
    let within = Within { var_relid: relid, ..Within::SCAN };
    let local_conds_sel = clauselist_selectivity(p, root, &here, within)?;
    let local_conds_cost = rinfos_cost(p, root, &here)?;
    change(p, rel, |info| {
        (info.remote_conds, info.local_conds, info.attrs_used) = (there, here, used);
        (info.local_conds_sel, info.local_conds_cost) = (local_conds_sel, local_conds_cost);
    })?;

    if info(p, rel)?.use_remote_estimate {
        let e = estimate(p, root, rel, &[], &[], None)?;
        change(p, rel, |info| e.keep(info))?;
        let r = &mut p.st[rel];
        r.rows = e.rows;
        Rc::make_mut(&mut r.reltarget).width = e.width;
        return Ok(());
    }
    let r = &mut p.st[rel];
    if r.tuples < 0.0 {
        r.pages = f64::from(UNKNOWN_PAGES);
        r.tuples = f64::from(UNKNOWN_PAGES * BLCKSZ as i32 / (r.reltarget.width + ROW_HEADER));
    }
    let part = clauselist_selectivity(p, root, &conditions, Within::SCAN)?;
    p.st[rel].rows = clamp_row_est(p.st[rel].tuples * part);
    let e = estimate(p, root, rel, &[], &[], None)?;
    change(p, rel, |info| e.keep(info))
}

/// `get_useful_ecs_for_relation`: the classes whose order may serve to join the relation to another.
fn useful_classes(p: &mut Planner<'_>, root: RootId, rel: RelId) -> Vec<EcId> {
    let mut found: Vec<EcId> = Vec::new();
    if p.st[rel].has_eclass_joins {
        let all = p.st[root].eq_classes.iter().copied();
        found.extend(all.filter(|ec| useful_for_merging(p.st, *ec, rel)));
    }
    let r = &p.st[rel];
    let relids = if r.is_other() { r.top_parent_relids.clone() } else { r.relids.clone() };
    for rinfo in r.joininfo.clone() {
        if p.st[rinfo].mergeopfamilies.is_empty() {
            continue;
        }
        update_classes(p.st, rinfo);
        let sides = [p.st[rinfo].right_ec, p.st[rinfo].left_ec];
        let mut sides = sides.into_iter().flatten();
        let side = sides.find(|ec| p.st[*ec].relids.overlaps(&relids));
        if let Some(ec) = side.filter(|ec| !found.contains(ec)) {
            found.push(ec);
        }
    }
    found
}

/// `get_useful_pathkeys_for_relation`: the orders worth asking for: that of the query, and those that may serve for a merge.
fn useful_orders(p: &mut Planner<'_>, root: RootId, rel: RelId) -> SqlResult<Vec<Vec<PathKey>>> {
    let mut found = Vec::new();
    let wanted = p.st[root].query_pathkeys.clone();
    let mut is_whole = !wanted.is_empty();
    for key in &wanted {
        // The rows in the order of only some of them would have to be sorted again.
        is_whole = is_whole && is_pathkey(p, rel, key)?;
    }
    change(p, rel, |info| info.order_is_safe = is_whole)?;
    if is_whole {
        found.push(wanted.clone());
    }
    let kept = info(p, rel)?;
    if !kept.use_remote_estimate {
        return Ok(found);
    }
    let known = if let [only] = wanted.as_slice() { Some(only.ec) } else { None };
    for ec in useful_classes(p, root, rel) {
        let Some(opfamily) = p.st[ec].opfamilies.first().copied() else { continue };
        if Some(ec) == known
            || !kept.shippable.has(p.s, pg_opfamily::OPERATOR_FAMILY_RELATION_ID, opfamily)?
            || find_member(p, ec, rel)?.is_none()
        {
            continue;
        }
        let key = PathKey { ec, opfamily, cmptype: CompareType::CompareLt, nulls_first: false };
        found.push(vec![canonical(p.st, root, key)?]);
    }
    Ok(found)
}

/// Makes a path that looks at a row again give what the scan needs, for a sort over it to give it too.
fn with_columns(p: &mut Planner<'_>, rel: RelId, epq: PathId) -> SqlResult<PathId> {
    let flags = PullFlags { placeholders: Pull::Recurse, ..PullFlags::default() };
    let given = p.st[epq].target.clone();
    let mut target = (*given).clone();
    target.add_new_all(pull_var_clauses(&given.exprs, flags)?);
    for rinfo in &info(p, rel)?.local_conds {
        target.add_new_all(pull_var_clause(&p.st[*rinfo].clause, flags)?);
    }
    if target.exprs.len() == given.exprs.len() {
        return Ok(epq);
    }
    let path = projection(p, rel, epq, Rc::new(target));
    Ok(p.st.add_path_node(path))
}

/// `add_paths_with_pathkeys_for_rel`. `epq` is the path that looks at a row again here, and `restrictinfo` the conditions of
/// a join.
pub fn ordered_paths(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    epq: Option<PathId>,
    restrictinfo: &[RinfoId],
) -> SqlResult<()> {
    let orders = useful_orders(p, root, rel)?;
    let epq = match epq {
        Some(epq) if !orders.is_empty() => Some(with_columns(p, rel, epq)?),
        epq => epq,
    };
    for order in orders {
        let e = estimate(p, root, rel, &[], &order, None)?;
        let outer = match epq {
            Some(epq) if !pathkeys_contained_in(&order, &p.st[epq].pathkeys) => {
                let sorted = sort(p, rel, epq, order.clone(), -1.0);
                Some(p.st.add_path_node(sorted))
            }
            epq => epq,
        };
        let kept = ForeignPath { outer, restrictinfo: restrictinfo.to_vec(), private: Vec::new() };
        let lateral = p.st[rel].lateral_relids.clone();
        let path = foreign_path(p, root, rel, None, e.costs(order), &lateral, kept)?;
        offer(p.st, path);
    }
    Ok(())
}

/// What a scan would need from outside to look there at a condition, if that serves for something.
fn outside(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    rinfo: RinfoId,
) -> SqlResult<Option<Rc<ParamPathInfo>>> {
    if !is_movable_to(&p.st[rinfo], &p.st[rel]) {
        return Ok(None);
    }
    let clause = p.st[rinfo].clause.clone();
    if !is_safe(p, rel, &clause)? {
        return Ok(None);
    }
    let mut required = p.st[rinfo].clause_relids.union(&p.st[rel].lateral_relids);
    required.remove(p.st[rel].relid as usize);
    if required.is_empty() {
        return Ok(None);
    }
    baserel_param_info(p, root, rel, &required)
}

/// Those of all the conditions that join the relation to others, once each.
fn all_outside(p: &mut Planner<'_>, root: RootId, rel: RelId) -> SqlResult<Vec<Rc<ParamPathInfo>>> {
    let mut found: Vec<Rc<ParamPathInfo>> = Vec::new();
    let mut add = |of: Option<Rc<ParamPathInfo>>| {
        found.extend(of.filter(|of| !found.iter().any(|known| Rc::ptr_eq(known, of))));
    };
    for rinfo in p.st[rel].joininfo.clone() {
        add(outside(p, root, rel, rinfo)?);
    }
    let prohibited = p.st[rel].lateral_referencers.clone();
    let mut used: Vec<Node> = Vec::new();
    while p.st[rel].has_eclass_joins {
        // The conditions of the classes, for an expression of the relation at a time.
        let mut current: Option<Node> = None;
        let clauses = implied_for_column(p, root, rel, &prohibited, &mut |p, _, em| {
            let expr = &p.st[em].expr;
            if let Some(current) = &current {
                return Ok(current == expr);
            }
            let is_new = !used.contains(expr);
            if is_new {
                current = Some(expr.clone());
            }
            Ok(is_new)
        })?;
        let Some(current) = current else { break };
        for rinfo in clauses {
            add(outside(p, root, rel, rinfo)?);
        }
        used.push(current);
    }
    Ok(found)
}

/// `GetForeignPaths`
pub fn paths(p: &mut Planner<'_>, root: RootId, rel: RelId) -> SqlResult<()> {
    let kept = info(p, rel)?;
    let costs = teseladb_rel_plan::foreign::ForeignCosts {
        rows: kept.rows,
        disabled_nodes: kept.disabled_nodes,
        startup_cost: kept.startup_cost,
        total_cost: kept.total_cost,
        pathkeys: Vec::new(),
    };
    let lateral = p.st[rel].lateral_relids.clone();
    let path = foreign_path(p, root, rel, None, costs, &lateral, ForeignPath::default())?;
    offer(p.st, path);
    ordered_paths(p, root, rel, None, &[])?;
    // Without asking the other server it is not known whether a condition is worth being sent there.
    if !kept.use_remote_estimate {
        return Ok(());
    }
    for of in all_outside(p, root, rel)? {
        let costs = estimate(p, root, rel, &of.clauses, &[], None)?.costs(Vec::new());
        let path = foreign_path(p, root, rel, None, costs, &of.req_outer, ForeignPath::default())?;
        offer(p.st, path);
    }
    Ok(())
}
