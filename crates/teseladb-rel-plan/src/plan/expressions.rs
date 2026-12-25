//! Translated from the parts of optimizer/plan/planner.c of the reference (see NOTICE) that leave the expressions of a query as
//! the planner wants them.

use super::deconstruct::quals_of;
use super::group_conflicts::having_conflicts;
use super::grouping::needs_groups;
use super::outer_params::replace_correlation_vars;
use super::subplans::process_sublinks;
use crate::info::{Planner, RootId, Seen};
use crate::prep::qual::canonicalize_qual;
use crate::util::const_fold::eval_const_expressions;
use crate::util::expr::returns_set;
use crate::util::flatten::{flatten_group_exprs, flatten_join_alias_vars};
use crate::util::make::ands_implicit;
use crate::util::manip::increment_levels;
use crate::util::saop::convert_saop_to_hashed_saop;
use crate::util::var::pull_varnos;
use crate::util::walk::{Mutate, mutate, mutate_children, mutate_query};
use teseladb_rel_core::SqlResult;
use teseladb_rel_nodes::{FromExpr, Node, Query, RTEKind, RangeTblEntry};
use teseladb_rel_parse::analyze::agg::expand_grouping_sets;

/// What an expression is, as far as it changes what is done to it: `EXPRKIND_*`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A condition.
    Qual,
    /// A column of what comes out.
    Target,
    /// What is not one of the rest, as the number of a `LIMIT`.
    Other,
    /// The rows of a `VALUES`, a table function or the arguments of a sample that use nothing of the relations before them.
    Rows,
    /// The functions of the `FROM` that use nothing of the relations before them. They were worked out already.
    Function,
}

/// `preprocess_expression`. Conditions come out as the list of those that have to hold.
pub fn preprocess(p: &mut Planner<'_>, root: RootId, node: Node, kind: Kind) -> SqlResult<Node> {
    let mut node = node;
    if p.st[root].has_join_rtes && !matches!(kind, Kind::Rows | Kind::Function) {
        let whole = p.st[root].parse.clone();
        flatten_join_alias_vars(p.s, Some(&mut p.st.view(root)), &whole, &mut node)?;
    }
    if kind != Kind::Function {
        let params = p.st.glob.bound_params.clone();
        node = eval_const_expressions(p.s, Some(&mut p.st.view(root)), params.as_ref(), node)?;
    }
    if kind == Kind::Qual {
        node = canonicalize_qual(p.s, node, false)?;
    }
    if matches!(kind, Kind::Qual | Kind::Target) {
        convert_saop_to_hashed_saop(p.s, &mut node)?;
    }
    if p.st[root].parse.has_sub_links {
        preprocess_subquery_placeholders(p, root, &mut node)?;
        process_sublinks(p, root, &mut node, kind == Kind::Qual)?;
    }
    if p.st[root].query_level > 1 {
        replace_correlation_vars(p, root, &mut node)?;
    }
    Ok(if kind == Kind::Qual { Node::List(ands_implicit(Some(node))) } else { node })
}

/// `preprocess_subquery_phvs`: works out the expressions of this level that are kept inside the subqueries.
fn preprocess_subquery_placeholders(
    p: &mut Planner<'_>,
    root: RootId,
    node: &mut Node,
) -> SqlResult<()> {
    struct Inside<'a, 'p> {
        p: &'a mut Planner<'p>,
        root: RootId,
        level: u32,
    }
    impl Mutate for Inside<'_, '_> {
        fn node(&mut self, node: &mut Node) -> SqlResult<()> {
            if let Node::PlaceHolderVar(phv) = node {
                if phv.phlevelsup > self.level {
                    return Ok(());
                }
                if self.level > 0 && phv.phlevelsup == self.level {
                    let mut expr = phv.phexpr.take().unwrap_or_default();
                    increment_levels(&mut expr, -(self.level as i32), 0)?;
                    let mut expr = preprocess(self.p, self.root, expr, Kind::Other)?;
                    increment_levels(&mut expr, self.level as i32, 0)?;
                    phv.phexpr = Some(expr);
                    return Ok(());
                }
            }
            mutate_children(node, self)
        }

        fn query(&mut self, query: &mut Query) -> SqlResult<()> {
            self.level += 1;
            let result = mutate_query(query, self, 0);
            self.level -= 1;
            result
        }
    }
    if p.st.glob.last_ph_id == 0 {
        return Ok(());
    }
    mutate(node, &mut Inside { p, root, level: 0 })
}

fn preprocess_list(
    p: &mut Planner<'_>,
    root: RootId,
    nodes: Vec<Node>,
    kind: Kind,
) -> SqlResult<Vec<Node>> {
    nodes.into_iter().map(|node| preprocess(p, root, node, kind)).collect()
}

