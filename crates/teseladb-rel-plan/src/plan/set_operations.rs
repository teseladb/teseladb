//! Translated from optimizer/prep/prepunion.c of the reference (see NOTICE): `UNION`, `INTERSECT`, `EXCEPT` and the queries of
//! `WITH RECURSIVE`. The queries they are made of are planned apart, and here their rows are put together.
//!
//! A `UNION ALL` that is the whole of a query does not come here: `prep/subqueries.rs` makes it a table with children.

use std::rc::Rc;

use teseladb_rel_core::{Oid, SqlError, SqlResult};
use teseladb_rel_nodes::{
    AggStrategy, CoercionForm, Node, Query, RelabelType, SetOpCmd, SetOpStrategy, SetOperation,
    SetOperationStmt, TargetEntry,
};
use teseladb_rel_parse::analyze::coerce::coerce_to_common_type;
use teseladb_rel_parse::analyze::state::ParseState;

use super::grouping::{is_hashable, is_sortable, not_implemented};
use super::planner::{Level, choose_plan_name, path_target, subquery_planner};
use crate::distributed::append::gather_union;
use crate::distributed::gather::apply_projection;
use crate::distributed::partial;
use crate::info::clause::PathKey;
use crate::info::rel::{RelKind, UpperRel};
use crate::info::target::{PathTarget, entry, make_entry};
use crate::info::{PathId, Planner, RelId, Relids, RootId};
use crate::path::all::is_dummy;
use crate::path::append::{Parts, append, merge_append};
use crate::path::equivclass::add_set_operation_equivalences;
use crate::path::group::{Grouping, aggregate, unique};
use crate::path::joinrels::mark_dummy;
use crate::path::keys::{group_clause, pathkeys_contained_in, pathkeys_for_sortclauses};
use crate::path::make::{self, offer, set_cheapest};
use crate::path::merge_keys::cheapest_for_keys;
use crate::path::ordered::ordered;
use crate::path::set_operation::{recursive_union, set_operation};
use crate::path::subquery::{set_subquery_size, subquery_pathkeys, subquery_scan};
use crate::prep::agg::AggCosts;
use crate::selfuncs::groups::estimate_num_groups;
use crate::util::expr::{apply_relabel_type, expr_collation, expr_type, expr_typmod};
use crate::util::make::column_var;
use crate::util::relnode::{build_simple_rel, fetch_upper_rel};

/// What a part of a set operation gives.
struct Made {
    rel: RelId,
    tlist: Vec<Node>,
    /// Whether its columns are those of its query, as they are.
    is_trivial: bool,
}

/// The types and the collations of the columns of an operation.
#[derive(Clone, Copy)]
struct Columns<'a> {
    types: &'a [Node],
    collations: &'a [Node],
}

impl<'a> Columns<'a> {
    fn of(operation: &'a SetOperationStmt) -> Columns<'a> {
        Columns { types: &operation.col_types, collations: &operation.col_collations }
    }

    fn iter(self) -> impl Iterator<Item = (Oid, Oid)> + 'a {
        let oid = |node: &Node| if let Node::OidItem(oid) = node { *oid } else { Oid::INVALID };
        self.types.iter().zip(self.collations).map(move |(of, by)| (oid(of), oid(by)))
    }
}

fn missing() -> SqlError {
    SqlError::internal("a set operation without one of its queries")
}

fn side(node: &Option<Node>) -> SqlResult<&Node> {
    node.as_ref().ok_or_else(missing)
}

/// `plan_set_operations`: the paths of the set operations of a query; its `processed_tlist` is what comes out.
pub(super) fn plan_set_operations(p: &mut Planner<'_>, root: RootId) -> SqlResult<RelId> {
    let Some(Node::SetOperationStmt(top)) = p.st[root].parse.set_operations.clone() else {
        return Err(missing());
    };
    p.st[root].ec_merging_done = true;
    let mut first = side(&top.larg)?;
    while let Node::SetOperationStmt(operation) = first {
        first = side(&operation.larg)?;
    }
    let Node::RangeTblRef(first) = first else { return Err(missing()) };
    let query = p.st[root].rte(first.rtindex)?.subquery.as_ref();
    let names = query.ok_or_else(missing)?.target_list.clone();
    let made = if p.st[root].has_recursion {
        recursion(p, root, &top, &names)?
    } else {
        let node = Node::SetOperationStmt(top.clone());
        recurse(p, root, &node, None, Columns::of(&top), &names)?
    };
    p.st[root].processed_tlist = made.tlist;
    Ok(made.rel)
}

