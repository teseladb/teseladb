//! Translated from the walkers and the mutators of nodes/nodeFuncs.c of the reference (see NOTICE).
//!
//! A walk stops at the first `true` or at the first error. A mutator changes the tree in its place. A query inside the tree
//! goes to its own method, so that who counts levels knows when it enters and leaves.

use std::ops::ControlFlow;

use teseladb_rel_core::SqlResult;
use teseladb_rel_nodes::{Flow, Node, Query, RTEKind, RangeTblEntry, Visit, Visitor, VisitorMut};

/// Leaves out the subqueries of the range table.
pub const IGNORE_RT_SUBQUERIES: u32 = 0x01;
/// Leaves out the subqueries of `WITH`.
pub const IGNORE_CTE_SUBQUERIES: u32 = 0x02;
/// Leaves out both.
pub const IGNORE_RC_SUBQUERIES: u32 = 0x03;
/// Leaves out the expressions of the columns of a join.
pub const IGNORE_JOIN_ALIASES: u32 = 0x04;
/// Leaves out the range table.
pub const IGNORE_RANGE_TABLE: u32 = 0x08;
/// Gives each entry of the range table before what it holds.
pub const EXAMINE_RTES_BEFORE: u32 = 0x10;
/// Gives each entry of the range table after what it holds.
pub const EXAMINE_RTES_AFTER: u32 = 0x20;
/// Gives the clauses that sort and group.
pub const EXAMINE_SORT_GROUP: u32 = 0x80;
/// Leaves out the expressions of `GROUP BY`.
pub const IGNORE_GROUP_EXPRS: u32 = 0x100;

/// Looks at a tree.
pub trait Walk {
    /// A node that is not a query. To go on below it, call `walk_children(node, self)`.
    fn node(&mut self, node: &Node) -> SqlResult<bool>;
    /// A query inside the tree. To go on inside it, call `walk_query(query, self, flags)`.
    fn query(&mut self, _query: &Query) -> SqlResult<bool> {
        Ok(false)
    }
}

/// Changes a tree in its place.
pub trait Mutate {
    /// A node that is not a query. To go on below it, call `mutate_children(node, self)`.
    fn node(&mut self, node: &mut Node) -> SqlResult<()>;
    /// A query inside the tree. To go on inside it, call `mutate_query(query, self, flags)`.
    fn query(&mut self, _query: &mut Query) -> SqlResult<()> {
        Ok(())
    }
}

/// Gives a node to the method it is for.
pub fn walk(node: &Node, w: &mut dyn Walk) -> SqlResult<bool> {
    match node {
        Node::Null => Ok(false),
        Node::Query(query) => w.query(query),
        node => w.node(node),
    }
}

/// Walks each node of a list.
pub fn walk_list<'a>(
    nodes: impl IntoIterator<Item = &'a Node>,
    w: &mut dyn Walk,
) -> SqlResult<bool> {
    for node in nodes {
        if walk(node, w)? {
            return Ok(true);
        }
    }
    Ok(false)
}

struct Children<'a> {
    walk: &'a mut dyn Walk,
    found: SqlResult<bool>,
}

impl Visitor for Children<'_> {
    fn node(&mut self, node: &Node) -> Flow {
        self.found = walk(node, self.walk);
        match self.found {
            Ok(false) => Flow::Continue(()),
            _ => Flow::Break(()),
        }
    }

    fn enter_query(&mut self, _: &Query) -> ControlFlow<(), bool> {
        ControlFlow::Continue(false)
    }
}

fn walk_held(held: &impl Visit, w: &mut dyn Walk) -> SqlResult<bool> {
    let mut children = Children { walk: w, found: Ok(false) };
    let _ = held.visit(&mut children);
    children.found
}

/// Walks what a node holds. A query and an entry of the range table have their own functions and hold nothing here.
pub fn walk_children(node: &Node, w: &mut dyn Walk) -> SqlResult<bool> {
    if matches!(node, Node::Query(_) | Node::RangeTblEntry(_)) {
        return Ok(false);
    }
    let mut children = Children { walk: w, found: Ok(false) };
    let _ = node.visit_children(&mut children);
    children.found
}