fn preprocess_option(
    p: &mut Planner<'_>,
    root: RootId,
    node: Option<Node>,
    kind: Kind,
) -> SqlResult<Option<Node>> {
    node.map(|node| preprocess(p, root, node, kind)).transpose()
}

/// The part of `subquery_planner` that works out the expressions of the query.
pub fn preprocess_expressions(p: &mut Planner<'_>, root: RootId) -> SqlResult<()> {
    // What is not null, and what the columns of the joins stand for, is looked for in the query while the rest is worked out.
    let mut q = p.st[root].parse.clone();
    q.target_list = preprocess_list(p, root, q.target_list, Kind::Target)?;
    let mut checks = Vec::new();
    for node in q.with_check_options {
        let Node::WithCheckOption(mut check) = node else { continue };
        check.qual = preprocess_option(p, root, check.qual.take(), Kind::Qual)?;
        // One without conditions holds always.
        if matches!(&check.qual, Some(Node::List(quals)) if !quals.is_empty()) {
            checks.push(Node::WithCheckOption(check));
        }
    }
    q.with_check_options = checks;
    q.returning_list = preprocess_list(p, root, q.returning_list, Kind::Target)?;
    if let Some(from) = &mut q.jointree {
        preprocess_from(p, root, from)?;
    }
    q.having_qual = preprocess_option(p, root, q.having_qual, Kind::Qual)?;
    for node in &mut q.window_clause {
        let Node::WindowClause(wc) = node else { continue };
        wc.start_offset = preprocess_option(p, root, wc.start_offset.take(), Kind::Other)?;
        wc.end_offset = preprocess_option(p, root, wc.end_offset.take(), Kind::Other)?;
    }
    q.limit_offset = preprocess_option(p, root, q.limit_offset, Kind::Other)?;
    q.limit_count = preprocess_option(p, root, q.limit_count, Kind::Other)?;
    if let Some(conflict) = &mut q.on_conflict {
        let elems = std::mem::take(&mut conflict.arbiter_elems);
        conflict.arbiter_elems = preprocess_list(p, root, elems, Kind::Other)?;
        let given = conflict.arbiter_where.take();
        conflict.arbiter_where = preprocess_option(p, root, given, Kind::Qual)?;
        let set = std::mem::take(&mut conflict.on_conflict_set);
        conflict.on_conflict_set = preprocess_list(p, root, set, Kind::Target)?;
        let condition = conflict.on_conflict_where.take();
        conflict.on_conflict_where = preprocess_option(p, root, condition, Kind::Qual)?;
    }
    for node in &mut q.merge_action_list {
        let Node::MergeAction(action) = node else { continue };
        let given = std::mem::take(&mut action.target_list);
        action.target_list = preprocess_list(p, root, given, Kind::Target)?;
        action.qual = preprocess_option(p, root, action.qual.take(), Kind::Qual)?;
    }
    q.merge_join_condition = preprocess_option(p, root, q.merge_join_condition, Kind::Qual)?;
    let mut infos = std::mem::take(&mut p.st[root].append_rel_list);
    for info in &mut infos {
        let vars = std::mem::take(&mut info.translated_vars);
        info.translated_vars = preprocess_list(p, root, vars, Kind::Other)?;
    }
    p.st[root].append_rel_list = infos;
    for node in &mut q.rtable {
        let Node::RangeTblEntry(rte) = node else { continue };
        preprocess_entry(p, root, rte)?;
    }
    if p.st[root].has_join_rtes {
        // Nobody looks at them again.
        for node in &mut q.rtable {
            let Node::RangeTblEntry(rte) = node else { continue };
            rte.joinaliasvars = Vec::new();
        }
    }
    preprocess_having(p, root, &mut q)?;
    p.st[root].parse = q;
    Ok(())
}