/// `recurse_set_operations`. `parent` is the operation that may want the rows in order.
fn recurse(
    p: &mut Planner<'_>,
    root: RootId,
    node: &Node,
    parent: Option<&SetOperationStmt>,
    columns: Columns<'_>,
    names: &[Node],
) -> SqlResult<Made> {
    p.s.check_stack()?;
    let operation = match node {
        Node::RangeTblRef(part) => return query(p, root, part.rtindex, parent, columns, names),
        Node::SetOperationStmt(operation) => operation,
        other => {
            return Err(SqlError::internal(format!("unrecognized node type: {}", other.tag())));
        }
    };
    let (rel, mut tlist) = if operation.op == SetOperation::SetopUnion {
        union(p, root, operation, names)?
    } else {
        not_union(p, root, operation, names)?
    };
    let mut is_trivial = true;
    if !has_columns(p, &tlist, columns)? {
        (tlist, is_trivial) = setop_tlist(p, columns, None, &tlist, names)?;
        let target = path_target(p, root, &tlist)?;
        let mut paths = Vec::new();
        for id in p.st[rel].pathlist.clone() {
            let parent = p.st[id].parent;
            let path = apply_projection(p, root, parent, id, target.clone())?;
            paths.push(p.st.add_path_node(path));
        }
        p.st[rel].pathlist = paths;
        let mut paths = Vec::new();
        for id in p.st[rel].partial_pathlist.clone() {
            let path = make::projection(p, p.st[id].parent, id, target.clone());
            paths.push(p.st.add_path_node(path));
        }
        p.st[rel].partial_pathlist = paths;
    }
    set_cheapest(p.st, rel)?;
    Ok(Made { rel, tlist, is_trivial })
}

/// The part of `recurse_set_operations` for a query.
fn query(
    p: &mut Planner<'_>,
    root: RootId,
    relid: i32,
    parent: Option<&SetOperationStmt>,
    columns: Columns<'_>,
    names: &[Node],
) -> SqlResult<Made> {
    let query = p.st[root].rte(relid)?.subquery.as_deref().cloned().ok_or_else(missing)?;
    let rel = build_simple_rel(p, root, relid, None)?;
    let level = Level {
        name: Some(choose_plan_name(&mut p.st.glob, "setop", true)),
        parent: Some(root),
        fraction: p.st[root].tuple_fraction,
        operation: parent.cloned().map(Box::new),
        ..Level::default()
    };
    let subroot = subquery_planner(p, query, level)?;
    p.st[rel].subroot = Some(subroot);
    if !p.st[root].plan_params.is_empty() {
        return Err(SqlError::internal("unexpected outer reference in set operation subquery"));
    }
    let given = p.st[subroot].processed_tlist.clone();
    let (tlist, is_trivial) = setop_tlist(p, columns, Some(relid), &given, names)?;
    p.st[rel].reltarget = path_target(p, root, &tlist)?;
    Ok(Made { rel, tlist, is_trivial })
}