/// Walks the expressions of a query.
pub fn walk_query(query: &Query, w: &mut dyn Walk, flags: u32) -> SqlResult<bool> {
    let found = walk_list(&query.target_list, w)?
        || walk_list(&query.with_check_options, w)?
        || walk_held(&query.on_conflict, w)?
        || walk_list(&query.merge_action_list, w)?
        || walk_list(&query.merge_join_condition, w)?
        || walk_list(&query.returning_list, w)?
        || walk_held(&query.jointree, w)?
        || walk_list(&query.set_operations, w)?
        || walk_list(&query.having_qual, w)?
        || walk_list(&query.limit_offset, w)?
        || walk_list(&query.limit_count, w)?;
    if found {
        return Ok(true);
    }
    if flags & EXAMINE_SORT_GROUP != 0 {
        if walk_list(&query.group_clause, w)?
            || walk_list(&query.window_clause, w)?
            || walk_list(&query.sort_clause, w)?
            || walk_list(&query.distinct_clause, w)?
        {
            return Ok(true);
        }
    } else {
        for clause in &query.window_clause {
            let Node::WindowClause(clause) = clause else { continue };
            if walk_list(&clause.start_offset, w)? || walk_list(&clause.end_offset, w)? {
                return Ok(true);
            }
        }
    }
    Ok((flags & IGNORE_CTE_SUBQUERIES == 0 && walk_list(&query.cte_list, w)?)
        || (flags & IGNORE_RANGE_TABLE == 0 && walk_range_table(&query.rtable, w, flags)?))
}

/// Walks the entries of a range table.
pub fn walk_range_table(rtable: &[Node], w: &mut dyn Walk, flags: u32) -> SqlResult<bool> {
    for node in rtable {
        let Node::RangeTblEntry(entry) = node else { continue };
        if (flags & EXAMINE_RTES_BEFORE != 0 && w.node(node)?)
            || walk_entry(entry, w, flags)?
            || (flags & EXAMINE_RTES_AFTER != 0 && w.node(node)?)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn walk_entry(entry: &RangeTblEntry, w: &mut dyn Walk, flags: u32) -> SqlResult<bool> {
    let found = match entry.rtekind {
        RTEKind::RteRelation => walk_held(&entry.tablesample, w)?,
        RTEKind::RteSubquery => match &entry.subquery {
            Some(query) if flags & IGNORE_RT_SUBQUERIES == 0 => w.query(query)?,
            _ => false,
        },
        RTEKind::RteJoin => flags & IGNORE_JOIN_ALIASES == 0 && walk_list(&entry.joinaliasvars, w)?,
        RTEKind::RteFunction => walk_list(&entry.functions, w)?,
        RTEKind::RteTablefunc => walk_held(&entry.tablefunc, w)?,
        RTEKind::RteValues => walk_list(&entry.values_lists, w)?,
        RTEKind::RteCte | RTEKind::RteNamedtuplestore | RTEKind::RteResult => false,
        RTEKind::RteGroup => flags & IGNORE_GROUP_EXPRS == 0 && walk_list(&entry.groupexprs, w)?,
    };
    Ok(found || walk_list(&entry.security_quals, w)?)
}

/// Walks the inside of a query, or a node as it is, so that the levels count from what was given.
pub fn walk_query_or_expr(node: &Node, w: &mut dyn Walk, flags: u32) -> SqlResult<bool> {
    match node {
        Node::Query(query) => walk_query(query, w, flags),
        node => walk(node, w),
    }
}

/// Gives a node to the method it is for.
pub fn mutate(node: &mut Node, m: &mut dyn Mutate) -> SqlResult<()> {
    match node {
        Node::Null => Ok(()),
        Node::Query(query) => m.query(query),
        node => m.node(node),
    }
}

/// Changes each node of a list.
pub fn mutate_list<'a>(
    nodes: impl IntoIterator<Item = &'a mut Node>,
    m: &mut dyn Mutate,
) -> SqlResult<()> {
    nodes.into_iter().try_for_each(|node| mutate(node, m))
}

struct ChildrenMut<'a> {
    mutate: &'a mut dyn Mutate,
    result: SqlResult<()>,
}

impl VisitorMut for ChildrenMut<'_> {
    fn node(&mut self, node: &mut Node) -> Flow {
        self.result = mutate(node, self.mutate);
        if self.result.is_ok() { Flow::Continue(()) } else { Flow::Break(()) }
    }

    fn enter_query(&mut self, _: &mut Query) -> ControlFlow<(), bool> {
        ControlFlow::Continue(false)
    }
}

fn mutate_held(held: &mut impl Visit, m: &mut dyn Mutate) -> SqlResult<()> {
    let mut children = ChildrenMut { mutate: m, result: Ok(()) };
    let _ = held.visit_mut(&mut children);
    children.result
}

