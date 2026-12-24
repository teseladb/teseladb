//! Translated from utils/adt/ruleutils.c of the reference (see NOTICE): the text of a tree.

mod call;
mod clauses;
mod columns;
mod constant;
mod constraint;
mod dml;
mod expr;
mod field;
mod from;
mod functions;
mod index;
mod json;
mod objects;
mod param;
mod plan;
mod query;
mod routine;
mod simple;
mod space;
mod syntax;
#[cfg(test)]
mod tests;
mod trigger;
mod variable;
mod view;
mod writer;
mod xml;

use std::ops::ControlFlow;
use std::rc::Rc;

use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, TupleDesc};
use teseladb_rel_nodes::{Flow, Node, Query, RTEKind, VisitorMut};

use crate::analyze::walk::{Step, change};
use crate::rewrite::{acquire_rewrite_locks, increment_levels};
use objects::relation_name;
use space::{Space, table_entry};
use writer::Writer;

pub use functions::register;
pub use index::partition_text;
pub use plan::plan_texts;
pub use writer::PrettyFlags;

/// `flatten_group_exprs` of optimizer/util/var.c: what is shown and the `HAVING` go over the tables, and not over the
/// columns of the `GROUP BY`.
fn flatten_groups(query: &mut Query) -> SqlResult<()> {
    if !query.has_group_rte {
        return Ok(());
    }
    let group = query.rtable.iter().enumerate().find_map(|(place, node)| match node {
        Node::RangeTblEntry(entry) if entry.rtekind == RTEKind::RteGroup => {
            Some((place as i32 + 1, entry.groupexprs.clone()))
        }
        _ => None,
    });
    let Some((group, exprs)) = group else { return Ok(()) };
    let mut failed = None;
    let mut flatten = |node: &mut Node, level: u32| {
        let number = match node {
            Node::Var(var) if var.varlevelsup == level && var.varno == group => var.varattno,
            Node::Var(_) => return Step::Over,
            _ => return Step::Into,
        };
        let place = usize::try_from(number).ok().and_then(|n| n.checked_sub(1));
        let Some(mut expr) = place.and_then(|place| exprs.get(place)).cloned() else {
            failed = Some(SqlError::internal("a column of a GROUP BY is missing"));
            return Step::Stop;
        };
        if level > 0
            && let Err(error) = increment_levels(&mut expr, level, 0)
        {
            failed = Some(error);
            return Step::Stop;
        }
        *node = expr;
        Step::Over
    };
    if !change(&mut query.target_list, &mut flatten) {
        change(&mut query.having_qual, &mut flatten);
    }
    failed.map_or(Ok(()), Err)
}

/// Leaves the queries of a tree as they are written.
struct Prepare<'a> {
    s: &'a mut Session,
    failed: Option<SqlError>,
    /// Whether a query around has its locks already.
    locked: bool,
}

impl VisitorMut for Prepare<'_> {
    fn node(&mut self, node: &mut Node) -> Flow {
        node.visit_children_mut(self)
    }

    fn enter_query(&mut self, query: &mut Query) -> ControlFlow<(), bool> {
        let mut prepare = || {
            self.s.check()?;
            self.s.check_stack()?;
            if !self.locked {
                acquire_rewrite_locks(self.s, query, false, false)?;
            }
            flatten_groups(query)
        };
        if let Err(error) = prepare() {
            self.failed = Some(error);
            return ControlFlow::Break(());
        }
        let around = std::mem::replace(&mut self.locked, true);
        let flow: Flow = crate::analyze::walk::parts_mut(query, self);
        self.locked = around;
        flow?;
        ControlFlow::Continue(false)
    }
}

/// A copy of a query ready to be written.
fn prepared_query(s: &mut Session, query: &Query) -> SqlResult<Query> {
    let mut query = query.clone();
    let mut prepare = Prepare { s, failed: None, locked: false };
    // What stops it is an error, and it is kept.
    let _ = prepare.enter_query(&mut query);
    prepare.failed.map_or(Ok(query), Err)
}

/// A copy of an expression ready to be written.
fn prepared(s: &mut Session, node: &Node) -> SqlResult<Node> {
    let mut node = node.clone();
    let mut prepare = Prepare { s, failed: None, locked: false };
    let _ = prepare.node(&mut node);
    prepare.failed.map_or(Ok(node), Err)
}