/// `generate_recursion_path`.
fn recursion(
    p: &mut Planner<'_>,
    root: RootId,
    operation: &SetOperationStmt,
    names: &[Node],
) -> SqlResult<Made> {
    if operation.op != SetOperation::SetopUnion {
        return Err(SqlError::internal("only UNION queries can be recursive"));
    }
    let columns = Columns::of(operation);
    let part = |p: &mut Planner<'_>, node: &Option<Node>| {
        let made = recurse(p, root, side(node)?, None, columns, names)?;
        if p.st[made.rel].kind != RelKind::Upper {
            child_paths(p, root, &made, &[])?;
        }
        let best = p.st[made.rel].cheapest_total_path.ok_or_else(missing)?;
        SqlResult::Ok((made, best))
    };
    let (start, first) = part(p, &operation.larg)?;
    p.st[root].non_recursive_path = Some(first);
    let (step, next) = part(p, &operation.rarg)?;
    p.st[root].non_recursive_path = None;
    let tlist = append_tlist(p, columns, &[&start.tlist, &step.tlist], names)?;
    let relids = p.st[start.rel].relids.union(&p.st[step.rel].relids);
    let rel = fetch_upper_rel(p.st, root, UpperRel::SetOp, &relids);
    p.st[rel].reltarget = path_target(p, root, &tlist)?;
    let (mut groups, mut count) = (Vec::new(), 0.0);
    if !operation.all {
        groups = group_list(operation, &tlist)?;
        if !is_hashable(&groups)? {
            return Err(
                not_implemented("recursive UNION").detail("All column datatypes must be hashable.")
            );
        }
        // How many times it goes round is not known.
        count = p.st[first].rows + p.st[next].rows * 10.0;
    }
    let path = recursive_union(p, root, rel, (first, next), (groups, count));
    p.st[rel].reltarget = path.target.clone();
    offer(p.st, path);
    set_cheapest(p.st, rel)?;
    Ok(Made { rel, tlist, is_trivial: true })
}

/// `build_setop_child_paths`: the paths of a query as those of its relation, also in the order that serves the operation.
/// Gives how many groups of equal rows it is thought to have.
fn child_paths(
    p: &mut Planner<'_>,
    root: RootId,
    made: &Made,
    wanted: &[PathKey],
) -> SqlResult<()> {
    let rel = made.rel;
    let subroot = p.st[rel].subroot.ok_or_else(missing)?;
    let keys = p.st[subroot].setop_pathkeys.clone();
    if !wanted.is_empty() {
        add_set_operation_equivalences(p, root, rel, &made.tlist, wanted)?;
    }
    set_subquery_size(p, root, rel, subroot)?;
    let last = fetch_upper_rel(p.st, subroot, UpperRel::Final, &Relids::new());
    p.st[rel].consider_parallel = p.st[last].consider_parallel;
    if is_dummy(p.st, last) {
        return mark_dummy(p, rel);
    }
    let cheapest = p.st[last].cheapest_total_path;
    let limit_tuples = p.st[subroot].limit_tuples;
    for id in p.st[last].pathlist.clone() {
        let mut ways = Vec::new();
        if Some(id) == cheapest {
            ways.push(id);
        }
        if !wanted.is_empty() {
            let sorted = ordered(p, subroot, last, (id, cheapest), &keys, limit_tuples)?;
            ways.extend(sorted.filter(|sorted| Some(*sorted) != cheapest));
        }
        for id in ways {
            let tlist = p.st[id].target.to_tlist();
            let of_query = p.st[id].pathkeys.clone();
            let pathkeys = subquery_pathkeys(p, root, rel, &of_query, &tlist)?;
            let path =
                subquery_scan(p, root, rel, (id, made.is_trivial), pathkeys, &Relids::new())?;
            offer(p.st, path);
        }
    }
    let partial = p.st[last].partial_pathlist.first().copied();
    if let Some(id) = partial.filter(|_| p.st[rel].consider_parallel) {
        let path = subquery_scan(p, root, rel, (id, made.is_trivial), Vec::new(), &Relids::new())?;
        partial::offer(p.st, path);
    }
    set_cheapest(p.st, rel)
}

/// How many groups of equal rows a side of an operation has.
fn count_groups(p: &mut Planner<'_>, rel: RelId) -> SqlResult<f64> {
    if p.st[rel].kind == RelKind::Upper {
        return Ok(p.st[rel].rows);
    }
    let subroot = p.st[rel].subroot.ok_or_else(missing)?;
    let best = p.st[rel].cheapest_total_path.ok_or_else(missing)?;
    let rows = p.st[best].rows;
    let query = &p.st[subroot].parse;
    let is_grouped = !query.group_clause.is_empty()
        || !query.grouping_sets.is_empty()
        || !query.distinct_clause.is_empty()
        || p.st[subroot].has_having_qual
        || query.has_aggs;
    if is_grouped {
        return Ok(rows);
    }
    let columns = query.target_list.iter().filter_map(entry).filter(|e| !e.resjunk);
    let exprs: Vec<Node> = columns.filter_map(|e| e.expr.clone()).collect();
    estimate_num_groups(p, subroot, &exprs, rows)
}

