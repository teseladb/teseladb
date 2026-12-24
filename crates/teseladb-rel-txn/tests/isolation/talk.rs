//! The statements of a session: the grammar, the blocks of transactions, the locks and the store are the real ones. The
//! tables are of [`super::rows`], until the planner (034) and the commands of the catalogs (031) run them.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use teseladb_rel_core::collate::{SortKey, SortKeys};
use teseladb_rel_core::error::{Severity, SqlError, SqlResult};
use teseladb_rel_core::services::{TxnModes, WaitPolicy};
use teseladb_rel_core::{Oid, Relation, Services, Session, Txn, states};
use teseladb_rel_nodes::*;
use teseladb_rel_parse::{RawParseMode, raw_parse};
use teseladb_rel_store::RelStore;
use teseladb_rel_testkit::Kit;
use teseladb_rel_testkit::isolation::Answer;
use teseladb_rel_txn::locks;
use teseladb_rel_txn::port::Cluster;
use teseladb_rel_txn::service::Txns;
use teseladb_rel_txn::xact::block;

use super::node::Remote;
use super::rows::Table;

/// What the sessions share.
#[derive(Default)]
pub struct Made {
    /// The statements that made tables and indexes.
    statements: Vec<String>,
    /// The last number of each table.
    numbers: HashMap<String, i64>,
}

pub struct Talker {
    pub kit: Kit,
    remote: Rc<Remote>,
    made: Arc<Mutex<Made>>,
    seen: usize,
    pub tables: HashMap<String, Table>,
    /// What the transaction set, with what there was before.
    set: Vec<(String, Option<String>)>,
}

pub fn unsupported(what: &impl std::fmt::Debug) -> SqlError {
    SqlError::unsupported(format!("the bench does not run {what:?}"))
}

pub fn name_of(node: &Node) -> &str {
    match node {
        Node::String(name) => name,
        _ => "",
    }
}

fn wait_of(policy: LockWaitPolicy) -> WaitPolicy {
    match policy {
        LockWaitPolicy::LockWaitBlock => WaitPolicy::Block,
        LockWaitPolicy::LockWaitSkip => WaitPolicy::Skip,
        LockWaitPolicy::LockWaitError => WaitPolicy::Error,
    }
}

fn milliseconds(text: &str) -> i64 {
    let (number, unit) =
        text.split_at(text.find(|c: char| !c.is_ascii_digit()).unwrap_or(text.len()));
    let number: i64 = number.parse().unwrap_or(0);
    if unit == "s" { number * 1000 } else { number }
}

/// The mode of the lock of a table for a statement that reads, locks rows or writes.
pub const READS: i32 = 1;
pub const LOCKS_ROWS: i32 = 2;
pub const WRITES: i32 = 3;

impl Talker {
    pub fn new(remote: Rc<Remote>, made: Arc<Mutex<Made>>) -> Talker {
        let txns = Rc::new(Txns::new(remote.clone()));
        let kit = Kit::with(locks::functions::FUNCTIONS, |services| Services {
            store: Rc::new(RelStore::new(txns.clone())),
            txn: txns,
            ..services
        });
        let mut talker =
            Talker { kit, remote, made, seen: 0, tables: HashMap::new(), set: Vec::new() };
        talker.s().guc.set("max_prepared_transactions", "10");
        *talker.s().slot::<SortKeys>() = SortKeys(|_, _, _| Ok(SortKey::Bytes));
        talker
    }

    pub fn s(&mut self) -> &mut Session {
        &mut self.kit.session
    }

    pub fn txn(&self) -> Rc<dyn Txn> {
        self.kit.session.txn()
    }

