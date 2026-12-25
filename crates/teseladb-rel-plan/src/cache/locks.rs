//! Translated from utils/cache/plancache.c of the reference (see NOTICE): the locks of the tables of a statement that is
//! kept. Whoever has them waits for no change of its tables, and nobody changes them until it ends.

use std::ops::ControlFlow;
use std::rc::Rc;

use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::{Oid, Session, SqlResult};
use teseladb_rel_nodes::{Flow, Node, PlannedStmt, Query, RTEKind, RangeTblEntry, Visit, Visitor};

use super::Stamp;

/// A table and the mode of its lock.
type TableLock = (Oid, i32);

/// The locks of the queries of a statement (`AcquirePlannerLocks`).
pub fn of_queries(queries: &[Query]) -> Vec<TableLock> {
    let mut scan = Scan::default();
    queries.iter().for_each(|q| scan.statement(q));
    scan.locks
}

/// The locks of its plans, which have the partitions too (`AcquireExecutorLocks`), and those of the indexes they read by. The
/// executor of the reference takes these when it opens each one, with the mode of its table; here they are taken before it is
/// seen whether the plan is still good, since an index made again meanwhile can lack rows for the snapshot there is.
pub fn of_plans(plans: &[Rc<PlannedStmt>]) -> Vec<TableLock> {
    let mut scan = Scan::default();
    for plan in plans {
        if let Some(command) = &plan.utility_stmt {
            scan.command(command);
            continue;
        }
        for entry in &plan.rtable {
            if let Node::RangeTblEntry(entry) = entry {
                scan.entry(entry);
            }
        }
        let mut indexes = Indexes { rtable: &plan.rtable, locks: &mut scan.locks };
        for tree in plan.plan_tree.iter().chain(&plan.subplans) {
            let _ = indexes.node(tree);
        }
    }
    scan.locks
}

/// The indexes a plan reads by.
struct Indexes<'a> {
    rtable: &'a [Node],
    locks: &'a mut Vec<TableLock>,
}

impl Visitor for Indexes<'_> {
    fn node(&mut self, node: &Node) -> Flow {
        let read = match node {
            Node::IndexScan(n) => Some((&n.scan, n.indexid)),
            Node::IndexOnlyScan(n) => Some((&n.scan, n.indexid)),
            Node::BitmapIndexScan(n) => Some((&n.scan, n.indexid)),
            _ => None,
        };
        if let Some((scan, index)) = read
            && let Some(at) = (scan.scanrelid as usize).checked_sub(1)
            && let Some(Node::RangeTblEntry(table)) = self.rtable.get(at)
        {
            let lock = (index, table.rellockmode);
            if !self.locks.contains(&lock) {
                self.locks.push(lock);
            }
        }
        node.visit_children(self)
    }
}

/// Takes some locks for what was made with a stamp. `false` if it is not good any more, as someone changed a table while this
/// one waited for it: then it has let go of them.
pub fn hold(s: &mut Session, locks: &[TableLock], made: &Stamp, by_role: bool) -> SqlResult<bool> {
    let txn = s.txn();
    for (table, mode) in locks {
        txn.lock_table(s, *table, *mode, WaitPolicy::Block)?;
    }
    if locks.is_empty() || made.is_current(s, by_role)? {
        return Ok(true);
    }
    locks.iter().for_each(|(table, mode)| txn.unlock_table(s, *table, *mode));
    Ok(false)
}

#[derive(Default)]
struct Scan {
    locks: Vec<TableLock>,
    /// Whether the next query to visit is the one being looked at, and not one below it.
    enters: bool,
}

impl Scan {
    /// A query, or the one a command has.
    fn statement(&mut self, query: &Query) {
        match &query.utility_stmt {
            Some(command) => self.command(command),
            None => self.query(query),
        }
    }

    /// The query of a command that has one (`UtilityContainsQuery`).
    fn command(&mut self, command: &Node) {
        let query = match command {
            Node::DeclareCursorStmt(c) => &c.query,
            Node::ExplainStmt(c) => &c.query,
            Node::CreateTableAsStmt(c) => &c.query,
            _ => return,
        };
        if let Some(Node::Query(query)) = query {
            self.statement(query);
        }
    }

    /// The relation of an entry, which can be the view a subquery comes from.
    fn entry(&mut self, entry: &RangeTblEntry) {
        let has_lock = match entry.rtekind {
            RTEKind::RteRelation => true,
            RTEKind::RteSubquery => entry.relid.is_valid(),
            _ => false,
        };
        if has_lock {
            self.locks.push((entry.relid, entry.rellockmode));
        }
    }

    /// `ScanQueryForLocks`.
    fn query(&mut self, query: &Query) {
        for entry in &query.rtable {
            let Node::RangeTblEntry(entry) = entry else { continue };
            self.entry(entry);
            if let (RTEKind::RteSubquery, Some(inner)) = (entry.rtekind, &entry.subquery) {
                self.query(inner);
            }
        }
        for cte in &query.cte_list {
            if let Node::CommonTableExpr(cte) = cte
                && let Some(Node::Query(inner)) = &cte.ctequery
            {
                self.query(inner);
            }
        }
        if query.has_sub_links {
            self.enters = true;
            let _ = query.visit(self);
        }
    }
}

impl Visitor for Scan {
    fn node(&mut self, node: &Node) -> Flow {
        if let Node::SubLink(link) = node
            && let Some(Node::Query(inner)) = &link.subselect
        {
            self.query(inner);
        }
        node.visit_children(self)
    }

    /// The queries below are looked at from where they are found.
    fn enter_query(&mut self, _: &Query) -> ControlFlow<(), bool> {
        ControlFlow::Continue(std::mem::take(&mut self.enters))
    }
}
