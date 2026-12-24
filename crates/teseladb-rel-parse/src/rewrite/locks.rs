//! Translated from AcquireRewriteLocks of rewrite/rewriteHandler.c of the reference (see NOTICE): the locks of the tables
//! of a query kept in a catalog.

use std::rc::Rc;

use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::{Oid, Relation, Session, SqlError, SqlResult};
use teseladb_rel_nodes::{Node, Query, RTEKind, RangeTblEntry, Visit};

use super::manip::{each_sublink, each_sublink_of_query, entry, entry_mut, inner_query, row_mark};
use crate::analyze::build::strip_implicit_coercions;
use crate::analyze::relation::is_dropped;

/// The lock of reading a table.
pub(super) const ACCESS_SHARE: i32 = 1;
/// The lock of reading it to lock its rows.
const ROW_SHARE: i32 = 2;
/// The lock of changing its rows.
pub(super) const ROW_EXCLUSIVE: i32 = 3;

/// The lock of changing what a table is.
pub(crate) const ACCESS_EXCLUSIVE: i32 = 8;

/// `relation_open`: a relation after locking it.
pub(crate) fn open(s: &mut Session, oid: Oid, lock: i32) -> SqlResult<Rc<Relation>> {
    s.txn().lock_table(s, oid, lock, WaitPolicy::Block)?;
    s.relation(oid)
}

/// Locks the tables of a query that comes from a catalog, and brings up to date what of them can have changed since it was
/// kept: their kind and their dropped columns. Without `for_execute` the query is only looked at. `pushed_down` says that a
/// `FOR UPDATE` reaches it from outside.
pub fn acquire_rewrite_locks(
    s: &mut Session,
    query: &mut Query,
    for_execute: bool,
    pushed_down: bool,
) -> SqlResult<()> {
    for rti in 1..=query.rtable.len() as i32 {
        match entry(query, rti)?.rtekind {
            RTEKind::RteRelation => {
                let entry = entry_mut(query, rti)?;
                if for_execute && pushed_down && entry.rellockmode == ACCESS_SHARE {
                    entry.rellockmode = ROW_SHARE;
                }
                let lock = if for_execute { entry.rellockmode } else { ACCESS_SHARE };
                entry.relkind = open(s, entry.relid, lock)?.kind;
            }
            RTEKind::RteJoin => {
                let columns = alias_columns(s, query, rti)?;
                entry_mut(query, rti)?.joinaliasvars = columns;
            }
            RTEKind::RteSubquery => {
                let pushed_down = pushed_down || row_mark(query, rti).is_some();
                if let Some(inner) = &mut entry_mut(query, rti)?.subquery {
                    acquire_rewrite_locks(s, inner, for_execute, pushed_down)?;
                }
            }
            _ => {}
        }
    }
    for cte in &mut query.cte_list {
        if let Node::CommonTableExpr(cte) = cte {
            acquire_rewrite_locks(s, inner_query(&mut cte.ctequery)?, for_execute, false)?;
        }
    }
    if query.has_sub_links {
        let mut lock = |q: &mut Query| acquire_rewrite_locks(s, q, for_execute, false);
        each_sublink_of_query(query, &mut lock)?;
    }
    Ok(())
}

/// The columns of a join, with a null for each one that was dropped.
fn alias_columns(s: &mut Session, query: &Query, rti: i32) -> SqlResult<Vec<Node>> {
    let of = &entry(query, rti)?.joinaliasvars;
    let mut columns = Vec::with_capacity(of.len());
    let mut input: Option<(i32, &RangeTblEntry)> = None;
    for column in of {
        let Node::Var(var) = strip_implicit_coercions(column) else {
            columns.push(column.clone());
            continue;
        };
        let from = match input {
            Some((varno, from)) if varno == var.varno => from,
            _ if var.varno >= rti => {
                let message = format!("unexpected varno {} in JOIN RTE {rti}", var.varno);
                return Err(SqlError::internal(message));
            }
            _ => entry(query, var.varno)?,
        };
        input = Some((var.varno, from));
        let dropped = is_dropped(s, from, var.varattno)?;
        columns.push(if dropped { Node::Null } else { column.clone() });
    }
    Ok(columns)
}

/// `acquireLocksOnSubLinks`: the same for the subqueries of an expression.
pub(super) fn acquire_sublink_locks(s: &mut Session, tree: &mut impl Visit) -> SqlResult<()> {
    each_sublink(tree, &mut |q| acquire_rewrite_locks(s, q, true, false))
}

/// The same for those of a query.
pub(super) fn acquire_sublink_locks_of_query(s: &mut Session, query: &mut Query) -> SqlResult<()> {
    each_sublink_of_query(query, &mut |q| acquire_rewrite_locks(s, q, true, false))
}