/// `generate_union_paths`.
fn union(
    p: &mut Planner<'_>,
    root: RootId,
    operation: &SetOperationStmt,
    names: &[Node],
) -> SqlResult<(RelId, Vec<Node>)> {
    let children = union_children(p, root, operation, names)?;
    let tlists: Vec<&[Node]> = children.iter().map(|made| &made.tlist[..]).collect();
    let tlist = append_tlist(p, Columns::of(operation), &tlists, names)?;
    let (mut groups, mut keys, mut in_order) = (Vec::new(), Vec::new(), false);
    if !operation.all {
        groups = group_list(operation, &tlist)?;
        in_order = is_sortable(&groups)?;
        if in_order {
            keys = pathkeys_for_sortclauses(p, root, &groups, &tlist)?;
            p.st[root].query_pathkeys = keys.clone();
        }
    }
    for made in &children {
        if p.st[made.rel].kind != RelKind::Upper {
            child_paths(p, root, made, &keys)?;
        }
    }
    let mut relids = Relids::new();
    let (mut cheapest, mut sorted) = (Vec::new(), Vec::new());
    // The partial path of each part, while all of them have one.
    let (mut is_parallel, mut shared) = (true, Some(Vec::new()));
    for made in &children {
        let rel = &p.st[made.rel];
        relids = relids.union(&rel.relids);
        if is_dummy(p.st, made.rel) {
            continue;
        }
        cheapest.push(rel.cheapest_total_path.ok_or_else(missing)?);
        if in_order {
            let found = cheapest_for_keys(p.st, &rel.pathlist, &keys, false);
            in_order = found.is_some();
            sorted.extend(found);
        }
        is_parallel &= rel.consider_parallel;
        let partial = rel.partial_pathlist.first().filter(|_| is_parallel);
        shared = shared.zip(partial).map(|(mut paths, id)| {
            paths.push(*id);
            paths
        });
    }
    let rel = fetch_upper_rel(p.st, root, UpperRel::SetOp, &relids);
    p.st[rel].reltarget = setop_target(p, root, &tlist, &cheapest)?;
    p.st[rel].consider_parallel = is_parallel;
    p.st[rel].consider_startup = p.st[root].tuple_fraction > 0.0;
    let Some(first) = cheapest.first().copied() else {
        mark_dummy(p, rel)?;
        return Ok((rel, tlist));
    };
    let is_one = cheapest.len() == 1;
    let mut path = append(p, root, rel, Parts::of(cheapest), Vec::new(), &Relids::new())?;
    path.pathkeys = Vec::new();
    p.st[rel].rows = path.rows;
    let gathered = shared.map(|paths| gather_union(p, root, rel, paths)).transpose()?;
    if operation.all {
        offer(p.st, path);
        if let Some(path) = gathered {
            offer(p.st, path);
        }
        return Ok((rel, tlist));
    }
    let mut count = path.rows;
    if is_one && p.st[p.st[first].parent].kind != RelKind::Upper {
        let exprs = p.st[first].target.exprs.clone();
        count = estimate_num_groups(p, root, &exprs, p.st[first].rows)?;
    }
    let mut inputs = vec![p.st.add_path_node(path)];
    inputs.extend(gathered.map(|path| p.st.add_path_node(path)));
    if is_hashable(&groups)? {
        let grouping = Grouping {
            strategy: AggStrategy::AggHashed,
            clause: groups.clone(),
            qual: Vec::new(),
            groups: count,
        };
        for all in inputs.iter().copied() {
            let (target, grouping) = (p.st[rel].reltarget.clone(), grouping.clone());
            let path = aggregate(p, root, rel, all, target, grouping, &AggCosts::default())?;
            offer(p.st, path);
        }
    }
    if is_sortable(&groups)? {
        for mut input in inputs {
            if !groups.is_empty() {
                let keys = pathkeys_for_sortclauses(p, root, &groups, &tlist)?;
                let path = make::sort(p, rel, input, keys, -1.0);
                input = p.st.add_path_node(path);
            }
            let path = unique(p, rel, input, p.st[input].pathkeys.len(), count);
            offer(p.st, path);
        }
    }
    if in_order && !groups.is_empty() {
        let path = merge_append(p, root, rel, Parts::of(sorted), keys)?;
        let input = p.st.add_path_node(path);
        let path = unique(p, rel, input, tlist.len(), count);
        offer(p.st, path);
    }
    Ok((rel, tlist))
}