    /// Runs a text and gives what each statement answers, and the notices.
    pub fn query(&mut self, text: &str) -> (Vec<Answer>, Vec<String>) {
        let mut answers = Vec::new();
        if let Err(e) = self.statements(text, &mut answers) {
            block::abort_current_transaction(self.s()).expect("it can be undone");
            self.unset();
            answers.push(Answer::Failed(severity(e.severity), e.message));
        }
        let notices = self.kit.notices.take();
        let notices = notices.iter().map(|n| format!("{}:  {}", severity(n.severity), n.message));
        (answers, notices.collect())
    }

    fn statements(&mut self, text: &str, answers: &mut Vec<Answer>) -> SqlResult<()> {
        self.learn()?;
        let list = raw_parse(self.s(), text, RawParseMode::Default)?;
        let last = list.len().saturating_sub(1);
        for (i, node) in list.iter().enumerate() {
            let Node::RawStmt(raw) = node else { return Err(unsupported(node)) };
            let stmt = raw.stmt.as_ref().expect("a statement");
            let timeout =
                milliseconds(self.kit.session.guc.get("statement_timeout").unwrap_or("0"));
            self.remote.deadline.set(match timeout {
                0 => u64::MAX,
                ms => self.remote.now().physical + ms.cast_unsigned(),
            });
            let ends = matches!(stmt, Node::TransactionStmt(t) if matches!(
                t.kind,
                TransactionStmtKind::TransStmtCommit
                    | TransactionStmtKind::TransStmtPrepare
                    | TransactionStmtKind::TransStmtRollback
                    | TransactionStmtKind::TransStmtRollbackTo
            ));
            if !ends && block::is_aborted_transaction_block_state(self.s()) {
                let message = "current transaction is aborted, commands ignored until end of transaction block";
                return Err(SqlError::new(states::IN_FAILED_SQL_TRANSACTION, message));
            }
            block::start_transaction_command(self.s())?;
            if last > 0 {
                block::begin_implicit_transaction_block(self.s());
            }
            let answer = self.statement(stmt, text)?;
            if i == last {
                if last > 0 {
                    block::end_implicit_transaction_block(self.s());
                }
                block::commit_transaction_command(self.s())?;
                if !block::is_transaction_block(self.s()) {
                    self.set.clear();
                }
            } else if matches!(stmt, Node::TransactionStmt(_)) {
                block::commit_transaction_command(self.s())?;
            } else {
                let txn = self.txn();
                txn.command_counter_increment(self.s())?;
            }
            answers.push(answer);
        }
        Ok(())
    }

    /// Undoes the `SET` of the transaction.
    fn unset(&mut self) {
        for (name, before) in std::mem::take(&mut self.set).into_iter().rev() {
            match before {
                Some(value) => self.s().guc.set(&name, &value),
                None => self.s().guc.clear(&name),
            }
        }
    }

    fn statement(&mut self, stmt: &Node, text: &str) -> SqlResult<Answer> {
        match stmt {
            Node::TransactionStmt(t) => return self.transaction(t).map(|()| Answer::Done),
            Node::VariableSetStmt(v) => {
                let value = v.args.first().map(|a| self.constant(a)).unwrap_or_default();
                let name = v.name.as_deref().unwrap_or_default();
                let value = match name {
                    "lock_timeout" | "deadlock_timeout" => milliseconds(&value).to_string(),
                    _ => value,
                };
                let before = self.s().guc.get(name).map(str::to_owned);
                self.set.push((name.to_owned(), before));
                self.s().guc.set(name, &value);
            }
            Node::LockStmt(l) => {
                block::require_transaction_block(self.s(), true, "LOCK TABLE")?;
                for rel in &l.relations {
                    let Node::RangeVar(rel) = rel else { return Err(unsupported(rel)) };
                    let name = rel.relname.as_deref().unwrap_or_default();
                    let wait = if l.nowait { WaitPolicy::Error } else { WaitPolicy::Block };
                    self.lock_table(name, l.mode, wait)?;
                }
            }
            Node::CreateStmt(_) | Node::IndexStmt(_) => {
                let txn = self.txn();
                let snapshot = txn.statement_snapshot(self.s())?;
                txn.push_snapshot(self.s(), snapshot);
                let made = self.make(stmt, true);
                txn.pop_snapshot(self.s());
                made?;
                if let Node::CreateStmt(c) = stmt {
                    let name = c.relation.as_ref().and_then(|r| r.relname.clone());
                    let name = name.unwrap_or_default();
                    self.made.lock().expect("the tables").numbers.remove(&name);
                }
                self.made.lock().expect("the tables").statements.push(one(stmt, text));
                self.seen += 1;
            }
            Node::DropStmt(d) => {
                let named = d.objects.iter().map(|o| match o {
                    Node::List(names) => names.last().map(name_of).unwrap_or_default(),
                    _ => name_of(o),
                });
                for name in named.map(str::to_owned).collect::<Vec<_>>() {
                    self.tables.remove(&name);
                }
            }
            _ => {
                let txn = self.txn();
                let snapshot = txn.statement_snapshot(self.s())?;
                txn.push_snapshot(self.s(), snapshot);
                let answer = self.rows(stmt);
                txn.pop_snapshot(self.s());
                return answer;
            }
        }
        Ok(Answer::Done)
    }

