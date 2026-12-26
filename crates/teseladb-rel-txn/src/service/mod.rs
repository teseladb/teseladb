//! The service of transactions of a session (027 `Txn`): the levels of isolation, the transactions inside others, the
//! snapshots and what is done at the end. The blocks of `BEGIN` and `COMMIT` are in [`crate::xact`].

mod state;

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_range::rows::sequence::State;
use teseladb_rel_core::commands::Commands;
use teseladb_rel_core::error::Severity;
use teseladb_rel_core::services::{
    EndHook, Isolation, PreparedEnd, SchemaInUse, Snapshot, TxnModes, WaitPolicy,
};
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, Txn, states};
use teseladb_rel_store::kv::{KvHandle, KvSource, ReadAt, See};

use crate::client::orders::Orders;
use crate::client::{Client, Mark};
use crate::kv::TxnKv;
use crate::locks::advisory::Advisory;
use crate::locks::node::NodeAsk;
use crate::locks::{ACCESS_EXCLUSIVE, Object, ROW_EXCLUSIVE, covers, lockers, tables};
use crate::port::Cluster;
use crate::shared::Shared;
use crate::xid::commit_ts;
use crate::{prepared, sequence};
pub use state::Snap;
pub(crate) use state::{Given, Timeouts};
use state::{Left, Level, Slot, Tx, outside, tx};

/// A mode of a lock of a table.
fn mode_of(mode: i32) -> SqlResult<u8> {
    let valid = u8::try_from(mode).ok().filter(|m| (1..=ACCESS_EXCLUSIVE).contains(m));
    valid.ok_or_else(|| SqlError::internal(format!("unrecognized lock mode: {mode}")))
}

