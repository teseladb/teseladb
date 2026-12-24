//! `LOCK TABLE`. Translated from commands/lockcmds.c of the reference (see NOTICE).

use std::ops::ControlFlow;

use teseladb_rel_catalog::acl::{AclResult, class_check, denied, relation_kind};
use teseladb_rel_catalog::inherit::all_inheritors;
use teseladb_rel_catalog::lsyscache::{get_rel_name, get_rel_relkind};
use teseladb_rel_catalog::namespace::{Lookup, range_var_relid};
use teseladb_rel_catalog::object::address::relkind_not_supported;
use teseladb_rel_core::ids::pg_class;
use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::{CacheId, Oid, Relation, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{
    ACL_DELETE, ACL_INSERT, ACL_MAINTAIN, ACL_SELECT, ACL_TRUNCATE, ACL_UPDATE, Flow, LockStmt,
    Node, Query, RangeTblEntry, RangeVar, Visitor,
};

/// `AccessShareLock` and `RowExclusiveLock`.
const ACCESS_SHARE: i32 = 1;
const ROW_EXCLUSIVE: i32 = 3;

/// Gives the query of a view (`get_view_query`), with who its tables are read as. The parser fills the slot.
#[derive(Clone, Copy)]
pub struct ViewQuery(pub fn(&mut Session, &Relation) -> SqlResult<Query>);

impl Default for ViewQuery {
    fn default() -> ViewQuery {
        ViewQuery(|_, _| Err(SqlError::internal("nobody reads the queries of the views")))
    }
}

/// Whether a relation of a kind can be locked: the tables and the views.
fn is_lockable(kind: u8) -> bool {
    matches!(
        kind,
        pg_class::RELKIND_RELATION | pg_class::RELKIND_PARTITIONED_TABLE | pg_class::RELKIND_VIEW
    )
}

/// `LockTableAclCheck`.
fn check_rights(s: &mut Session, table: Oid, mode: i32, user: Oid) -> SqlResult<AclResult> {
    // Any of these is enough for any mode.
    let mut rights = ACL_MAINTAIN | ACL_UPDATE | ACL_DELETE | ACL_TRUNCATE;
    if mode <= ACCESS_SHARE {
        rights |= ACL_SELECT;
    }
    if mode <= ROW_EXCLUSIVE {
        rights |= ACL_INSERT;
    }
    class_check(s, table, user, rights)
}

/// `RangeVarCallbackForLockTable`.
fn check(s: &mut Session, var: &RangeVar, table: Oid, mode: i32) -> SqlResult<()> {
    if !table.is_valid() {
        return Ok(());
    }
    let kind = get_rel_relkind(s, table)?;
    if kind == 0 {
        // It is gone by now.
        return Ok(());
    }
    let name = var.relname.as_deref().unwrap_or_default();
    if !is_lockable(kind) {
        let error =
            SqlError::new(states::WRONG_OBJECT_TYPE, format!("cannot lock relation \"{name}\""));
        return Err(error.detail(relkind_not_supported(kind)));
    }
    let user = s.user;
    match check_rights(s, table, mode, user)? {
        AclResult::Ok => Ok(()),
        result => Err(denied(result, relation_kind(kind), name)),
    }
}

/// A command in course.
struct Locking<'a> {
    s: &'a mut Session,
    mode: i32,
    wait: WaitPolicy,
    /// The views it is in.
    views: Vec<Oid>,
    error: Option<SqlError>,
}

fn not_available(name: &str) -> SqlError {
    let message = format!("could not obtain lock on relation \"{name}\"");
    SqlError::new(states::LOCK_NOT_AVAILABLE, message)
}