/// `generate_nonunion_paths`: `INTERSECT` and `EXCEPT`.
fn not_union(
    p: &mut Planner<'_>,
    root: RootId,
    operation: &SetOperationStmt,
    names: &[Node],
) -> SqlResult<(RelId, Vec<Node>)> {
    let columns = Columns::of(operation);
    let is_except = operation.op == SetOperation::SetopExcept;
    // The rows of both sides are read to the end.
    let fraction = std::mem::replace(&mut p.st[root].tuple_fraction, 0.0);
    let mut left = recurse(p, root, side(&operation.larg)?, Some(operation), columns, names)?;
    let mut right = recurse(p, root, side(&operation.rarg)?, Some(operation), columns, names)?;
    let (tlist, _) = setop_tlist(p, columns, None, &left.tlist, names)?;
    let groups = group_list(operation, &tlist)?;
    let (can_sort, can_hash) = (is_sortable(&groups)?, is_hashable(&groups)?);
    if !can_sort && !can_hash {
        return Err(not_implemented(if is_except { "EXCEPT" } else { "INTERSECT" }));
    }
    let mut keys = Vec::new();
    if can_sort {
        keys = pathkeys_for_sortclauses(p, root, &groups, &tlist)?;
        p.st[root].query_pathkeys = keys.clone();
    }
    for made in [&left, &right] {
        if p.st[made.rel].kind != RelKind::Upper {
            child_paths(p, root, made, &keys)?;
        }
    }
    let (mut count, others) = (count_groups(p, left.rel)?, count_groups(p, right.rel)?);
    p.st[root].tuple_fraction = fraction;
    if !is_except && count > others {
        // The smaller side goes first.
        std::mem::swap(&mut left, &mut right);
        count = others;
    }
    let best = |p: &Planner<'_>, rel: RelId| p.st[rel].cheapest_total_path.ok_or_else(missing);
    let (first, second) = (best(p, left.rel)?, best(p, right.rel)?);
    let relids = p.st[left.rel].relids.union(&p.st[right.rel].relids);
    let rel = fetch_upper_rel(p.st, root, UpperRel::SetOp, &relids);
    let from = if is_except { &[first][..] } else { &[first, second][..] };
    p.st[rel].reltarget = setop_target(p, root, &tlist, from)?;
    let (no_left, no_right) = (is_dummy(p.st, left.rel), is_dummy(p.st, right.rel));
    if no_left || (no_right && !is_except) {
        mark_dummy(p, rel)?;
        return Ok((rel, tlist));
    }
    if no_right && operation.all {
        // Nothing is taken away.
        let mut path = append(p, root, rel, Parts::of(vec![first]), Vec::new(), &Relids::new())?;
        path.pathkeys = Vec::new();
        offer(p.st, path);
        return Ok((rel, tlist));
    }
    let (of_left, of_right) = (p.st[first].rows, p.st[second].rows);
    let rows = match (operation.all, is_except) {
        (false, _) => count,
        (true, true) => of_left,
        (true, false) => of_left.min(of_right),
    };
    p.st[rel].rows = rows;
    let cmd = match (is_except, operation.all) {
        (false, false) => SetOpCmd::SetopcmdIntersect,
        (false, true) => SetOpCmd::SetopcmdIntersectAll,
        (true, false) => SetOpCmd::SetopcmdExcept,
        (true, true) => SetOpCmd::SetopcmdExceptAll,
    };
    if can_hash {
        let how = (cmd, SetOpStrategy::SetopHashed);
        let path = set_operation(p, rel, (first, second), how, groups.clone(), (count, rows));
        offer(p.st, path);
    }
    if can_sort {
        let first = in_order(p, root, &left, first, &groups, &keys)?;
        let second = in_order(p, root, &right, second, &groups, &keys)?;
        let how = (cmd, SetOpStrategy::SetopSorted);
        let path = set_operation(p, rel, (first, second), how, groups, (count, rows));
        offer(p.st, path);
    }
    Ok((rel, tlist))
}

