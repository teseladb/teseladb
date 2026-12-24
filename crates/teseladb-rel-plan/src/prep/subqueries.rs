//! Translated from `pull_up_subqueries` of optimizer/prep/prepjointree.c of the reference (see NOTICE): a simple subquery of
//! the `FROM` is a part of the query around it.

use teseladb_rel_catalog::lsyscache::type_is_rowtype;
use teseladb_rel_core::ids::pg_attribute::ATTRIBUTE_GENERATED_VIRTUAL;
use teseladb_rel_core::{Relation, SqlError, SqlResult};
use teseladb_rel_nodes::{
    Alias, AppendRelInfo, CmdType, FromExpr, JoinExpr, JoinType, Node, Query, RTEKind,
    RangeTblEntry, RangeTblRef, SetOperation, TargetEntry, Var,
};
use teseladb_rel_parse::rewrite::generation_expression;

use super::functions::preprocess_functions;
use super::jointree::{relids_in_from, relids_in_jointree, unknown};
use super::pullup::{Replacement, Wrap, nulling_rels};
use super::results::{fix_append_rels, substitute_placeholder_relids};
use super::sublinks::pull_up_sublinks;
use crate::info::{Planner, Relids, Root, RootId};
use crate::plan::planner::{preprocess_relations, replace_empty_jointree};
use crate::util::clauses::contain_volatile_functions;
use crate::util::expr::{expr_collation, expr_type, expr_typmod, returns_set};
use crate::util::flatten::flatten_join_alias_vars;
use crate::util::make::column_var;
use crate::util::manip::{
    change_var_nodes, increment_levels, increment_levels_of_rtable, offset_var_nodes,
};
use crate::util::replace::{Target, combine_range_tables, expand};
use crate::util::var::pull_varnos_of_level;

/// `pull_up_subqueries`.
pub fn pull_up_subqueries(p: &mut Planner<'_>, root: RootId) -> SqlResult<()> {
    let mut leaves = Vec::new();
    if let Some(from) = &p.st[root].parse.jointree {
        from.fromlist.iter().try_for_each(|node| find_leaves(node, &mut leaves))?;
    }
    for varno in leaves {
        // What comes in was looked at already with its subquery.
        if let Some(new) = pull_up(p, root, varno, None)? {
            let mut new = Some(new);
            if let Some(from) = &mut p.st[root].parse.jointree {
                put(&mut from.fromlist, varno, &mut new);
            }
        }
    }
    Ok(())
}

fn find_leaves(node: &Node, found: &mut Vec<i32>) -> SqlResult<()> {
    match node {
        Node::Null => Ok(()),
        Node::RangeTblRef(rel) => {
            found.push(rel.rtindex);
            Ok(())
        }
        Node::FromExpr(from) => from.fromlist.iter().try_for_each(|node| find_leaves(node, found)),
        Node::JoinExpr(join) => {
            let mut sides = join.larg.iter().chain(&join.rarg);
            sides.try_for_each(|node| find_leaves(node, found))
        }
        other => Err(unknown(other)),
    }
}

/// Puts a part of the tree in the place of a relation.
fn put<'n>(nodes: impl IntoIterator<Item = &'n mut Node>, varno: i32, new: &mut Option<Node>) {
    for node in nodes {
        match node {
            Node::RangeTblRef(rel) if rel.rtindex == varno => {
                if let Some(new) = new.take() {
                    *node = new;
                }
            }
            Node::FromExpr(from) => put(&mut from.fromlist, varno, new),
            Node::JoinExpr(join) => {
                let sides: Vec<_> = join.larg.iter_mut().chain(&mut join.rarg).collect();
                put(sides, varno, new);
            }
            _ => {}
        }
        if new.is_none() {
            return;
        }
    }
}