/// Changes what a node holds. A query and an entry of the range table have their own functions and hold nothing here.
pub fn mutate_children(node: &mut Node, m: &mut dyn Mutate) -> SqlResult<()> {
    if matches!(node, Node::Query(_) | Node::RangeTblEntry(_)) {
        return Ok(());
    }
    let mut children = ChildrenMut { mutate: m, result: Ok(()) };
    let _ = node.visit_children_mut(&mut children);
    children.result
}

/// Changes the expressions of a query.
pub fn mutate_query(query: &mut Query, m: &mut dyn Mutate, flags: u32) -> SqlResult<()> {
    mutate_list(&mut query.target_list, m)?;
    mutate_list(&mut query.with_check_options, m)?;
    mutate_held(&mut query.on_conflict, m)?;
    mutate_list(&mut query.merge_action_list, m)?;
    mutate_list(&mut query.merge_join_condition, m)?;
    mutate_list(&mut query.returning_list, m)?;
    mutate_held(&mut query.jointree, m)?;
    mutate_list(&mut query.set_operations, m)?;
    mutate_list(&mut query.having_qual, m)?;
    mutate_list(&mut query.limit_offset, m)?;
    mutate_list(&mut query.limit_count, m)?;
    if flags & EXAMINE_SORT_GROUP != 0 {
        mutate_list(&mut query.group_clause, m)?;
        mutate_list(&mut query.window_clause, m)?;
        mutate_list(&mut query.sort_clause, m)?;
        mutate_list(&mut query.distinct_clause, m)?;
    } else {
        for clause in &mut query.window_clause {
            let Node::WindowClause(clause) = clause else { continue };
            mutate_list(&mut clause.start_offset, m)?;
            mutate_list(&mut clause.end_offset, m)?;
        }
    }
    if flags & IGNORE_CTE_SUBQUERIES == 0 {
        mutate_list(&mut query.cte_list, m)?;
    }
    if flags & IGNORE_RANGE_TABLE == 0 {
        mutate_range_table(&mut query.rtable, m, flags)?;
    }
    Ok(())
}

/// Changes the entries of a range table.
pub fn mutate_range_table(rtable: &mut [Node], m: &mut dyn Mutate, flags: u32) -> SqlResult<()> {
    for node in rtable {
        if flags & EXAMINE_RTES_BEFORE != 0 {
            m.node(node)?;
        }
        if let Node::RangeTblEntry(entry) = node {
            mutate_entry(entry, m, flags)?;
        }
        if flags & EXAMINE_RTES_AFTER != 0 {
            m.node(node)?;
        }
    }
    Ok(())
}

fn mutate_entry(entry: &mut RangeTblEntry, m: &mut dyn Mutate, flags: u32) -> SqlResult<()> {
    match entry.rtekind {
        RTEKind::RteRelation => mutate_held(&mut entry.tablesample, m)?,
        RTEKind::RteSubquery => {
            if let Some(query) = &mut entry.subquery
                && flags & IGNORE_RT_SUBQUERIES == 0
            {
                m.query(query)?;
            }
        }
        RTEKind::RteJoin if flags & IGNORE_JOIN_ALIASES == 0 => {
            mutate_list(&mut entry.joinaliasvars, m)?;
        }
        RTEKind::RteFunction => mutate_list(&mut entry.functions, m)?,
        RTEKind::RteTablefunc => mutate_held(&mut entry.tablefunc, m)?,
        RTEKind::RteValues => mutate_list(&mut entry.values_lists, m)?,
        RTEKind::RteGroup if flags & IGNORE_GROUP_EXPRS == 0 => {
            mutate_list(&mut entry.groupexprs, m)?;
        }
        _ => {}
    }
    mutate_list(&mut entry.security_quals, m)
}

