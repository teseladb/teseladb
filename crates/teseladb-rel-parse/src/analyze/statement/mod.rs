//! Translated from parser/analyze.c of the reference (see NOTICE): from the tree of a statement to a query.

mod command;
mod insert;
mod locking;
mod merge;
mod returning;
mod select;
mod setop;
mod temporary;
#[cfg(test)]
mod tests;
mod update;
mod values;

use teseladb_rel_core::{Session, SqlError, SqlResult};
use teseladb_rel_nodes::hooks::ParseContext;
use teseladb_rel_nodes::pipeline::ParamTypes;
use teseladb_rel_nodes::{
    CmdType, CreateTableAsStmt, FromExpr, Node, ObjectType, Query, QuerySource, RawStmt,
    SelectStmt, SetOperation, TargetEntry, WithClause,
};

use super::cte::transform_with;
use super::param::check_variable_parameters;
use super::state::ParseState;
use crate::jumble::identify;

pub(crate) use insert::excluded_columns;
pub use locking::{apply_locking, check_select_locking, lock_name};
pub use setop::set_operation_clause;

/// The analysis of a statement, for `Pipeline::analyze`.
pub fn analyze(
    s: &mut Session,
    raw: &RawStmt,
    text: &str,
    params: &mut ParamTypes,
) -> SqlResult<Query> {
    let hooks = s.slot::<ParseContext>().hooks.clone();
    let mut p = ParseState { text: Some(text), hooks, ..ParseState::default() };
    // Without types and with none to be found there can be no parameters.
    if !(params.fixed && params.types.is_empty()) {
        p.params = Some(params);
    }
    let statement = raw.stmt.clone();
    let statement = statement.ok_or_else(|| SqlError::internal("there is no statement"))?;
    let mut query = transform_top(s, &mut p, statement)?;
    query.stmt_location = raw.stmt_location;
    query.stmt_len = raw.stmt_len;
    check_variable_parameters(&p, &query)?;
    identify(s, &mut query, text)?;
    Ok(query)
}

/// The analysis of a statement that is not inside another. `SELECT … INTO` is a `CREATE TABLE AS`.
fn transform_top(s: &mut Session, p: &mut ParseState<'_>, statement: Node) -> SqlResult<Query> {
    let Node::SelectStmt(mut stmt) = statement else { return transform(s, p, statement) };
    let mut first = &mut *stmt;
    while first.op != SetOperation::SetopNone && first.larg.is_some() {
        first = first.larg.as_deref_mut().ok_or_else(missing_side)?;
    }
    let Some(into) = first.into_clause.take() else {
        return transform(s, p, Node::SelectStmt(stmt));
    };
    let create = CreateTableAsStmt {
        query: Some(Node::SelectStmt(stmt)),
        into: Some(into),
        objtype: ObjectType::ObjectTable,
        is_select_into: true,
        ..CreateTableAsStmt::default()
    };
    transform(s, p, create.into())
}

fn missing_side() -> SqlError {
    SqlError::internal("a set operation lacks a side")
}

/// The analysis of a query inside the one in course. `cte` is the query of `WITH` it is, if it can use itself.
pub fn sub_analyze(
    s: &mut Session,
    p: &mut ParseState<'_>,
    statement: Node,
    cte: Option<usize>,
    locked_from_parent: bool,
    resolve_unknowns: bool,
) -> SqlResult<Query> {
    p.enter();
    p.top.parent_cte = cte;
    p.top.locked_from_parent = locked_from_parent;
    p.top.resolve_unknowns = resolve_unknowns;
    let query = transform(s, p, statement)?;
    p.leave()?;
    Ok(query)
}

/// The analysis of a statement in the state it is given. With a new state it is a statement of its own, as each of those of the body
/// of a function are; those inside another go through `sub_analyze`.
pub fn transform(s: &mut Session, p: &mut ParseState<'_>, statement: Node) -> SqlResult<Query> {
    s.check_stack()?;
    let mut query = match statement {
        Node::SelectStmt(stmt) if !stmt.values_lists.is_empty() => {
            values::transform_values(s, p, *stmt)?
        }
        Node::SelectStmt(stmt) if stmt.op == SetOperation::SetopNone => {
            select::transform_select(s, p, *stmt, None)?
        }
        Node::SelectStmt(stmt) => setop::transform_set_operation(s, p, *stmt)?,
        Node::InsertStmt(stmt) => insert::transform_insert(s, p, *stmt)?,
        Node::UpdateStmt(stmt) => update::transform_update(s, p, *stmt)?,
        Node::DeleteStmt(stmt) => update::transform_delete(s, p, *stmt)?,
        Node::MergeStmt(stmt) => merge::transform_merge(s, p, *stmt)?,
        Node::ReturnStmt(stmt) => select::transform_return(s, p, *stmt)?,
        Node::PLAssignStmt(stmt) => select::transform_assignment(s, p, *stmt)?,
        Node::DeclareCursorStmt(stmt) => command::transform_cursor(s, p, *stmt)?,
        Node::ExplainStmt(stmt) => command::transform_explain(s, p, *stmt)?,
        Node::CreateTableAsStmt(stmt) => command::transform_create_as(s, p, *stmt)?,
        Node::CallStmt(stmt) => command::transform_call_statement(s, p, *stmt)?,
        // The others are analysed when they run.
        statement => utility(statement),
    };
    query.query_source = QuerySource::QsrcOriginal;
    query.can_set_tag = true;
    Ok(query)
}

/// A query that is a command.
fn utility(statement: Node) -> Query {
    Query { command_type: CmdType::CmdUtility, utility_stmt: Some(statement), ..Query::default() }
}

/// A new query of a kind, with its `WITH` analysed.
fn start(
    s: &mut Session,
    p: &mut ParseState<'_>,
    command_type: CmdType,
    with: Option<Box<WithClause>>,
) -> SqlResult<Query> {
    let mut query = Query { command_type, ..Query::default() };
    if let Some(with) = with {
        query.has_recursive = with.recursive;
        transform_with(s, p, *with)?;
    }
    Ok(query)
}

/// Leaves in a query what it reads and what was found in its expressions.
fn found(p: &mut ParseState<'_>, query: &mut Query, quals: Option<Node>) {
    let fromlist = std::mem::take(&mut p.top.join_list);
    query.jointree = Some(Box::new(FromExpr { fromlist, quals }));
    query.has_sub_links = p.top.has_sub_links;
    query.has_window_funcs = p.top.has_windows;
    query.has_target_sr_fs = p.top.has_target_sets;
    query.has_aggs = p.top.has_aggs;
}

/// Moves to a query its range table and its `WITH`, when nothing more is looked for in them.
fn finish(p: &mut ParseState<'_>, query: &mut Query) {
    query.rtable = nodes(std::mem::take(&mut p.top.rtable));
    query.rteperminfos = nodes(std::mem::take(&mut p.top.permissions));
    query.cte_list = nodes(std::mem::take(&mut p.top.ctes));
    query.has_modifying_cte = p.top.has_modifying_cte;
}

fn nodes<T: Into<Node>>(list: Vec<T>) -> Vec<Node> {
    list.into_iter().map(Into::into).collect()
}

/// The columns of the row as nodes, after those that give their values to several at once.
fn columns(list: Vec<TargetEntry>) -> Vec<Node> {
    nodes(list)
}

/// The queries of a set operation from the left.
fn leftmost(stmt: &SelectStmt) -> &SelectStmt {
    let mut first = stmt;
    while first.op != SetOperation::SetopNone
        && let Some(left) = &first.larg
    {
        first = left;
    }
    first
}