/// The lowest outer join over a relation.
fn lowest_outer_join<'n>(
    nodes: impl IntoIterator<Item = &'n Node>,
    varno: i32,
    lowest: Option<&'n JoinExpr>,
) -> Option<Option<&'n JoinExpr>> {
    nodes.into_iter().find_map(|node| match node {
        Node::RangeTblRef(rel) => (rel.rtindex == varno).then_some(lowest),
        Node::FromExpr(from) => lowest_outer_join(&from.fromlist, varno, lowest),
        Node::JoinExpr(join) => {
            let own = if join.jointype == JoinType::JoinInner { lowest } else { Some(&**join) };
            let sides: Vec<_> = join.larg.iter().chain(&join.rarg).collect();
            lowest_outer_join(sides, varno, own)
        }
        _ => None,
    })
}

/// The relations of the lowest outer join over one, those that a lateral reference can go to.
fn outer_join_relids(query: &Query, varno: i32) -> SqlResult<Option<Relids>> {
    let from = query.jointree.iter().flat_map(|from| &from.fromlist);
    let Some(join) = lowest_outer_join(from, varno, None).flatten() else { return Ok(None) };
    let mut relids = Relids::new();
    for side in join.larg.iter().chain(&join.rarg) {
        relids = relids.union(&relids_in_jointree(side, true, true)?);
    }
    if join.rtindex != 0 {
        relids.insert(join.rtindex as usize);
    }
    Ok(Some(relids))
}

/// `pull_up_subqueries_recurse` for a relation: the part of the tree that goes in its place, if it is another.
fn pull_up(
    p: &mut Planner<'_>,
    root: RootId,
    varno: i32,
    member: Option<usize>,
) -> SqlResult<Option<Node>> {
    p.s.check_stack()?;
    let rte = p.st[root].rte(varno)?;
    match rte.rtekind {
        RTEKind::RteSubquery => {
            let Some(subquery) = rte.subquery.clone() else {
                return Err(SqlError::internal("subquery is bogus"));
            };
            let rte = RangeTblEntry { subquery: None, ..rte.clone() };
            let outer = match member {
                Some(_) => None,
                None => outer_join_relids(&p.st[root].parse, varno)?,
            };
            if is_simple(p, &subquery, &rte, outer.as_ref())?
                && (member.is_none() || is_safe_member(&subquery))
            {
                return simple_subquery(p, root, varno, *subquery, member);
            }
            if is_simple_union_all(p, &subquery)? {
                simple_union_all(p, root, varno, &rte, *subquery)?;
            }
            Ok(None)
        }
        RTEKind::RteValues if member.is_none() => {
            if outer_join_relids(&p.st[root].parse, varno)?.is_none() {
                simple_values(p, root, varno)?;
            }
            Ok(None)
        }
        RTEKind::RteFunction => {
            constant_function(p, root, varno, member)?;
            Ok(None)
        }
        _ => Ok(None),
    }
}

