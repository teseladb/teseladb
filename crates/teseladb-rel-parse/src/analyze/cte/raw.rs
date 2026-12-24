//! Translated from the walkers of parser/parse_cte.c and from raw_expression_tree_walker of nodes/nodeFuncs.c of the
//! reference (see NOTICE): how a tree without analysis is gone through when the queries of `WITH` count.

use teseladb_rel_nodes::{
    CommonTableExpr, Flow, Node, RangeVar, SelectStmt, Visit, Visitor, WithClause,
};

/// A visitor that sees the names of the tables and the queries.
pub(super) trait Raw: Visitor + Sized {
    /// The names of the queries of the `WITH` around, which hide those outside.
    fn inner(&mut self) -> &mut Vec<Vec<String>>;
    /// The name of a table.
    fn table(&mut self, var: &RangeVar) -> Flow;
    /// A `SELECT` without its `WITH`.
    fn select_body(&mut self, stmt: &SelectStmt) -> Flow {
        select_parts(self, stmt)
    }
}

/// The queries of a `WITH`.
pub(super) fn queries(with: &WithClause) -> impl Iterator<Item = &CommonTableExpr> {
    with.ctes.iter().filter_map(|n| match n {
        Node::CommonTableExpr(cte) => Some(&**cte),
        _ => None,
    })
}

fn name_of(cte: &CommonTableExpr) -> String {
    cte.ctename.clone().unwrap_or_default()
}

/// Whether a name is of one of the queries of the `WITH` around.
pub(super) fn is_inner<V: Raw>(v: &mut V, name: &str) -> bool {
    v.inner().iter().flatten().any(|known| known == name)
}

/// Goes through a statement and its `WITH`, whose names are seen in the statement and, if it is recursive, in all of its
/// queries.
fn with_names<V: Raw>(
    v: &mut V,
    with: Option<&WithClause>,
    body: impl FnOnce(&mut V) -> Flow,
) -> Flow {
    let Some(with) = with else { return body(v) };
    let names = if with.recursive { queries(with).map(name_of).collect() } else { Vec::new() };
    v.inner().push(names);
    for cte in queries(with) {
        cte.ctequery.visit(v)?;
        if !with.recursive
            && let Some(names) = v.inner().last_mut()
        {
            names.push(name_of(cte));
        }
    }
    body(v)?;
    v.inner().pop();
    Flow::Continue(())
}

/// A `SELECT`.
pub(super) fn select<V: Raw>(v: &mut V, stmt: &SelectStmt) -> Flow {
    with_names(v, stmt.with_clause.as_deref(), |v| v.select_body(stmt))
}

/// What a `SELECT` holds, but its `WITH`.
pub(super) fn select_parts<V: Raw>(v: &mut V, stmt: &SelectStmt) -> Flow {
    stmt.distinct_clause.visit(v)?;
    if let Some(into) = &stmt.into_clause {
        if let Some(rel) = &into.rel {
            v.table(rel)?;
        }
        into.options.visit(v)?;
    }
    stmt.target_list.visit(v)?;
    stmt.from_clause.visit(v)?;
    stmt.where_clause.visit(v)?;
    stmt.group_clause.visit(v)?;
    stmt.having_clause.visit(v)?;
    stmt.window_clause.visit(v)?;
    stmt.values_lists.visit(v)?;
    stmt.sort_clause.visit(v)?;
    stmt.limit_offset.visit(v)?;
    stmt.limit_count.visit(v)?;
    stmt.locking_clause.visit(v)?;
    for side in [&stmt.larg, &stmt.rarg].into_iter().flatten() {
        select(v, side)?;
    }
    Flow::Continue(())
}

/// A node of any kind.
pub(super) fn node<V: Raw>(v: &mut V, node: &Node) -> Flow {
    let table = |v: &mut V, var: &Option<Box<RangeVar>>| match var {
        Some(var) => v.table(var),
        None => Flow::Continue(()),
    };
    match node {
        Node::RangeVar(var) => v.table(var),
        Node::WithClause(_) => Flow::Continue(()),
        Node::SelectStmt(stmt) => select(v, stmt),
        Node::InsertStmt(stmt) => with_names(v, stmt.with_clause.as_deref(), |v| {
            table(v, &stmt.relation)?;
            stmt.cols.visit(v)?;
            stmt.select_stmt.visit(v)?;
            stmt.on_conflict_clause.visit(v)?;
            stmt.returning_clause.visit(v)
        }),
        Node::UpdateStmt(stmt) => with_names(v, stmt.with_clause.as_deref(), |v| {
            table(v, &stmt.relation)?;
            stmt.target_list.visit(v)?;
            stmt.where_clause.visit(v)?;
            stmt.from_clause.visit(v)?;
            stmt.returning_clause.visit(v)
        }),
        Node::DeleteStmt(stmt) => with_names(v, stmt.with_clause.as_deref(), |v| {
            table(v, &stmt.relation)?;
            stmt.using_clause.visit(v)?;
            stmt.where_clause.visit(v)?;
            stmt.returning_clause.visit(v)
        }),
        Node::MergeStmt(stmt) => with_names(v, stmt.with_clause.as_deref(), |v| {
            table(v, &stmt.relation)?;
            stmt.source_relation.visit(v)?;
            stmt.join_condition.visit(v)?;
            stmt.merge_when_clauses.visit(v)?;
            stmt.returning_clause.visit(v)
        }),
        node => node.visit_children(v),
    }
}