/// The transactions over a cluster.
#[derive(Clone)]
pub struct Txns {
    cluster: Rc<dyn Cluster>,
    /// What ends what others leave with a prepared transaction, by kind.
    ends: Rc<[(&'static str, PreparedEnd)]>,
}

impl Txns {
    /// The transactions over a cluster.
    pub fn new(cluster: Rc<dyn Cluster>) -> Txns {
        Txns { cluster, ends: Rc::new([]) }
    }

    /// The same with what ends what others leave with a prepared transaction ([`Txn::keep_prepared`]), by kind.
    #[must_use]
    pub fn ending(self, ends: &[(&'static str, PreparedEnd)]) -> Txns {
        Txns { ends: ends.into(), ..self }
    }

    /// The service of the transaction in course.
    pub fn of(s: &mut Session) -> SqlResult<Txns> {
        Ok(tx(s)?.txns.clone())
    }

    /// The cluster.
    pub(crate) fn cluster(&self) -> &Rc<dyn Cluster> {
        &self.cluster
    }

    /// How many transactions are open one inside another.
    pub(crate) fn levels(&self, s: &mut Session) -> usize {
        s.slot::<Slot>().tx.as_ref().map_or(0, |tx| tx.levels.len())
    }

    /// The level of isolation, and whether it writes nothing.
    pub(crate) fn modes(&self, s: &mut Session) -> SqlResult<(Isolation, bool)> {
        let tx = tx(s)?;
        let read_only = tx.innermost()?.read_only;
        Ok((tx.isolation, read_only))
    }

    /// Whether the transaction already read or wrote.
    pub(crate) fn has_begun(&self, s: &mut Session) -> SqlResult<bool> {
        let tx = tx(s)?;
        Ok(tx.begun || tx.levels.len() > 1 || tx.client.borrow().xid_if_any().is_some())
    }

    /// Reads at a mark until the end.
    pub(crate) fn read_at(&self, s: &mut Session, mark: Rc<Mark>) -> SqlResult<()> {
        let tx = tx(s)?;
        tx.begun = true;
        let mut given = tx.given.borrow_mut();
        given.first = Some(mark);
        given.validated = tx.isolation == Isolation::Serializable;
        Ok(())
    }

    /// The locks of the tables of the transaction.
    pub(crate) fn tables(&self, s: &mut Session) -> SqlResult<Vec<(Object, u8)>> {
        Ok(tx(s)?.tables.all())
    }

    /// Whether it left snapshots for others.
    pub(crate) fn has_exported(&self, s: &mut Session) -> SqlResult<bool> {
        Ok(!tx(s)?.exports.is_empty())
    }

    /// What was left for the end of the transaction that is being prepared.
    pub(crate) fn kinds(&self, s: &mut Session) -> SqlResult<Vec<(String, Vec<u8>)>> {
        Ok(tx(s)?.kinds.clone())
    }

    /// The mark whose reads have to stand at the commit, in SERIALIZABLE.
    pub(crate) fn validated_mark(&self, s: &mut Session) -> SqlResult<Option<Rc<Mark>>> {
        let tx = tx(s)?;
        let first = tx.given.borrow().first.clone();
        Ok(first.filter(|_| tx.isolation == Isolation::Serializable))
    }

    /// Whether the transaction may end: it is the outermost one.
    fn outermost(&self, s: &mut Session) -> SqlResult<()> {
        match self.levels(s) {
            0 => Err(outside()),
            1 => Ok(()),
            _ => {
                let message = "a transaction cannot commit with others open inside";
                Err(SqlError::internal(message))
            }
        }
    }

    /// The locks of the session have to be its own until its transaction ends.
    fn beat_advisory(&self, s: &mut Session) -> SqlResult<()> {
        match &s.slot::<Slot>().advisory {
            Some(a) => a.client().borrow_mut().beat(),
            None => Ok(()),
        }
    }

    /// Notes a snapshot that ends with the transaction.
    pub(crate) fn note_export(&self, s: &mut Session, name: String) -> SqlResult<()> {
        tx(s)?.exports.push(name);
        Ok(())
    }

    /// Locks a table for the transaction of a depth: whether it has it.
    fn lock_table_at(
        &self,
        s: &mut Session,
        table: Oid,
        mode: u8,
        wait: WaitPolicy,
        depth: usize,
    ) -> SqlResult<bool> {
        let object = tables::relation(s.database, table);
        let waits = Timeouts::of(s).waits(wait);
        let tx = tx(s)?;
        if tx.tables.again(object, mode, depth) {
            return Ok(true);
        }
        // Whoever started this one has the table until this one ends.
        if tx.lent.iter().any(|(lent, held)| *lent == object && covers(*held, mode)) {
            return Ok(true);
        }
        let waits = crate::client::Waits { more: tx.tables.any(object), ..waits };
        let taken = tables::take(&mut tx.client.borrow_mut(), object, mode, waits)?;
        if let Some(order) = taken {
            tx.tables.add(object, mode, order, depth);
        }
        Ok(taken.is_some())
    }

    /// Locks a sequence in use until the end, once: the outermost transaction has it.
    pub(crate) fn lock_sequence(&self, s: &mut Session, sequence: Oid) -> SqlResult<()> {
        let object = tables::relation(s.database, sequence);
        if tx(s)?.tables.has(object, ROW_EXCLUSIVE, 1) {
            return Ok(());
        }
        self.lock_table_at(s, sequence, ROW_EXCLUSIVE, WaitPolicy::Block, 1).map(drop)
    }

    /// Does something with the locks the sessions agree on. They are out of the session meanwhile, which may wait.
    pub(crate) fn advisory<T>(
        &self,
        s: &mut Session,
        run: impl FnOnce(&mut Advisory) -> SqlResult<T>,
    ) -> SqlResult<T> {
        let schema = s.slot::<SchemaInUse>().clone();
        let state = s.slot::<Slot>();
        let mut advisory =
            state.advisory.take().unwrap_or_else(|| Advisory::new(self.cluster.clone()));
        advisory.client().borrow_mut().works_at(schema);
        if let Some(tx) = &state.tx {
            Client::pair(&tx.client, advisory.client());
        }
        let result = run(&mut advisory);
        s.slot::<Slot>().advisory = Some(advisory);
        result
    }

    /// Takes a lock the sessions agree on, of the transaction or of the session: whether it has it.
    pub(crate) fn lock_advisory(
        &self,
        s: &mut Session,
        object: Object,
        mode: u8,
        of_transaction: bool,
        wait: WaitPolicy,
    ) -> SqlResult<bool> {
        let waits = Timeouts::of(s).waits(wait);
        let depth = of_transaction.then(|| self.levels(s));
        self.advisory(s, |a| a.take(object, mode, depth, waits))
    }

    /// The session ends: its transaction is undone and it keeps nothing.
    ///
    /// # Errors
    ///
    /// The ranges did not answer. What it had goes when others find that it no longer says that it lives.
    pub fn close(&self, s: &mut Session) -> SqlResult<()> {
        let undone = if self.levels(s) > 0 { self.rollback(s) } else { Ok(()) };
        let released = match s.slot::<Slot>().advisory.take() {
            Some(mut a) => a.release_all(),
            None => Ok(()),
        };
        let session = self.cluster.session();
        self.cluster.unlock(NodeAsk::LeaveAll { session }, true);
        undone.and(released)
    }

    /// The transaction is over.
    fn gone(&self, s: &mut Session, committed: bool) {
        if s.slot::<Slot>().advisory.is_some() {
            // What the ranges did not release now goes with the next beat.
            let _ = self.advisory(s, |a| a.undo(1));
        }
        if let Some(mut tx) = s.slot::<Slot>().tx.take() {
            tx.tables.end(&*self.cluster);
            tx.exports.iter().for_each(|name| self.cluster.forget_export(name));
            for hook in std::mem::take(&mut tx.after) {
                // How it ended is decided: an error here does not change it, and the client hears of both.
                if let Err(e) = hook(s, committed) {
                    s.notice(SqlError { severity: Severity::Warning, ..e });
                }
            }
        }
    }

    /// The transaction over the ranges of the one in course.
    pub fn client(&self, s: &mut Session) -> SqlResult<Rc<RefCell<Client>>> {
        Ok(tx(s)?.client.clone())
    }

    /// Who holds in the ranges what outlives the transactions of the session, if it has something.
    pub fn holder(&self, s: &mut Session) -> Option<Rc<RefCell<Client>>> {
        s.slot::<Slot>().advisory.as_ref().map(|a| a.client().clone())
    }

    /// The snapshot the statement in course reads at.
    pub fn active(&self, s: &mut Session) -> SqlResult<Rc<Snap>> {
        let active = tx(s)?.active.last().cloned();
        active.ok_or_else(|| SqlError::internal("cannot read without an active snapshot"))
    }

    /// Says that a transaction that waits for its client goes on. The server calls it for each session every second: one
    /// that says nothing for five is undone by whoever waits for it.
    ///
    /// # Errors
    ///
    /// Another node undid it.
    pub fn beat(&self, s: &mut Session) -> SqlResult<()> {
        let state = s.slot::<Slot>();
        if let Some(a) = &mut state.advisory {
            a.client().borrow_mut().beat()?;
            a.sweep()?;
        }
        match &state.tx {
            Some(tx) => tx.client.clone().borrow_mut().beat(),
            None => Ok(()),
        }
    }

    /// Runs what the innermost level, which another one holds, left for its end, in the order it was left. What those leave
    /// is for the one that holds it. If one fails, those after it are left for when the level is undone.
    fn close_level(s: &mut Session, commit: bool) -> SqlResult<()> {
        let level = tx(s)?.innermost()?;
        level.closing = true;
        let told = std::mem::take(&mut level.told).into_iter();
        let mut hooks =
            told.chain(std::mem::take(&mut level.hooks)).chain(std::mem::take(&mut level.last));
        let result = hooks.by_ref().try_for_each(|left| (left.hook)(s, commit));
        if let Some(level) = tx(s)?.levels.last_mut() {
            level.closing = false;
            level.hooks = hooks.collect();
        }
        result
    }

    /// Runs what the transaction left for its commit, in the order it was left, with what those leave too, and then what goes
    /// last, one at a time: what each of them leaves goes before the next one. If one fails,
    /// those after it are left for when it is undone.
    fn run_hooks(s: &mut Session) -> SqlResult<()> {
        loop {
            let level = tx(s)?.innermost()?;
            if level.hooks.is_empty() {
                if level.last.is_empty() {
                    return Ok(());
                }
                let next = level.last.remove(0);
                level.hooks.push(next);
            }
            let mut hooks = std::mem::take(&mut level.hooks).into_iter();
            while let Some(left) = hooks.next() {
                tx(s)?.telling = left.of_level;
                let result = (left.hook)(s, true);
                let tx = tx(s)?;
                tx.telling = false;
                if result.is_err() {
                    let level = tx.innermost()?;
                    level.hooks = hooks.chain(std::mem::take(&mut level.hooks)).collect();
                    return result;
                }
            }
        }
    }

    /// The mark of a new statement.
    fn mark(&self, s: &mut Session) -> SqlResult<Rc<Mark>> {
        let cluster = &*self.cluster;
        let tx = tx(s)?;
        if tx.isolation < Isolation::RepeatableRead {
            return Mark::now(cluster, false);
        }
        let mut given = tx.given.borrow_mut();
        given.validated = tx.isolation == Isolation::Serializable;
        if let Some(first) = &given.first {
            return Ok(first.clone());
        }
        let first = Mark::fixed(cluster)?;
        given.first = Some(first.clone());
        given.fresh = true;
        Ok(first)
    }
}

impl KvSource for Txns {
    fn kv(&self, s: &mut Session) -> SqlResult<KvHandle> {
        let now = Timeouts::of(s);
        let tx = tx(s)?;
        // A handle taken before reads the variables as they are now.
        tx.timeouts.set(now);
        let (given, timeouts) = (tx.given.clone(), tx.timeouts.clone());
        let kv = TxnKv::new(self.cluster.clone(), tx.client.clone(), given, timeouts);
        Ok(Rc::new(RefCell::new(kv)))
    }

    fn at(&self, s: &mut Session) -> SqlResult<ReadAt> {
        let snap = self.active(s)?;
        let txn = tx(s)?.client.borrow().xid_if_any().unwrap_or(0);
        Ok(ReadAt { txn, mark: snap.mark.name(), order: snap.order, see: See::Snapshot })
    }
}

impl Txn for Txns {
    fn begin(
        &self,
        s: &mut Session,
        isolation: Isolation,
        read_only: bool,
        deferrable: bool,
    ) -> SqlResult<()> {
        let schema = s.slot::<SchemaInUse>().clone();
        let state = s.slot::<Slot>();
        if state.tx.is_some() {
            return Err(SqlError::new(
                states::ACTIVE_SQL_TRANSACTION,
                "there is already a transaction in progress",
            ));
        }
        let tx = Tx::new(self.clone(), isolation, read_only, deferrable);
        tx.client.borrow_mut().works_at(schema);
        if let Some(a) = &state.advisory {
            Client::pair(&tx.client, a.client());
        }
        state.tx = Some(tx);
        *s.slot::<Commands>() = Commands::default();
        Ok(())
    }

    fn commit(&self, s: &mut Session) -> SqlResult<()> {
        self.outermost(s)?;
        Txns::run_hooks(s)?;
        self.beat_advisory(s)?;
        commit_ts::stamp(self, s)?;
        let xid = self.client(s)?.borrow().xid_if_any();
        let reads = self.validated_mark(s)?;
        let soon = s.guc.get("synchronous_commit") == Some("off");
        self.client(s)?.borrow_mut().commit(reads.as_deref(), soon)?;
        commit_ts::trim(self, s, xid);
        self.gone(s, true);
        Ok(())
    }

    fn rollback(&self, s: &mut Session) -> SqlResult<()> {
        // Everything ends, whatever fails on the way; the first error is told.
        let mut result = Ok(());
        while self.levels(s) > 0 {
            let hooks = Txns::close_level(s, false);
            result = result.and(hooks);
            let tx = tx(s)?;
            tx.levels.pop();
            if tx.levels.is_empty() {
                let ended = tx.client.clone().borrow_mut().abort();
                // The answer to its commit was lost, and it was made.
                let unknown = states::TRANSACTION_RESOLUTION_UNKNOWN;
                self.gone(s, ended.as_ref().is_err_and(|e| e.code == unknown));
                return result.and(ended);
            }
        }
        result
    }

    fn sub_begin(&self, s: &mut Session) -> SqlResult<()> {
        let tx = tx(s)?;
        let read_only = tx.innermost()?.read_only;
        tx.client.borrow_mut().orders.open();
        let active = tx.active.len();
        tx.levels.push(Level { read_only, active, ..Level::default() });
        Ok(())
    }

    fn sub_commit(&self, s: &mut Session) -> SqlResult<()> {
        if self.depth(s) < 2 {
            return Err(outside());
        }
        Txns::close_level(s, true)?;
        let tx = tx(s)?;
        let depth = tx.levels.len();
        tx.levels.pop();
        tx.client.borrow_mut().orders.release();
        tx.tables.join(depth);
        if let Some(a) = &mut s.slot::<Slot>().advisory {
            a.join(depth);
        }
        Ok(())
    }

    fn sub_abort(&self, s: &mut Session) -> SqlResult<()> {
        if self.depth(s) < 2 {
            return Err(outside());
        }
        let hooks = Txns::close_level(s, false);
        let tx = tx(s)?;
        if let Some(level) = tx.levels.pop() {
            tx.active.truncate(level.active);
        }
        let depth = tx.levels.len() + 1;
        let undone = tx.client.clone().borrow_mut().undo();
        tx.tables.undo(&*self.cluster, depth);
        let released = match &mut s.slot::<Slot>().advisory {
            Some(a) => a.undo(depth),
            None => Ok(()),
        };
        hooks.and(undone).and(released)
    }

    fn depth(&self, s: &mut Session) -> usize {
        s.slot::<Slot>().tx.as_ref().map_or(0, Tx::depth)
    }

    fn isolation(&self, s: &mut Session) -> Isolation {
        s.slot::<Slot>().tx.as_ref().map_or_else(Isolation::default, |tx| tx.isolation)
    }

    fn read_only(&self, s: &mut Session) -> bool {
        let tx = s.slot::<Slot>().tx.as_mut();
        tx.and_then(|tx| tx.innermost().ok()).is_some_and(|l| l.read_only)
    }

    /// `GetTopReadOnlyTransactionNestLevel`. What is inside one that writes nothing does not write either.
    fn read_only_depth(&self, s: &mut Session) -> usize {
        let first = |tx: &Tx| tx.levels.iter().position(|level| level.read_only);
        s.slot::<Slot>().tx.as_ref().and_then(first).map_or(0, |at| at + 1)
    }

    fn statement_snapshot(&self, s: &mut Session) -> SqlResult<Snapshot> {
        let mark = self.mark(s)?;
        let tx = tx(s)?;
        tx.begun = true;
        Ok(Snapshot(tx.give(mark)))
    }

    fn catalog_snapshot(&self, s: &mut Session) -> SqlResult<Snapshot> {
        let mark = Mark::now(&*self.cluster, false)?;
        Ok(Snapshot(tx(s)?.give(mark)))
    }

    fn active_snapshot(&self, s: &mut Session) -> SqlResult<Snapshot> {
        Ok(Snapshot(self.active(s)?))
    }

    fn push_snapshot(&self, s: &mut Session, snapshot: Snapshot) {
        // One of another service has nowhere to go: whoever reads next is told that there is none.
        if let (Ok(tx), Ok(snap)) = (tx(s), Snap::of(&snapshot)) {
            tx.active.push(snap);
        }
    }

    fn pop_snapshot(&self, s: &mut Session) {
        if let Some(tx) = &mut s.slot::<Slot>().tx {
            tx.active.pop();
        }
    }

    fn update_active_snapshot(&self, s: &mut Session) -> SqlResult<()> {
        let mark = self.active(s)?.mark.clone();
        let tx = tx(s)?;
        let snap = tx.give(mark);
        tx.active.pop();
        tx.active.push(snap);
        Ok(())
    }

    fn command_counter_increment(&self, s: &mut Session) -> SqlResult<()> {
        let client = tx(s)?.client.clone();
        let mut client = client.borrow_mut();
        client.orders.advance();
        let xid = client.xid_if_any().unwrap_or(0);
        s.slot::<Commands>().advance(xid, client.orders.seen());
        let tx = tx(s)?;
        // What a statement runs inside comes before: the check of a key has its own error.
        if !tx.active.is_empty() {
            return Ok(());
        }
        let first = {
            let mut given = tx.given.borrow_mut();
            let is_old = !std::mem::take(&mut given.fresh) && given.validated;
            given.first.clone().filter(|_| is_old)
        };
        // One that cannot commit any more hears of it in the statement that wrote, not at its end.
        first.map_or(Ok(()), |mark| client.prove(&mark))
    }

    fn xid(&self, s: &mut Session) -> SqlResult<u64> {
        self.client(s)?.borrow_mut().xid()
    }

    fn lock_table(
        &self,
        s: &mut Session,
        table: Oid,
        mode: i32,
        wait: WaitPolicy,
    ) -> SqlResult<bool> {
        let depth = self.levels(s);
        self.lock_table_at(s, table, mode_of(mode)?, wait, depth)
    }

    fn wait_for_lockers(&self, s: &mut Session, table: Oid, mode: i32) -> SqlResult<()> {
        let object = tables::relation(s.database, table);
        let waits = Timeouts::of(s).waits(WaitPolicy::Block);
        let client = self.client(s)?;
        let mut client = client.borrow_mut();
        lockers::wait(&mut client, object, mode_of(mode)?, waits)
    }

    fn unlock_table(&self, s: &mut Session, table: Oid, mode: i32) {
        let object = tables::relation(s.database, table);
        if let (Ok(mode), Ok(tx)) = (mode_of(mode), tx(s)) {
            // One that the ranges did not release goes with the transaction.
            let _ = tx.tables.release(&mut tx.client.borrow_mut(), object, mode);
        }
    }

    fn sequence_next(&self, s: &mut Session, sequence: Oid) -> SqlResult<i64> {
        sequence::next(self, s, sequence, false)
    }

    fn sequence_set(
        &self,
        s: &mut Session,
        sequence: Oid,
        value: i64,
        called: bool,
    ) -> SqlResult<()> {
        sequence::set(self, s, sequence, State { value, called }, false)
    }

    fn sequence_last(&self, s: &mut Session, sequence: Oid) -> SqlResult<(i64, bool)> {
        let (state, _) = sequence::last(self, s, sequence)?;
        Ok((state.value, state.called))
    }

    fn sequence_log_count(&self, s: &mut Session, sequence: Oid) -> SqlResult<i64> {
        Ok(sequence::last(self, s, sequence)?.1)
    }

    fn at_end(&self, s: &mut Session, hook: EndHook) {
        if let Some(level) = s.slot::<Slot>().tx.as_mut().and_then(|tx| tx.levels.first_mut()) {
            level.hooks.push(Left { hook, of_level: false });
        }
    }

    fn at_last(&self, s: &mut Session, hook: EndHook) {
        if let Some(level) = s.slot::<Slot>().tx.as_mut().and_then(|tx| tx.levels.first_mut()) {
            level.last.push(Left { hook, of_level: false });
        }
    }

    fn after_end(&self, s: &mut Session, hook: EndHook) {
        if let Some(tx) = &mut s.slot::<Slot>().tx {
            tx.after.push(hook);
        }
    }

    fn at_sub_end(&self, s: &mut Session, hook: EndHook) -> SqlResult<()> {
        let tx = tx(s)?;
        let told = tx.telling && tx.depth() == 1;
        let level = tx.innermost()?;
        let left = Left { hook, of_level: true };
        if told {
            level.told.push(left)
        } else {
            level.hooks.push(left)
        }
        Ok(())
    }

    fn deferrable(&self, s: &mut Session) -> bool {
        s.slot::<Slot>().tx.as_ref().is_some_and(|tx| tx.deferrable)
    }

    fn preparing(&self, s: &mut Session) -> bool {
        s.slot::<Slot>().tx.as_ref().is_some_and(|tx| tx.preparing)
    }

    fn cannot_prepare(&self, s: &mut Session, why: SqlError) {
        if let Some(tx) = &mut s.slot::<Slot>().tx {
            tx.cannot.get_or_insert(why);
        }
    }

    fn keep_prepared(&self, s: &mut Session, kind: &'static str, bytes: Vec<u8>) -> SqlResult<()> {
        tx(s)?.kinds.push((kind.to_owned(), bytes));
        Ok(())
    }

    fn prepare(&self, s: &mut Session, name: &str) -> SqlResult<()> {
        self.outermost(s)?;
        tx(s)?.preparing = true;
        Txns::run_hooks(s)?;
        if let Some(why) = tx(s)?.cannot.take() {
            return Err(why);
        }
        self.beat_advisory(s)?;
        commit_ts::stamp(self, s)?;
        prepared::prepare(self, s, name)?;
        self.gone(s, true);
        Ok(())
    }

    fn finish_prepared(&self, s: &mut Session, name: &str, commit: bool) -> SqlResult<()> {
        prepared::finish(self, s, name, commit, &self.ends)
    }

    fn import_snapshot(&self, s: &mut Session, id: &str) -> SqlResult<()> {
        crate::snapshot::import(self, s, id)
    }

    fn share(&self, s: &mut Session) -> SqlResult<Option<Vec<u8>>> {
        let snap = self.active(s)?;
        let commands = s.slot::<Commands>().clone();
        let tx = tx(s)?;
        let mut client = tx.client.borrow_mut();
        // What others read for a SERIALIZABLE one would not be validated with what it read.
        let alone = tx.isolation == Isolation::Serializable || client.is_reader();
        if alone || !client.make_certain(&snap.mark)? {
            return Ok(None);
        }
        client.land_for_others()?;
        let shared = Shared {
            xid: client.xid_if_any().unwrap_or(0),
            at: snap.mark.ts(),
            order: snap.order,
            undone: client.orders.undone().clone(),
            keeps_mark: tx.isolation == Isolation::RepeatableRead,
            tables: tx.tables.all(),
            commands,
        };
        Ok(Some(shared.encode()))
    }

    fn join(&self, s: &mut Session, shared: &[u8]) -> SqlResult<()> {
        let shared = Shared::decode(shared).map_err(|e| {
            SqlError::internal(format!("the transaction of a parallel query: {e:?}"))
        })?;
        self.begin(s, shared.isolation(), true, false)?;
        *s.slot::<Commands>() = shared.commands;
        let orders = Orders::up_to(shared.order, shared.undone);
        let tx = tx(s)?;
        *tx.client.borrow_mut() = Client::reader(self.cluster.clone(), shared.xid, orders);
        tx.lent = shared.tables;
        tx.begun = true;
        let mark = Mark::of(shared.at);
        if shared.keeps_mark {
            tx.given.borrow_mut().first = Some(mark.clone());
        }
        let snap = tx.give(mark);
        tx.active.push(snap);
        Ok(())
    }

    fn wait_for(&self, s: &mut Session, xid: u64) -> SqlResult<()> {
        let at = ReadAt::default();
        let kv = self.kv(s)?;
        let ended = kv.borrow_mut().wait_for(at, xid, WaitPolicy::Block)?;
        debug_assert!(ended, "it waits until it ends");
        Ok(())
    }

    fn set_modes(&self, s: &mut Session, modes: TxnModes) -> SqlResult<()> {
        let tx = tx(s)?;
        tx.isolation = modes.isolation.unwrap_or(tx.isolation);
        tx.deferrable = modes.deferrable.unwrap_or(tx.deferrable);
        let level = tx.innermost()?;
        level.read_only = modes.read_only.unwrap_or(level.read_only);
        Ok(())
    }
}