/// `is_simple_subquery`. `outer` has the relations of the lowest outer join over it.
fn is_simple(
    p: &mut Planner<'_>,
    subquery: &Query,
    rte: &RangeTblEntry,
    outer: Option<&Relids>,
) -> SqlResult<bool> {
    if subquery.command_type != CmdType::CmdSelect {
        return Err(SqlError::internal("subquery is bogus"));
    }
    if subquery.set_operations.is_some()
        || subquery.has_aggs
        || subquery.has_window_funcs
        || subquery.has_target_sr_fs
        || !subquery.group_clause.is_empty()
        || !subquery.grouping_sets.is_empty()
        || subquery.having_qual.is_some()
        || !subquery.sort_clause.is_empty()
        || !subquery.distinct_clause.is_empty()
        || subquery.limit_offset.is_some()
        || subquery.limit_count.is_some()
        || subquery.has_for_update
        || !subquery.cte_list.is_empty()
        || rte.security_barrier
    {
        return Ok(false);
    }
    if rte.lateral {
        if let Some(from) = &subquery.jointree
            && from_goes_too_far(from, outer)?
        {
            return Ok(false);
        }
        if let Some(outer) = outer {
            for node in &subquery.target_list {
                if !pull_varnos_of_level(None, node, 1)?.is_subset(outer) {
                    return Ok(false);
                }
            }
        }
    }
    // What changes each time has to be worked out once for each row.
    for node in &subquery.target_list {
        if contain_volatile_functions(p.s, node)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Whether a condition uses relations of outside that are not of `safe`. All are when there is nothing in it.
fn goes_too_far(quals: Option<&Node>, safe: Option<&Relids>) -> SqlResult<bool> {
    let (Some(quals), Some(safe)) = (quals, safe) else { return Ok(false) };
    Ok(!pull_varnos_of_level(None, quals, 1)?.is_subset(safe))
}

fn from_goes_too_far(from: &FromExpr, safe: Option<&Relids>) -> SqlResult<bool> {
    for node in &from.fromlist {
        if jointree_goes_too_far(node, safe)? {
            return Ok(true);
        }
    }
    goes_too_far(from.quals.as_ref(), safe)
}

/// `jointree_contains_lateral_outer_refs`.
fn jointree_goes_too_far(node: &Node, safe: Option<&Relids>) -> SqlResult<bool> {
    match node {
        Node::Null | Node::RangeTblRef(_) => Ok(false),
        Node::FromExpr(from) => from_goes_too_far(from, safe),
        Node::JoinExpr(join) => {
            let none = Relids::new();
            // The condition of an outer join can use nothing of outside.
            let safe = if join.jointype == JoinType::JoinInner { safe } else { Some(&none) };
            for side in join.larg.iter().chain(&join.rarg) {
                if jointree_goes_too_far(side, safe)? {
                    return Ok(true);
                }
            }
            goes_too_far(join.quals.as_ref(), safe)
        }
        other => Err(unknown(other)),
    }
}

/// `is_safe_append_member`: a part of a `UNION ALL` has to be only one relation.
fn is_safe_member(subquery: &Query) -> bool {
    let Some(from) = &subquery.jointree else { return true };
    if from.fromlist.is_empty() && from.quals.is_none() {
        return true;
    }
    let mut from = &**from;
    loop {
        match &from.fromlist[..] {
            _ if from.quals.is_some() => return false,
            [Node::FromExpr(inside)] => from = inside,
            [Node::RangeTblRef(_)] => return true,
            _ => return false,
        }
    }
}

/// `flatten_join_alias_vars_in_jointree`.
fn flatten_from(
    p: &mut Planner<'_>,
    root: RootId,
    whole: &Query,
    from: &mut FromExpr,
) -> SqlResult<()> {
    fn of_node(p: &mut Planner<'_>, root: RootId, whole: &Query, node: &mut Node) -> SqlResult<()> {
        match node {
            Node::FromExpr(from) => flatten_from(p, root, whole, from),
            Node::JoinExpr(join) => {
                for side in join.larg.iter_mut().chain(&mut join.rarg) {
                    of_node(p, root, whole, side)?;
                }
                join.quals.iter_mut().try_for_each(|quals| {
                    flatten_join_alias_vars(p.s, Some(&mut p.st.view(root)), whole, quals)
                })
            }
            _ => Ok(()),
        }
    }
    from.fromlist.iter_mut().try_for_each(|node| of_node(p, root, whole, node))?;
    from.quals.iter_mut().try_for_each(|quals| {
        flatten_join_alias_vars(p.s, Some(&mut p.st.view(root)), whole, quals)
    })
}

/// A list of nodes of one type, changed as nodes.
fn change_as_nodes<T: Into<Node>>(
    items: &mut Vec<T>,
    back: fn(Node) -> Option<T>,
    mut change: impl FnMut(&mut Node) -> SqlResult<()>,
) -> SqlResult<()> {
    let mut changed = Vec::with_capacity(items.len());
    for item in items.drain(..) {
        let mut node: Node = item.into();
        change(&mut node)?;
        changed.extend(back(node));
    }
    *items = changed;
    Ok(())
}

/// What the columns of a relation stand for.
fn target_of(
    p: &mut Planner<'_>,
    varno: i32,
    rte: &RangeTblEntry,
    targetlist: Vec<Node>,
) -> SqlResult<Target> {
    let (names, fields) = expand(p.s, varno, rte)?;
    Ok(Target { lateral: rte.lateral, names, fields, targetlist, result_relation: 0 })
}

fn wrap_of(query: &Query) -> Wrap {
    // The columns of the groups have to be found by their expression.
    if query.grouping_sets.is_empty() { Wrap::Needed } else { Wrap::All }
}

/// `pull_up_simple_subquery`.
fn simple_subquery(
    p: &mut Planner<'_>,
    root: RootId,
    varno: i32,
    subquery: Query,
    member: Option<usize>,
) -> SqlResult<Option<Node>> {
    let of = &p.st[root];
    let subroot = Root {
        query_level: of.query_level,
        plan_name: of.plan_name.clone(),
        parent_root: of.parent_root,
        wt_param_id: -1,
        parse: subquery,
        ..Root::default()
    };
    let subroot = p.st.add_root(subroot);
    preprocess_relations(p, subroot)?;
    replace_empty_jointree(&mut p.st[subroot].parse);
    if p.st[subroot].parse.has_sub_links {
        pull_up_sublinks(p, subroot)?;
    }
    preprocess_functions(p, subroot)?;
    pull_up_subqueries(p, subroot)?;
    let whole = p.st[subroot].parse.clone();
    let mut subquery = std::mem::take(&mut p.st[subroot].parse);
    for node in &mut subquery.target_list {
        flatten_join_alias_vars(p.s, Some(&mut p.st.view(subroot)), &whole, node)?;
    }
    let rte = p.st[root].rte(varno)?.clone();
    if rte.lateral
        && let Some(from) = &mut subquery.jointree
    {
        flatten_from(p, subroot, &whole, from)?;
    }
    // Its own subqueries can have left it with something that cannot go up.
    let outer = match member {
        Some(_) => None,
        None => outer_join_relids(&p.st[root].parse, varno)?,
    };
    if !is_simple(p, &subquery, &rte, outer.as_ref())?
        || (member.is_some() && !is_safe_member(&subquery))
    {
        return Ok(None);
    }
    let offset = p.st[root].parse.rtable.len() as i32;
    let move_in = |node: &mut Node| {
        offset_var_nodes(node, offset, 0)?;
        increment_levels(node, -1, 1)
    };
    let mut node: Node = subquery.into();
    move_in(&mut node)?;
    let Node::Query(subquery) = node else { return Err(SqlError::internal("subquery is bogus")) };
    let mut subquery = *subquery;
    let mut appended = std::mem::take(&mut p.st[subroot].append_rel_list);
    let as_info = |node| if let Node::AppendRelInfo(info) = node { Some(*info) } else { None };
    change_as_nodes(&mut appended, as_info, move_in)?;
    let mut aliases = std::mem::take(&mut p.st[subroot].join_alias_phvs);
    let as_phv = |node| if let Node::PlaceHolderVar(phv) = node { Some(*phv) } else { None };
    change_as_nodes(&mut aliases, as_phv, move_in)?;

    let target = target_of(p, varno, &rte, std::mem::take(&mut subquery.target_list))?;
    let mut replacement = Replacement::new(varno, target, wrap_of(&p.st[root].parse));
    let from = subquery.jointree.take().unwrap_or_default();
    if rte.lateral {
        replacement.relids = relids_in_from(&from, true, true)?;
        replacement.nulling = nulling_rels(&p.st[root].parse)?;
    }
    replacement.perform(p, root, member)?;
    if rte.lateral {
        for node in &mut subquery.rtable {
            if let Node::RangeTblEntry(child) = node {
                child.lateral |= match child.rtekind {
                    RTEKind::RteRelation => child.tablesample.is_some(),
                    RTEKind::RteSubquery
                    | RTEKind::RteFunction
                    | RTEKind::RteValues
                    | RTEKind::RteTablefunc => true,
                    _ => false,
                };
            }
        }
    }
    let parse = &mut p.st[root].parse;
    combine_range_tables(parse, subquery.rtable, subquery.rteperminfos);
    parse.row_marks.extend(subquery.row_marks);
    let has_placeholders = p.st.glob.last_ph_id != 0;
    if has_placeholders || !p.st[root].append_rel_list.is_empty() {
        let relids = relids_in_from(&from, true, false)?;
        if has_placeholders {
            let mut node: Node = std::mem::take(&mut p.st[root].parse).into();
            substitute_placeholder_relids(&mut node, varno, &relids)?;
            if let Node::Query(query) = node {
                p.st[root].parse = *query;
            }
        }
        fix_append_rels(&mut p.st[root].append_rel_list, varno, &relids)?;
    }
    let r = &mut p.st[root];
    r.append_rel_list.extend(appended);
    r.join_alias_phvs.extend(aliases);
    r.rte_mut(varno)?.subquery = None;
    r.parse.has_sub_links |= subquery.has_sub_links;
    r.parse.has_row_security |= subquery.has_row_security;
    if from.quals.is_none() && from.fromlist.len() == 1 {
        return Ok(from.fromlist.into_iter().next());
    }
    Ok(Some(Node::FromExpr(from)))
}

/// `is_simple_union_all`.
fn is_simple_union_all(p: &mut Planner<'_>, subquery: &Query) -> SqlResult<bool> {
    let Some(node @ Node::SetOperationStmt(top)) = &subquery.set_operations else {
        return Ok(false);
    };
    if !subquery.sort_clause.is_empty()
        || subquery.limit_offset.is_some()
        || subquery.limit_count.is_some()
        || !subquery.row_marks.is_empty()
        || !subquery.cte_list.is_empty()
    {
        return Ok(false);
    }
    has_only_union_all(p, node, subquery, &top.col_types)
}

/// `is_simple_union_all_recurse`: whether there are only `UNION ALL`, and its parts give the types of the columns.
pub fn has_only_union_all(
    p: &mut Planner<'_>,
    node: &Node,
    query: &Query,
    types: &[Node],
) -> SqlResult<bool> {
    p.s.check_stack()?;
    match node {
        Node::RangeTblRef(rel) => {
            let entry = query.rtable.get((rel.rtindex - 1) as usize);
            let Some(Node::RangeTblEntry(rte)) = entry else { return Ok(false) };
            let Some(subquery) = &rte.subquery else { return Ok(false) };
            let mut types = types.iter();
            for node in &subquery.target_list {
                let Node::TargetEntry(entry) = node else { continue };
                if entry.resjunk {
                    continue;
                }
                let of = expr_type(p.s, entry.expr.as_ref().unwrap_or(&Node::Null))?;
                if !matches!(types.next(), Some(Node::OidItem(wanted)) if *wanted == of) {
                    return Ok(false);
                }
            }
            Ok(types.next().is_none())
        }
        Node::SetOperationStmt(op) => {
            if op.op != SetOperation::SetopUnion || !op.all {
                return Ok(false);
            }
            for side in op.larg.iter().chain(&op.rarg) {
                if !has_only_union_all(p, side, query, types)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        other => Err(unknown(other)),
    }
}

/// `pull_up_simple_union_all`: the parts are the children of the subquery.
fn simple_union_all(
    p: &mut Planner<'_>,
    root: RootId,
    varno: i32,
    rte: &RangeTblEntry,
    mut subquery: Query,
) -> SqlResult<()> {
    let offset = p.st[root].parse.rtable.len() as i32;
    let mut rtable = std::mem::take(&mut subquery.rtable);
    increment_levels_of_rtable(&mut rtable, -1, 1)?;
    if rte.lateral {
        for node in &mut rtable {
            if let Node::RangeTblEntry(child) = node {
                child.lateral = true;
            }
        }
    }
    let perminfos = std::mem::take(&mut subquery.rteperminfos);
    combine_range_tables(&mut p.st[root].parse, rtable, perminfos);
    let operations = subquery.set_operations.take().unwrap_or_default();
    add_members(p, root, &operations, varno, &subquery, offset)?;
    p.st[root].rte_mut(varno)?.inh = true;
    Ok(())
}

/// `pull_up_union_leaf_queries`.
pub fn add_members(
    p: &mut Planner<'_>,
    root: RootId,
    node: &Node,
    parent: i32,
    query: &Query,
    offset: i32,
) -> SqlResult<()> {
    match node {
        Node::RangeTblRef(rel) => {
            let child = offset + rel.rtindex;
            let mut info = AppendRelInfo {
                parent_relid: parent as u32,
                child_relid: child as u32,
                num_child_cols: query.target_list.len() as i32,
                parent_colnos: vec![0; query.target_list.len()],
                ..AppendRelInfo::default()
            };
            // `make_setop_translation_list`.
            for node in &query.target_list {
                let Node::TargetEntry(entry) = node else { continue };
                if entry.resjunk {
                    continue;
                }
                let expr = entry.expr.as_ref().unwrap_or(&Node::Null);
                info.parent_colnos[entry.resno as usize - 1] = entry.resno;
                info.translated_vars.push(
                    Var {
                        varno: child,
                        varattno: entry.resno,
                        vartype: expr_type(p.s, expr)?,
                        vartypmod: expr_typmod(p.s, expr)?,
                        varcollid: expr_collation(expr)?,
                        varnosyn: child as u32,
                        varattnosyn: entry.resno,
                        location: -1,
                        ..Var::default()
                    }
                    .into(),
                );
            }
            let member = p.st[root].append_rel_list.len();
            p.st[root].append_rel_list.push(info);
            // Its place in the tree is that of its parent.
            pull_up(p, root, child, Some(member))?;
            Ok(())
        }
        Node::SetOperationStmt(op) => {
            let mut sides = op.larg.iter().chain(&op.rarg);
            sides.try_for_each(|side| add_members(p, root, side, parent, query, offset))
        }
        other => Err(unknown(other)),
    }
}

/// `pull_up_simple_values`: a query over only one row of values is over nothing.
fn simple_values(p: &mut Planner<'_>, root: RootId, varno: i32) -> SqlResult<()> {
    let rte = p.st[root].rte(varno)?.clone();
    let [Node::List(values)] = &rte.values_lists[..] else { return Ok(()) };
    if p.st[root].parse.rtable.len() != 1 {
        return Ok(());
    }
    for value in values {
        if returns_set(value)? || contain_volatile_functions(p.s, value)? {
            return Ok(());
        }
    }
    let entries = values.iter().enumerate().map(|(i, value)| {
        let expr = Some(value.clone());
        TargetEntry { expr, resno: i as i16 + 1, ..TargetEntry::default() }.into()
    });
    let target = target_of(p, varno, &rte, entries.collect())?;
    Replacement::new(varno, target, Wrap::Needed).perform(p, root, None)?;
    let name = Alias { aliasname: Some("*RESULT*".into()), ..Alias::default() };
    let rte = RangeTblEntry {
        rtekind: RTEKind::RteResult,
        eref: Some(Box::new(name)),
        ..RangeTblEntry::default()
    };
    p.st[root].parse.rtable = vec![rte.into()];
    Ok(())
}

/// `expand_virtual_generated_columns`: the columns of a table whose value is not kept are, in the whole query, their
/// expressions.
pub fn expand_virtual_columns(
    p: &mut Planner<'_>,
    root: RootId,
    varno: i32,
    relation: &Relation,
) -> SqlResult<()> {
    let mut targetlist = Vec::with_capacity(relation.desc.attributes.len());
    for (column, resno) in relation.desc.attributes.iter().zip(1i16..) {
        let expr = if column.generated == ATTRIBUTE_GENERATED_VIRTUAL {
            let mut expr = generation_expression(p.s, relation, resno)?;
            change_var_nodes(&mut expr, 1, varno, 0)?;
            expr
        } else {
            column_var(varno, resno, (column.type_oid, column.type_mod, column.collation))
        };
        let entry = TargetEntry { expr: Some(expr), resno, ..TargetEntry::default() };
        targetlist.push(entry.into());
    }
    let rte = p.st[root].rte(varno)?.clone();
    let mut parse = std::mem::take(&mut p.st[root].parse);
    let mut target = target_of(p, varno, &rte, targetlist)?;
    target.result_relation = parse.result_relation;
    // The columns of `EXCLUDED` stay as they are, or those of the rest of the query would become them again.
    let excluded = parse.on_conflict.as_mut().map(|c| std::mem::take(&mut c.excl_rel_tlist));
    let mut replacement = Replacement::new(varno, target, wrap_of(&parse));
    let mut node: Node = parse.into();
    replacement.replace(p, root, &mut node, None)?;
    let Node::Query(mut parse) = node else { return Err(SqlError::internal("another node")) };
    if let (Some(conflict), Some(list)) = (parse.on_conflict.as_mut(), excluded) {
        conflict.excl_rel_tlist = list;
    }
    p.st[root].parse = *parse;
    Ok(())
}

/// `pull_up_constant_function`: a function that was worked out already is one row with its value.
fn constant_function(
    p: &mut Planner<'_>,
    root: RootId,
    varno: i32,
    member: Option<usize>,
) -> SqlResult<()> {
    let rte = p.st[root].rte(varno)?.clone();
    let [Node::RangeTblFunction(function)] = &rte.functions[..] else { return Ok(()) };
    let Some(value @ Node::Const(c)) = &function.funcexpr else { return Ok(()) };
    if rte.funcordinality || function.funccolcount != 1 || !function.funccolnames.is_empty() {
        return Ok(());
    }
    if type_is_rowtype(p.s, c.consttype)? {
        return Ok(());
    }
    let entry = TargetEntry { expr: Some(value.clone()), resno: 1, ..TargetEntry::default() };
    let target = target_of(p, varno, &rte, vec![entry.into()])?;
    let wrap = wrap_of(&p.st[root].parse);
    Replacement::new(varno, target, wrap).perform(p, root, member)?;
    let rte = p.st[root].rte_mut(varno)?;
    rte.rtekind = RTEKind::RteResult;
    rte.functions = Vec::new();
    rte.lateral = false;
    Ok(())
}

/// `flatten_simple_union_all`: a query that is only a `UNION ALL` is over a relation whose children are its parts.
pub fn flatten_union_all(p: &mut Planner<'_>, root: RootId) -> SqlResult<()> {
    let parse = p.st[root].parse.clone();
    let Some(top @ Node::SetOperationStmt(op)) = &parse.set_operations else { return Ok(()) };
    if p.st[root].has_recursion || !has_only_union_all(p, top, &parse, &op.col_types)? {
        return Ok(());
    }
    fn leftmost(node: &mut Node) -> Option<&mut RangeTblRef> {
        match node {
            Node::RangeTblRef(rel) => Some(rel),
            Node::SetOperationStmt(op) => op.larg.as_mut().and_then(leftmost),
            _ => None,
        }
    }
    let mut top = top.clone();
    let first = leftmost(&mut top).ok_or_else(|| SqlError::internal("a UNION without parts"))?;
    let r = &mut p.st[root];
    // The query takes the names of its first part, so that one is now the parent of a copy of itself.
    let parent = std::mem::replace(&mut first.rtindex, r.parse.rtable.len() as i32 + 1);
    let copy = r.rte(parent)?.clone();
    r.parse.rtable.push(copy.into());
    r.rte_mut(parent)?.inh = true;
    r.parse.jointree.get_or_insert_default().fromlist =
        vec![RangeTblRef { rtindex: parent }.into()];
    r.parse.set_operations = None;
    let query = p.st[root].parse.clone();
    add_members(p, root, &top, parent, &query, 0)
}