/// The best path of a side of an operation with its rows in the order of the columns.
fn in_order(
    p: &mut Planner<'_>,
    root: RootId,
    made: &Made,
    best: PathId,
    groups: &[Node],
    wanted: &[PathKey],
) -> SqlResult<PathId> {
    let keys = pathkeys_for_sortclauses(p, root, groups, &made.tlist)?;
    if pathkeys_contained_in(&keys, &p.st[best].pathkeys) {
        return Ok(best);
    }
    if let Some(found) = cheapest_for_keys(p.st, &p.st[made.rel].pathlist, wanted, false) {
        return Ok(found);
    }
    let path = make::sort(p, p.st[best].parent, best, keys, -1.0);
    Ok(p.st.add_path_node(path))
}

/// `plan_union_children`: the parts of a `UNION`, those of the ones inside it that can be done with it too.
fn union_children(
    p: &mut Planner<'_>,
    root: RootId,
    top: &SetOperationStmt,
    names: &[Node],
) -> SqlResult<Vec<Made>> {
    let mut pending = vec![side(&top.rarg)?, side(&top.larg)?];
    let mut made = Vec::new();
    while let Some(node) = pending.pop() {
        if let Node::SetOperationStmt(operation) = node
            && operation.op == top.op
            && (operation.all == top.all || operation.all)
            && operation.col_types == top.col_types
            && operation.col_collations == top.col_collations
        {
            pending.extend([side(&operation.rarg)?, side(&operation.larg)?]);
            continue;
        }
        let parent = (!top.all).then_some(top);
        made.push(recurse(p, root, node, parent, Columns::of(top), names)?);
    }
    Ok(made)
}

/// `tlist_same_datatypes` and `tlist_same_collations`.
fn has_columns(p: &mut Planner<'_>, tlist: &[Node], columns: Columns<'_>) -> SqlResult<bool> {
    let mut own = tlist.iter().filter_map(entry).filter_map(|e| e.expr.as_ref());
    for (of, collation) in columns.iter() {
        let Some(expr) = own.next() else { return Ok(false) };
        if expr_type(p.s, expr)? != of || expr_collation(expr)? != collation {
            return Ok(false);
        }
    }
    Ok(own.next().is_none())
}

fn numbered(expr: Node, place: usize, name: &Node) -> Node {
    let resname = entry(name).and_then(|e| e.resname.clone());
    let column = make_entry(expr, place + 1, resname, false);
    TargetEntry { ressortgroupref: place as u32 + 1, ..column }.into()
}