    fn constant(&mut self, node: &Node) -> String {
        match self.value(node, None) {
            Ok(value) => value.text().unwrap_or_default(),
            Err(e) => panic!("{e:?}"),
        }
    }

    fn transaction(&mut self, t: &TransactionStmt) -> SqlResult<()> {
        let gid = t.gid.clone().unwrap_or_default();
        let name = t.savepoint_name.clone().unwrap_or_default();
        let mut modes = TxnModes::default();
        for option in &t.options {
            let Node::DefElem(option) = option else { return Err(unsupported(option)) };
            let value = option.arg.as_ref().map(|a| self.constant(a)).unwrap_or_default();
            match option.defname.as_deref() {
                Some("transaction_isolation") => modes.isolation = block::isolation_named(&value),
                Some("transaction_read_only") => modes.read_only = Some(value != "0"),
                Some("transaction_deferrable") => modes.deferrable = Some(value != "0"),
                _ => return Err(unsupported(option)),
            }
        }
        let (txn, s) = (self.txn(), self.s());
        match t.kind {
            TransactionStmtKind::TransStmtBegin | TransactionStmtKind::TransStmtStart => {
                block::begin_transaction_block(s)?;
                txn.set_modes(s, modes)
            }
            TransactionStmtKind::TransStmtCommit => {
                block::end_transaction_block(s, false).map(drop)
            }
            TransactionStmtKind::TransStmtRollback => {
                block::user_abort_transaction_block(s, false)?;
                self.unset();
                Ok(())
            }
            TransactionStmtKind::TransStmtPrepare => {
                block::prepare_transaction_block(s, &gid).map(drop)
            }
            TransactionStmtKind::TransStmtCommitPrepared => txn.finish_prepared(s, &gid, true),
            TransactionStmtKind::TransStmtRollbackPrepared => txn.finish_prepared(s, &gid, false),
            TransactionStmtKind::TransStmtSavepoint => block::define_savepoint(s, &name),
            TransactionStmtKind::TransStmtRelease => block::release_savepoint(s, &name),
            TransactionStmtKind::TransStmtRollbackTo => block::rollback_to_savepoint(s, &name),
        }
    }

    pub fn table(&self, name: &str) -> SqlResult<Table> {
        let absent = || {
            let message = format!("relation \"{name}\" does not exist");
            SqlError::new(states::UNDEFINED_TABLE, message)
        };
        self.tables.get(name).cloned().ok_or_else(absent)
    }

    pub fn lock_table(&mut self, name: &str, mode: i32, wait: WaitPolicy) -> SqlResult<Table> {
        let table = self.table(name)?;
        let txn = self.txn();
        if txn.lock_table(self.s(), table.oid, mode, wait)? {
            return Ok(table);
        }
        let message = format!("could not obtain lock on relation \"{name}\"");
        Err(SqlError::new(states::LOCK_NOT_AVAILABLE, message))
    }

