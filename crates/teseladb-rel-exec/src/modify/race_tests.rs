//! Rows that other transactions change just before a statement gets to them. The errors are those of the reference.

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_rel_core::services::{
    Built, Isolation, Placement, RowId, RowLock, RowScan, ScanSpec, StoredRow, WaitPolicy,
    WriteOutcome,
};
use teseladb_rel_core::{Oid, Relation, Row, Services, Session, SqlResult, Store, states};
use teseladb_rel_nodes::{
    CmdType, LockClauseStrength, LockRows, LockWaitPolicy, ModifyTable, Node, OnConflictAction,
    Plan, PlanRowMark, PlannedStmt, RowMarkType,
};
use teseladb_rel_testkit::Kit;

use super::tests::{
    Values, contents, equal, functions, insert, kit, new, old, on_conflict, places, prepared,
    remove, row, run, statement, update, whole, write,
};
use crate::node::tests::{LT, PLUS, int, op, var};

/// A store in which another transaction changes a row just before the first write to it, or takes it away.
struct Racing {
    inner: Rc<dyn Store>,
    /// What the row has afterwards.
    race: RefCell<Option<Option<Row>>>,
    /// The rows written so far, when the command sees none of what it writes.
    written: Option<RefCell<Vec<RowId>>>,
}

impl Racing {
    fn meet(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        id: &RowId,
    ) -> SqlResult<Option<WriteOutcome>> {
        if let Some(written) = &self.written {
            if written.borrow().contains(id) {
                return Ok(Some(WriteOutcome::SelfModified));
            }
            written.borrow_mut().push(id.clone());
        }
        match self.race.borrow_mut().take() {
            None => Ok(None),
            Some(Some(row)) => {
                self.inner.update(s, rel, id, &row, WaitPolicy::Block)?;
                Ok(Some(WriteOutcome::Updated(id.clone())))
            }
            Some(None) => {
                self.inner.delete(s, rel, id, WaitPolicy::Block)?;
                let away = s.slot::<Away>().0;
                Ok(Some(if away { WriteOutcome::MovedAway } else { WriteOutcome::Deleted }))
            }
        }
    }
}

type Rel = Rc<Relation>;

/// Whether another transaction holds the rows, and goes on holding them.
#[derive(Default)]
struct Held(bool);

/// Whether the transaction sees the rows as they were before another one changed them.
#[derive(Default)]
struct Older(bool);

/// Whether the other transaction takes the row to another partition.
#[derive(Default)]
pub(super) struct Away(pub bool);

/// How many rows went to another partition.
#[derive(Default)]
pub(super) struct MovedOff(pub u32);

/// The places a row of the transaction is no longer in.
#[derive(Default)]
pub(super) struct Left(pub Vec<RowId>);

impl Store for Racing {
    fn scan(&self, s: &mut Session, rel: &Rel, spec: ScanSpec) -> SqlResult<Box<dyn RowScan>> {
        self.inner.scan(s, rel, spec)
    }
    fn fetch(&self, s: &mut Session, rel: &Rel, id: &RowId) -> SqlResult<Option<StoredRow>> {
        // The transaction does not see what others did after it started.
        if s.slot::<Reading>().0 == ["latest", "statement"] {
            return Ok(None);
        }
        let row = self.inner.fetch(s, rel, id)?;
        let older = u64::from(s.slot::<Older>().0);
        Ok(row.map(|row| StoredRow { xmin: row.xmin - older, ..row }))
    }
    fn fetch_latest(&self, s: &mut Session, rel: &Rel, id: &RowId) -> SqlResult<Option<StoredRow>> {
        self.inner.fetch_latest(s, rel, id)
    }
    fn insert(
        &self,
        s: &mut Session,
        rel: &Rel,
        row: &Row,
        arbiters: Option<&[Oid]>,
    ) -> SqlResult<WriteOutcome> {
        self.inner.insert(s, rel, row, arbiters)
    }
    fn update(
        &self,
        s: &mut Session,
        rel: &Rel,
        id: &RowId,
        row: &Row,
        wait: WaitPolicy,
    ) -> SqlResult<WriteOutcome> {
        match self.meet(s, rel, id)? {
            Some(outcome) => Ok(outcome),
            None => self.inner.update(s, rel, id, row, wait),
        }
    }
    fn delete(
        &self,
        s: &mut Session,
        rel: &Rel,
        id: &RowId,
        wait: WaitPolicy,
    ) -> SqlResult<WriteOutcome> {
        match self.meet(s, rel, id)? {
            Some(outcome) => Ok(outcome),
            None => self.inner.delete(s, rel, id, wait),
        }
    }
    fn move_away(
        &self,
        s: &mut Session,
        rel: &Rel,
        id: &RowId,
        wait: WaitPolicy,
    ) -> SqlResult<WriteOutcome> {
        s.slot::<MovedOff>().0 += 1;
        self.delete(s, rel, id, wait)
    }
    fn lock(
        &self,
        s: &mut Session,
        rel: &Rel,
        id: &RowId,
        lock: RowLock,
        wait: WaitPolicy,
    ) -> SqlResult<WriteOutcome> {
        if s.slot::<Held>().0 && wait != WaitPolicy::Block {
            return Ok(WriteOutcome::WouldBlock);
        }
        if self.written.is_some() && lock == RowLock::KeyShare {
            // The rows of this store stay in their place: only a test says that one is somewhere else.
            let left = s.slot::<Left>().0.contains(id);
            return Ok(if left {
                WriteOutcome::SelfModified
            } else {
                WriteOutcome::Done(id.clone())
            });
        }
        match self.meet(s, rel, id)? {
            Some(outcome) => Ok(outcome),
            None => self.inner.lock(s, rel, id, lock, wait),
        }
    }
    fn create(&self, s: &mut Session, rel: &Rel) -> SqlResult<()> {
        self.inner.create(s, rel)
    }
    fn drop(&self, s: &mut Session, rel: &Rel) -> SqlResult<()> {
        Store::drop(&*self.inner, s, rel)
    }
    fn truncate(&self, s: &mut Session, rel: &Rel) -> SqlResult<()> {
        self.inner.truncate(s, rel)
    }
    fn build_index(&self, s: &mut Session, table: &Rel, index: &Rel) -> SqlResult<Option<Built>> {
        self.inner.build_index(s, table, index)
    }
    fn placement(&self, s: &mut Session, rel: &Rel) -> SqlResult<Placement> {
        self.inner.placement(s, rel)
    }
}