/// The expressions of an entry of the range table.
fn preprocess_entry(p: &mut Planner<'_>, root: RootId, rte: &mut RangeTblEntry) -> SqlResult<()> {
    let of = |kind: Kind| if rte.lateral { Kind::Other } else { kind };
    let (rows, function) = (of(Kind::Rows), of(Kind::Function));
    match rte.rtekind {
        RTEKind::RteRelation => {
            if let Some(sample) = rte.tablesample.take() {
                let node = preprocess(p, root, Node::TableSampleClause(sample), rows)?;
                if let Node::TableSampleClause(sample) = node {
                    rte.tablesample = Some(sample);
                }
            }
        }
        RTEKind::RteTablefunc => {
            if let Some(table) = rte.tablefunc.take() {
                let node = preprocess(p, root, Node::TableFunc(table), rows)?;
                if let Node::TableFunc(table) = node {
                    rte.tablefunc = Some(table);
                }
            }
        }
        RTEKind::RteSubquery if rte.lateral => {
            // Its own expressions wait for it to be planned, but what it uses of this level is of this level.
            if let Some(query) = rte.subquery.take() {
                let mut node = Node::Query(query);
                if p.st[root].has_join_rtes {
                    let whole = p.st[root].parse.clone();
                    flatten_join_alias_vars(p.s, Some(&mut p.st.view(root)), &whole, &mut node)?;
                }
                preprocess_subquery_placeholders(p, root, &mut node)?;
                if let Node::Query(query) = node {
                    rte.subquery = Some(query);
                }
            }
        }
        RTEKind::RteFunction => {
            let functions = std::mem::take(&mut rte.functions);
            rte.functions = preprocess_list(p, root, functions, function)?;
        }
        RTEKind::RteValues => {
            let lists = std::mem::take(&mut rte.values_lists);
            rte.values_lists = preprocess_list(p, root, lists, rows)?;
        }
        RTEKind::RteGroup => {
            let groups = std::mem::take(&mut rte.groupexprs);
            rte.groupexprs = preprocess_list(p, root, groups, Kind::Other)?;
        }
        _ => {}
    }
    for quals in &mut rte.security_quals {
        *quals = preprocess(p, root, std::mem::take(quals), Kind::Qual)?;
    }
    Ok(())
}

/// `preprocess_qual_conditions`.
fn preprocess_from(p: &mut Planner<'_>, root: RootId, from: &mut FromExpr) -> SqlResult<()> {
    fn of_node(p: &mut Planner<'_>, root: RootId, node: &mut Node) -> SqlResult<()> {
        match node {
            Node::FromExpr(from) => preprocess_from(p, root, from),
            Node::JoinExpr(join) => {
                for side in join.larg.iter_mut().chain(&mut join.rarg) {
                    of_node(p, root, side)?;
                }
                join.quals = preprocess_option(p, root, join.quals.take(), Kind::Qual)?;
                Ok(())
            }
            _ => Ok(()),
        }
    }
    from.fromlist.iter_mut().try_for_each(|node| of_node(p, root, node))?;
    from.quals = preprocess_option(p, root, from.quals.take(), Kind::Qual)?;
    Ok(())
}

/// Changes the columns of the groups for what they stand for, and moves to `WHERE` the conditions of `HAVING` that do not need
/// the groups, so that fewer rows are grouped.
pub fn preprocess_having(p: &mut Planner<'_>, root: RootId, q: &mut Query) -> SqlResult<()> {
    let mut conflicts = Vec::new();
    if !q.grouping_sets.is_empty() {
        let sets = expand_grouping_sets(&q.grouping_sets, q.group_distinct, None)?;
        let list = |set: Vec<i32>| Node::List(set.into_iter().map(Node::IntItem).collect());
        q.grouping_sets = sets.unwrap_or_default().into_iter().map(list).collect();
    }
    if q.has_group_rte {
        conflicts = having_conflicts(p.s, q, p.st[root].group_rtindex)?;
        let whole = q.clone();
        for node in q.target_list.iter_mut().chain(&mut q.having_qual) {
            flatten_group_exprs(p.s, Some(&mut p.st.view(root)), &whole, node)?;
        }
        if q.has_target_sr_fs {
            // The functions could be only in the groups that nothing reads.
            q.has_target_sr_fs = false;
            for node in &q.target_list {
                q.has_target_sr_fs |= returns_set(node)?;
            }
        }
    }
    let Some(Node::List(quals)) = q.having_qual.take() else { return Ok(()) };
    let mut kept = Vec::new();
    for (i, qual) in quals.into_iter().enumerate() {
        // A column that the sets make null has no such value before them.
        let of_groups = !q.group_clause.is_empty()
            && !q.grouping_sets.is_empty()
            && pull_varnos(Some(&Seen { st: p.st, root }), &qual)?
                .contains(p.st[root].group_rtindex as usize);
        if of_groups || needs_groups(p.s, &qual)? || conflicts.get(i).copied().unwrap_or(false) {
            kept.push(qual);
            continue;
        }
        let is_empty = |set: &Node| !matches!(set, Node::List(set) if !set.is_empty());
        if q.group_clause.is_empty() || q.grouping_sets.first().is_some_and(is_empty) {
            // There is a group even without rows, so it has to look at the condition too.
            kept.push(qual.clone());
        }
        let moved = preprocess(p, root, qual, Kind::Qual)?;
        let from = q.jointree.get_or_insert_default();
        let mut quals = quals_of(from.quals.take());
        quals.extend(quals_of(Some(moved)));
        from.quals = Some(Node::List(quals));
    }
    q.having_qual = (!kept.is_empty()).then_some(Node::List(kept));
    Ok(())
}