/// Changes the inside of a query, or a node as it is, so that the levels count from what was given.
pub fn mutate_query_or_expr(node: &mut Node, m: &mut dyn Mutate, flags: u32) -> SqlResult<()> {
    match node {
        Node::Query(query) => mutate_query(query, m, flags),
        node => mutate(node, m),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use teseladb_rel_core::SqlError;
    use teseladb_rel_nodes::{BoolExpr, FromExpr, SubLink, Var};

    fn var(varno: i32) -> Node {
        Var { varno, ..Var::default() }.into()
    }

    /// `select $1 from (select $3) where exists (select $2)`, each variable with its number.
    fn query() -> Query {
        let inner = |n| Query { target_list: vec![var(n)], ..Query::default() };
        let link = SubLink { subselect: Some(inner(2).into()), ..SubLink::default() };
        let join = RangeTblEntry {
            rtekind: RTEKind::RteJoin,
            joinaliasvars: vec![var(4)],
            // An entry of a join has no subquery: what is here is not looked at.
            subquery: Some(Box::new(inner(5))),
            ..RangeTblEntry::default()
        };
        let entry = RangeTblEntry {
            rtekind: RTEKind::RteSubquery,
            subquery: Some(Box::new(inner(3))),
            ..RangeTblEntry::default()
        };
        Query {
            target_list: vec![var(1)],
            jointree: Some(Box::new(FromExpr { quals: Some(link.into()), ..FromExpr::default() })),
            rtable: vec![entry.into(), join.into()],
            ..Query::default()
        }
    }

    #[derive(Default)]
    struct Seen {
        depth: i32,
        vars: Vec<(i32, i32)>,
        flags: u32,
        stop_at: i32,
    }

    impl Walk for Seen {
        fn node(&mut self, node: &Node) -> SqlResult<bool> {
            if let Node::Var(v) = node {
                self.vars.push((v.varno, self.depth));
                return match v.varno {
                    n if n == -self.stop_at => Err(SqlError::internal("stop")),
                    n => Ok(n == self.stop_at),
                };
            }
            walk_children(node, self)
        }

        fn query(&mut self, query: &Query) -> SqlResult<bool> {
            let flags = self.flags;
            self.depth += 1;
            let found = walk_query(query, self, flags);
            self.depth -= 1;
            found
        }
    }

    fn seen(flags: u32, stop_at: i32) -> (SqlResult<bool>, Vec<(i32, i32)>) {
        let mut seen = Seen { flags, stop_at, ..Seen::default() };
        let found = walk_query_or_expr(&query().into(), &mut seen, flags);
        (found, seen.vars)
    }

    #[test]
    fn a_walk_knows_the_level_of_each_node() {
        assert_eq!(seen(0, 0), (Ok(false), vec![(1, 0), (2, 1), (3, 1), (4, 0)]));
    }

    #[test]
    fn the_flags_leave_out_what_they_say() {
        assert_eq!(seen(IGNORE_RT_SUBQUERIES, 0).1, [(1, 0), (2, 1), (4, 0)]);
        assert_eq!(seen(IGNORE_JOIN_ALIASES, 0).1, [(1, 0), (2, 1), (3, 1)]);
        assert_eq!(seen(IGNORE_RANGE_TABLE, 0).1, [(1, 0), (2, 1)]);
    }

    #[test]
    fn a_walk_stops_at_the_first_find_and_at_the_first_error() {
        assert_eq!(seen(0, 2), (Ok(true), vec![(1, 0), (2, 1)]));
        let (found, vars) = seen(0, -2);
        assert_eq!((found.is_err(), vars.len()), (true, 2));
    }

    #[test]
    fn a_walk_does_not_enter_a_query_unless_asked() {
        struct Outside(usize);
        impl Walk for Outside {
            fn node(&mut self, node: &Node) -> SqlResult<bool> {
                self.0 += usize::from(matches!(node, Node::Var(_)));
                walk_children(node, self)
            }
        }
        let link = SubLink { subselect: Some(query().into()), ..SubLink::default() };
        let tree = BoolExpr { args: vec![var(9), link.into()], ..BoolExpr::default() };
        let mut outside = Outside(0);
        assert_eq!(walk(&tree.into(), &mut outside), Ok(false));
        assert_eq!(outside.0, 1);
    }

    #[test]
    fn a_mutator_changes_every_level() {
        struct Raise;
        impl Mutate for Raise {
            fn node(&mut self, node: &mut Node) -> SqlResult<()> {
                if let Node::Var(v) = node {
                    v.varno += 10;
                }
                mutate_children(node, self)
            }

            fn query(&mut self, query: &mut Query) -> SqlResult<()> {
                mutate_query(query, self, 0)
            }
        }
        let mut tree: Node = query().into();
        mutate_query_or_expr(&mut tree, &mut Raise, 0).unwrap();
        let mut seen = Seen::default();
        walk_query_or_expr(&tree, &mut seen, 0).unwrap();
        assert_eq!(seen.vars, [(11, 0), (12, 1), (13, 1), (14, 0)]);
    }
}