/// The snapshots in use, by name, when the transactions of the session give them one.
#[derive(Default)]
pub(super) struct Reading(pub Vec<&'static str>);

/// The services with a store in which the transaction sees no row at its own snapshot.
pub(super) fn unseen(services: Services) -> Services {
    let (inner, race) = (services.store.clone(), RefCell::default());
    Services { store: Rc::new(Racing { inner, race, written: None }), ..services }
}

/// The table in a session whose first write to a row meets another transaction, which leaves the row with this `n`.
pub(super) fn race(n: Option<i32>) -> (Kit, Oid) {
    let row = n.map(|n| Row(vec![Some(1.into()), Some(n.into()), Some((n + 1).into())]));
    prepared(raced(row))
}

/// A session whose first write to a row meets another transaction, which leaves this one in its place.
pub(super) fn raced(row: Option<Row>) -> Kit {
    Kit::with(&functions(), |mut services| {
        let race = RefCell::new(Some(row));
        services.store = Rc::new(Racing { inner: services.store.clone(), race, written: None });
        services
    })
}

/// A session in which a command does not see what it writes.
pub(super) fn blind() -> Kit {
    Kit::with(&functions(), |mut services| {
        let (inner, race) = (services.store.clone(), RefCell::default());
        services.store = Rc::new(Racing { inner, race, written: Some(RefCell::default()) });
        services
    })
}

/// `update m set n = n + 1 where id = 1 and n < 15`
fn small() -> ModifyTable {
    let mut node = update(
        2,
        op(PLUS, var(1, 2), int(1)),
        Some(equal(var(1, 1), int(1))),
        vec![old(2), new(2)],
    );
    if let Some(Node::SeqScan(scan)) = &mut node.plan.lefttree {
        scan.scan.plan.qual.push(op(LT, var(1, 2), int(15)));
    }
    node
}

#[test]
fn a_row_another_transaction_changed_is_looked_at_again() {
    // The new value still meets the condition, and it is the one the update starts from.
    let (mut kit, m) = race(Some(12));
    assert_eq!(write(&mut kit, m, small()), Ok((vec![row([12, 13])], 1)));
    // It does not meet it any more.
    let (mut kit, m) = race(Some(50));
    assert_eq!(write(&mut kit, m, small()), Ok((vec![], 0)));
    assert_eq!(contents(&mut kit, m)[0], row([1, 50, 51]));
    // It is not there any more.
    let (mut kit, m) = race(None);
    assert_eq!(write(&mut kit, m, small()), Ok((vec![], 0)));

    let ten = || Some(equal(var(1, 2), int(10)));
    let (mut kit, m) = race(Some(12));
    assert_eq!(write(&mut kit, m, remove(ten(), whole())), Ok((vec![], 0)));
    let (mut kit, m) = race(Some(12));
    let first = Some(equal(var(1, 1), int(1)));
    assert_eq!(write(&mut kit, m, remove(first, whole())), Ok((vec![row([1, 12, 13])], 1)));
}

#[test]
fn a_transaction_of_one_snapshot_fails_instead() {
    for (n, text) in [
        (Some(12), "could not serialize access due to concurrent update"),
        (None, "could not serialize access due to concurrent delete"),
    ] {
        let (mut kit, m) = race(n);
        let s = &mut kit.session;
        s.txn().begin(s, Isolation::RepeatableRead, false, false).unwrap();
        let error = write(&mut kit, m, small()).unwrap_err();
        assert_eq!((error.code, &*error.message), (states::T_R_SERIALIZATION_FAILURE, text));
    }
}

#[test]
fn a_row_that_another_transaction_moved_to_another_partition_is_an_error() {
    let moved =
        "tuple to be locked was already moved to another partition due to concurrent update";
    let one_snapshot = "could not serialize access due to concurrent update";
    let statements: [fn(&mut Kit, Oid) -> SqlResult<()>; 3] = [
        |kit, m| write(kit, m, small()).map(drop),
        |kit, m| write(kit, m, remove(Some(equal(var(1, 1), int(1))), vec![])).map(drop),
        |kit, m| locked(kit, m).map(drop),
    ];
    for (level, text) in
        [(Isolation::ReadCommitted, moved), (Isolation::RepeatableRead, one_snapshot)]
    {
        for run in statements {
            let (mut kit, m) = race(None);
            let s = &mut kit.session;
            s.txn().begin(s, level, false, false).unwrap();
            s.slot::<Away>().0 = true;
            let error = run(&mut kit, m).unwrap_err();
            assert_eq!((error.code, &*error.message), (states::T_R_SERIALIZATION_FAILURE, text));
        }
    }
}

/// `select id, n from m where n < 15 for update`
pub(super) fn for_update() -> Node {
    for_update_waiting(LockWaitPolicy::LockWaitBlock)
}

fn for_update_waiting(wait_policy: LockWaitPolicy) -> Node {
    let below = places(vec![var(1, 1), var(1, 2)], Some(op(LT, var(1, 2), int(15))), "ctid1");
    let plan = Plan {
        targetlist: below.plan().unwrap().targetlist.clone(),
        lefttree: Some(below),
        ..Plan::default()
    };
    let mark = PlanRowMark {
        rti: 1,
        prti: 1,
        rowmark_id: 1,
        mark_type: RowMarkType::RowMarkExclusive,
        strength: LockClauseStrength::LcsForupdate,
        wait_policy,
        ..PlanRowMark::default()
    };
    LockRows { plan, row_marks: vec![mark.clone().into()], ..LockRows::default() }.into()
}

fn locked(kit: &mut Kit, m: Oid) -> SqlResult<Vec<Values>> {
    locked_waiting(kit, m, LockWaitPolicy::LockWaitBlock)
}

fn locked_waiting(kit: &mut Kit, m: Oid, wait: LockWaitPolicy) -> SqlResult<Vec<Values>> {
    let stmt = statement(m, CmdType::CmdSelect, for_update_waiting(wait));
    let row_marks = vec![PlanRowMark { rti: 1, prti: 1, ..PlanRowMark::default() }.into()];
    run(kit, PlannedStmt { row_marks, ..stmt }).map(|(rows, _)| rows)
}

#[test]
fn a_locked_row_is_given_as_it_is_now() {
    let (mut kit, m) = kit();
    assert_eq!(locked(&mut kit, m), Ok(vec![row([1, 10])]));
    let (mut kit, m) = race(Some(12));
    assert_eq!(locked(&mut kit, m), Ok(vec![row([1, 12])]));
    let (mut kit, m) = race(Some(50));
    assert_eq!(locked(&mut kit, m), Ok(vec![]));
    let (mut kit, m) = race(None);
    assert_eq!(locked(&mut kit, m), Ok(vec![]));
}

#[test]
fn a_row_that_another_holds_is_left_out_or_is_an_error() {
    let (mut kit, m) = race(Some(12));
    kit.session.slot::<Held>().0 = true;
    assert_eq!(locked_waiting(&mut kit, m, LockWaitPolicy::LockWaitSkip), Ok(vec![]));
    let error = locked_waiting(&mut kit, m, LockWaitPolicy::LockWaitError).unwrap_err();
    let text = "could not obtain lock on row in relation \"m\"";
    assert_eq!((error.code, &*error.message), (states::LOCK_NOT_AVAILABLE, text));
}

#[test]
fn a_repeated_key_of_a_row_that_changed_since_is_an_error() {
    use OnConflictAction::{OnconflictNothing, OnconflictSelect};
    for (action, older) in
        [OnconflictNothing, OnconflictSelect].map(|a| [(a, false), (a, true)]).concat()
    {
        let (mut kit, m) = prepared(Kit::with(&functions(), unseen));
        let s = &mut kit.session;
        s.txn().begin(s, Isolation::RepeatableRead, false, false).unwrap();
        s.slot::<Older>().0 = older;
        let node = insert(&[(1, Some(5))], vec![var(1, 1)]);
        let node = on_conflict(&mut kit, m, action, node);
        let code = write(&mut kit, m, node).err().map(|e| e.code);
        assert_eq!(code, older.then_some(states::T_R_SERIALIZATION_FAILURE), "{action:?}");
    }
}