    pub fn rel(&mut self, oid: Oid) -> SqlResult<Rc<Relation>> {
        self.s().relation(oid)
    }

    pub fn next_number(&self, table: &str) -> i64 {
        let mut made = self.made.lock().expect("the tables");
        let last = made.numbers.entry(table.to_owned()).or_default();
        *last += 1;
        *last
    }

    /// Puts in the catalogs what others made.
    fn learn(&mut self) -> SqlResult<()> {
        let new = self.made.lock().expect("the tables").statements[self.seen..].to_vec();
        self.seen += new.len();
        for text in new {
            let list = raw_parse(self.s(), &text, RawParseMode::Default)?;
            let Some(Node::RawStmt(raw)) = list.first() else { continue };
            self.make(raw.stmt.as_ref().expect("a statement"), false)?;
        }
        Ok(())
    }

    /// Makes a table or an index in the catalogs of this session, and what it needs in the store if it is new.
    fn make(&mut self, stmt: &Node, new: bool) -> SqlResult<()> {
        let index = match stmt {
            Node::CreateStmt(c) => {
                let mut table = super::rows::table_of(c)?;
                let columns: Vec<_> =
                    table.columns.iter().map(|(name, kind)| (name.as_str(), *kind)).collect();
                let key: Vec<_> = table.key.iter().map(String::as_str).collect();
                table.oid = self.kit.table(&table.name, &columns, &key);
                let oid = table.oid;
                self.tables.insert(table.name.clone(), table);
                if new {
                    let rel = self.rel(oid)?;
                    let store = self.s().store();
                    store.create(self.s(), &rel)?;
                }
                let indexes = self.rel(oid)?.indexes.clone();
                indexes.first().map(|i| (oid, *i))
            }
            Node::IndexStmt(i) => {
                let name = i.relation.as_ref().and_then(|r| r.relname.as_deref()).unwrap_or("");
                let table = self.table(name)?;
                let column = |n: &Node| match n {
                    Node::IndexElem(e) => table.column(e.name.as_deref().unwrap_or("")),
                    _ => Err(unsupported(n)),
                };
                let columns = i.index_params.iter().map(|n| Ok(column(n)? as i16 + 1));
                let columns = columns.collect::<SqlResult<Vec<_>>>()?;
                let name = i.idxname.as_deref().unwrap_or("");
                Some((table.oid, self.kit.index(table.oid, name, &columns, i.unique)))
            }
            _ => return Err(unsupported(stmt)),
        };
        if let Some((table, index)) = index.filter(|_| new) {
            let (table, index) = (self.rel(table)?, self.rel(index)?);
            let store = self.s().store();
            store.build_index(self.s(), &table, &index)?;
        }
        Ok(())
    }

    pub fn wait_of(&self, clause: &LockingClause) -> WaitPolicy {
        wait_of(clause.wait_policy)
    }
}

/// The text of one of the statements of a text that make tables.
fn one(stmt: &Node, text: &str) -> String {
    let name = match stmt {
        Node::CreateStmt(c) => c.relation.as_ref().and_then(|r| r.relname.clone()),
        Node::IndexStmt(i) => i.idxname.clone(),
        _ => None,
    };
    let name = name.unwrap_or_default();
    let list = teseladb_rel_testkit::regress::statements(text);
    let of = |s: &&teseladb_rel_testkit::regress::Statement<'_>| {
        let mut words = s.text.split(|c: char| !(c.is_alphanumeric() || c == '_'));
        let makes = words.next().is_some_and(|w| w.eq_ignore_ascii_case("create"));
        makes && words.any(|w| w.eq_ignore_ascii_case(&name))
    };
    list.iter().find(of).map(|s| s.text.to_owned()).expect("the statement")
}

fn severity(severity: Severity) -> String {
    format!("{severity:?}").to_uppercase()
}