/// `generate_setop_tlist`: the columns of a query, or of another operation without `query`, as those of the operation. Tells
/// whether they are the same ones.
fn setop_tlist(
    p: &mut Planner<'_>,
    columns: Columns<'_>,
    query: Option<i32>,
    input: &[Node],
    names: &[Node],
) -> SqlResult<(Vec<Node>, bool)> {
    let mut tlist = Vec::with_capacity(names.len());
    let mut is_trivial = true;
    let given = input.iter().filter_map(entry);
    for (place, ((column, name), (of, collation))) in
        given.zip(names).zip(columns.iter()).enumerate()
    {
        let expr = column.expr.clone().unwrap_or_default();
        let mut expr = match expr {
            // A constant stays, so that its type can still be chosen.
            Node::Const(_) if query.is_some() => expr,
            expr => {
                let kind =
                    (expr_type(p.s, &expr)?, expr_typmod(p.s, &expr)?, expr_collation(&expr)?);
                column_var(query.unwrap_or(0), column.resno, kind)
            }
        };
        if expr_type(p.s, &expr)? != of {
            let mut state = ParseState::default();
            let context = "UNION/INTERSECT/EXCEPT";
            expr = coerce_to_common_type(p.s, &mut state, expr, of, context)?;
            is_trivial = false;
        }
        if expr_collation(&expr)? != collation {
            let to = RelabelType {
                resulttype: expr_type(p.s, &expr)?,
                resulttypmod: expr_typmod(p.s, &expr)?,
                resultcollid: collation,
                relabelformat: CoercionForm::CoerceImplicitCast,
                location: -1,
                ..RelabelType::default()
            };
            expr = apply_relabel_type(p.s, expr, to)?;
            is_trivial = false;
        }
        tlist.push(numbered(expr, place, name));
    }
    Ok((tlist, is_trivial))
}

/// `generate_append_tlist`: the columns of several parts together. One keeps its type modifier if all of them have the same.
fn append_tlist(
    p: &mut Planner<'_>,
    columns: Columns<'_>,
    inputs: &[&[Node]],
    names: &[Node],
) -> SqlResult<Vec<Node>> {
    let mut tlist = Vec::with_capacity(names.len());
    for (place, ((of, collation), name)) in columns.iter().zip(names).enumerate() {
        let mut typmod = None;
        for input in inputs {
            let expr = input.get(place).and_then(entry).and_then(|e| e.expr.as_ref());
            let expr = expr.ok_or_else(missing)?;
            let own = if expr_type(p.s, expr)? == of { expr_typmod(p.s, expr)? } else { -1 };
            typmod = Some(if typmod.is_none_or(|known| known == own) { own } else { -1 });
        }
        let var = column_var(0, place as i16 + 1, (of, typmod.unwrap_or(-1), collation));
        tlist.push(numbered(var, place, name));
    }
    Ok(tlist)
}

/// `generate_setop_grouplist`: the columns as those to group by.
fn group_list(operation: &SetOperationStmt, tlist: &[Node]) -> SqlResult<Vec<Node>> {
    let mut groups = Vec::with_capacity(tlist.len());
    for (clause, column) in operation.group_clauses.iter().zip(tlist.iter().filter_map(entry)) {
        let mut clause = group_clause(clause)?.clone();
        clause.tle_sort_group_ref = column.ressortgroupref;
        groups.push(clause.into());
    }
    Ok(groups)
}

/// `create_setop_pathtarget`: the columns of an operation, as wide as those of its parts are on average.
fn setop_target(
    p: &mut Planner<'_>,
    root: RootId,
    tlist: &[Node],
    parts: &[PathId],
) -> SqlResult<Rc<PathTarget>> {
    let mut target = path_target(p, root, tlist)?;
    let (mut rows, mut size) = (0.0, 0.0);
    for path in parts.iter().map(|id| &p.st[*id]) {
        rows += path.rows;
        size += f64::from(p.st[path.parent].reltarget.width) * path.rows;
    }
    if rows > 0.0 {
        Rc::make_mut(&mut target).width = (size / rows).round_ties_even() as i32;
    }
    Ok(target)
}

/// `postprocess_setop_tlist`: the columns that come out, with the references of the `ORDER BY` of the query.
pub(super) fn with_references(mut tlist: Vec<Node>, query: &Query) -> SqlResult<Vec<Node>> {
    let junk = || SqlError::internal("resjunk output columns are not implemented");
    let own = query.target_list.iter().filter_map(entry);
    if own.clone().any(|e| e.resjunk) || own.clone().count() != tlist.len() {
        return Err(junk());
    }
    for (node, own) in tlist.iter_mut().zip(own) {
        if let Node::TargetEntry(column) = node {
            column.ressortgroupref = own.ressortgroupref;
        }
    }
    Ok(tlist)
}