impl Locking<'_> {
    fn lock(&mut self, table: Oid) -> SqlResult<bool> {
        self.s.txn().lock_table(self.s, table, self.mode, self.wait)
    }

    /// Locks the tables that inherit from one, for which who can lock that one needs nothing else (`LockTableRecurse`).
    fn children(&mut self, table: Oid) -> SqlResult<()> {
        for (child, _) in all_inheritors(self.s, table, 0)? {
            if child == table {
                continue;
            }
            if !self.lock(child)? {
                // One that is gone is left out.
                let Some(name) = get_rel_name(self.s, child)? else { continue };
                return Err(not_available(&name));
            }
            if self.s.lookup(CacheId::Reloid, &[child.into()])?.is_none() {
                self.s.txn().unlock_table(self.s, child, self.mode);
            }
        }
        Ok(())
    }

    /// Locks what a view reads (`LockViewRecurse`).
    fn view(&mut self, view: Oid) -> SqlResult<()> {
        self.s.check_stack()?;
        let relation = self.s.relation(view)?;
        let read = self.s.slot::<ViewQuery>().0;
        let query = Node::from(read(self.s, &relation)?);
        self.views.push(view);
        // It only stops at an error.
        let _ = self.node(&query);
        self.views.pop();
        self.error.take().map_or(Ok(()), Err)
    }

    /// Locks a table that a view reads.
    fn table(&mut self, query: &Query, entry: &RangeTblEntry) -> SqlResult<()> {
        // A view that reads itself is locked already.
        if !is_lockable(entry.relkind) || self.views.contains(&entry.relid) {
            return Ok(());
        }
        let name = get_rel_name(self.s, entry.relid)?.unwrap_or_default();
        let info = (entry.perminfoindex as usize).checked_sub(1);
        let owner = match info.and_then(|at| query.rteperminfos.get(at)) {
            Some(Node::RTEPermissionInfo(info)) => info.check_as_user,
            _ => Oid::INVALID,
        };
        let user = if owner.is_valid() { owner } else { self.s.user };
        let result = check_rights(self.s, entry.relid, self.mode, user)?;
        if result != AclResult::Ok {
            return Err(denied(result, relation_kind(entry.relkind), &name));
        }
        if !self.lock(entry.relid)? {
            return Err(not_available(&name));
        }
        if entry.relkind == pg_class::RELKIND_VIEW {
            self.view(entry.relid)
        } else if entry.inh {
            self.children(entry.relid)
        } else {
            Ok(())
        }
    }
}

impl Visitor for Locking<'_> {
    fn node(&mut self, node: &Node) -> Flow {
        node.visit_children(self)
    }

    fn enter_query(&mut self, query: &Query) -> ControlFlow<(), bool> {
        for entry in &query.rtable {
            let Node::RangeTblEntry(entry) = entry else { continue };
            if let Err(error) = self.table(query, entry) {
                self.error = Some(error);
                return ControlFlow::Break(());
            }
        }
        ControlFlow::Continue(true)
    }
}

/// `LockTableCommand`.
///
/// # Errors
///
/// What it names is not a table or a view, who asks may not lock it, or the lock is not to be had.
pub fn lock_tables(s: &mut Session, stmt: &LockStmt) -> SqlResult<()> {
    let (mode, wait) = (stmt.mode, if stmt.nowait { WaitPolicy::Error } else { WaitPolicy::Block });
    for var in &stmt.relations {
        let Node::RangeVar(var) = var else {
            return Err(SqlError::internal(format!("unrecognized node type: {}", var.tag())));
        };
        let mut allowed =
            |s: &mut Session, var: &RangeVar, table: Oid, _: Oid| check(s, var, table, mode);
        let how = Lookup { lock: mode, missing_ok: false, wait };
        let table = range_var_relid(s, var, how, Some(&mut allowed))?;
        let is_view = get_rel_relkind(s, table)? == pg_class::RELKIND_VIEW;
        let mut locking = Locking { s, mode, wait, views: Vec::new(), error: None };
        if is_view {
            locking.view(table)?;
        } else if var.inh {
            locking.children(table)?;
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "lock_table_tests.rs"]
mod tests;