/// `pg_get_querydef` and what the views use: the text of a query. `result` gives the names of its columns and `wrap` how
/// long a line can be.
fn query_text(
    s: &mut Session,
    query: &Query,
    result: Option<Rc<TupleDesc>>,
    flags: PrettyFlags,
    wrap: i32,
) -> SqlResult<String> {
    let query = prepared_query(s, query)?;
    let mut writer = Writer::new(s, Vec::new());
    writer.at.flags = flags;
    writer.at.wrap = wrap;
    writer.query(&query, result, true, false)?;
    Ok(writer.out)
}

/// `pg_get_querydef`: the text of a query.
pub fn deparse_query(s: &mut Session, query: &Query, flags: PrettyFlags) -> SqlResult<String> {
    query_text(s, query, None, flags, 0)
}

/// `deparse_expression_pretty` over the columns of a relation with a name, or of none.
fn expression_text(
    s: &mut Session,
    node: &Node,
    table: Option<(Oid, &str)>,
    prefix: bool,
    implicit: bool,
    flags: PrettyFlags,
) -> SqlResult<String> {
    let node = prepared(s, node)?;
    let rtable = table.map(|(oid, name)| vec![table_entry(name, oid)]);
    let mut spaces = Vec::new();
    if let Some(rtable) = &rtable {
        spaces.push(Rc::new(Space::of_tables(s, rtable)?));
    }
    let mut writer = Writer::new(s, spaces);
    writer.at.flags = flags;
    writer.at.prefix = prefix;
    writer.expr(&node, implicit)?;
    Ok(writer.out)
}

/// The text of an expression over the columns of a relation, or of none.
pub fn deparse_expr(
    s: &mut Session,
    node: &Node,
    relation: Option<Oid>,
    flags: PrettyFlags,
) -> SqlResult<String> {
    let Some(oid) = relation else {
        return expression_text(s, node, None, false, false, flags);
    };
    let name = relation_name(s, oid)?;
    expression_text(s, node, Some((oid, &name)), false, false, flags)
}

/// `deparse_expression` over the columns of a relation, for `Pipeline::deparse`. `prefix` puts the name of the relation
/// before them.
pub fn deparse(s: &mut Session, node: &Node, relation: Oid, prefix: bool) -> SqlResult<String> {
    if !relation.is_valid() {
        return expression_text(s, node, None, prefix, false, PrettyFlags::default());
    }
    let name = relation_name(s, relation)?;
    expression_text(s, node, Some((relation, &name)), prefix, false, PrettyFlags::default())
}

/// `pg_get_indexdef_string`: the whole command that makes an index, to make it again when its table changes.
pub fn index_command(s: &mut Session, index: Oid) -> SqlResult<String> {
    let parts = index::IndexParts { whole: true, ..index::IndexParts::default() };
    index::index(s, index, parts)?.ok_or_else(|| objects::missing("index", index))
}

/// `pg_get_indexdef_columns_extended`: the columns of an index, with those that are not of its key or without them.
pub fn index_columns(s: &mut Session, index: Oid, pretty: bool, keys: bool) -> SqlResult<String> {
    let flags = PrettyFlags::asked(pretty);
    let parts = index::IndexParts { columns: true, keys, flags, ..index::IndexParts::default() };
    index::index(s, index, parts)?.ok_or_else(|| objects::missing("index", index))
}

/// `pg_get_constraintdef_command`: the whole command that adds a constraint.
pub fn constraint_command(s: &mut Session, constraint: Oid) -> SqlResult<String> {
    let text = constraint::constraint(s, constraint, true, PrettyFlags::default())?;
    text.ok_or_else(|| {
        SqlError::internal(format!("could not find tuple for constraint {constraint}"))
    })
}

/// `pg_get_statisticsobjdef_string`: the command that makes some extended statistics.
pub fn statistics_command(s: &mut Session, statistics: Oid) -> SqlResult<String> {
    let text = index::statistics(s, statistics, false)?;
    text.ok_or_else(|| objects::missing("statistics object", statistics))
}

/// `pg_get_partkeydef_columns`: the columns a table is partitioned by.
pub fn partition_key_columns(s: &mut Session, table: Oid, pretty: bool) -> SqlResult<String> {
    let text = index::partition_key_text(s, table, PrettyFlags::asked(pretty), true)?;
    text.ok_or_else(|| {
        SqlError::internal(format!("cache lookup failed for partition key of {table}"))
    })
}
