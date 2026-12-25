//! The rows of a table given out by the nodes that lead its ranges.

use std::rc::Rc;

use teseladb_rel_core::services::{
    Built, Direction, Placement, RowId, RowLock, RowScan, ScanKey, ScanSpec, Store, StoredRow,
    WaitPolicy, WriteOutcome,
};
use teseladb_rel_core::{Oid, Relation, Row, Services, Session, SqlResult};
use teseladb_rel_nodes::{Gather, JoinType, NestLoop};
use teseladb_rel_testkit::Kit;

use super::agg::tests::kit_over;
use super::crew::Crew;
use super::gather_tests::{gather, parallel, part, sorted};
use super::join_tests::join;
use super::sort_tests::{INNER, read, table};
use super::tests::{LT, int, op, var};

const ROWS: i32 = 6_000;
/// The node that leads each range, all of them of as many rows.
const LEADERS: [u64; 4] = [7, 7, 4, 7];
/// The node of the session of the statement.
const HERE: u64 = 4;

type Rel = Rc<Relation>;

/// A store that gives out whole ranges, and reads no part when it was not told how they were given out.
struct Ranged {
    inner: Rc<dyn Store>,
    /// The session of each range.
    division: Option<Vec<u8>>,
}

/// The rows of the ranges of a session.
struct Ranges {
    all: Box<dyn RowScan>,
    division: Vec<u8>,
    mine: u32,
    seen: usize,
}

impl RowScan for Ranges {
    fn next(&mut self, s: &mut Session, direction: Direction) -> SqlResult<Option<StoredRow>> {
        while let Some(row) = self.all.next(s, direction)? {
            let range = self.seen * self.division.len() / ROWS as usize;
            self.seen += 1;
            if u32::from(self.division[range]) == self.mine {
                return Ok(Some(row));
            }
        }
        Ok(None)
    }
    fn rescan(&mut self, s: &mut Session, keys: Option<Vec<ScanKey>>) -> SqlResult<()> {
        self.seen = 0;
        self.all.rescan(s, keys)
    }
}

impl Store for Ranged {
    fn scan(&self, s: &mut Session, rel: &Rel, spec: ScanSpec) -> SqlResult<Box<dyn RowScan>> {
        self.inner.scan(s, rel, spec)
    }
    fn scan_part(
        &self,
        s: &mut Session,
        rel: &Rel,
        spec: &ScanSpec,
        (mine, _): (u32, u32),
    ) -> SqlResult<Option<Box<dyn RowScan>>> {
        let division = self.division.clone().expect("how the rows were given out");
        let all = self.inner.scan(s, rel, spec.clone())?;
        Ok(Some(Box::new(Ranges { all, division, mine, seen: 0 })))
    }
    fn divide(
        &self,
        _: &mut Session,
        _: &Rel,
        nodes: &[Option<u64>],
    ) -> SqlResult<Option<Vec<u8>>> {
        let near = |leader: &u64| nodes.iter().position(|n| n.unwrap_or(HERE) == *leader);
        Ok(Some(LEADERS.iter().map(|leader| near(leader).unwrap_or(0) as u8).collect()))
    }
    fn divided(&self, _: &Rel, division: &[u8]) -> Option<Rc<dyn Store>> {
        // Another number of ranges is of another store.
        let known = division.len() == LEADERS.len();
        let division = Some(division.to_vec());
        known.then(|| Rc::new(Ranged { inner: self.inner.clone(), division }) as _)
    }
    fn fetch(&self, s: &mut Session, rel: &Rel, id: &RowId) -> SqlResult<Option<StoredRow>> {
        self.inner.fetch(s, rel, id)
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
        self.inner.update(s, rel, id, row, wait)
    }
    fn delete(
        &self,
        s: &mut Session,
        rel: &Rel,
        id: &RowId,
        wait: WaitPolicy,
    ) -> SqlResult<WriteOutcome> {
        self.inner.delete(s, rel, id, wait)
    }
    fn lock(
        &self,
        s: &mut Session,
        rel: &Rel,
        id: &RowId,
        lock: RowLock,
        wait: WaitPolicy,
    ) -> SqlResult<WriteOutcome> {
        self.inner.lock(s, rel, id, lock, wait)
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

/// `t (a, b)` with `a` from 1, over the ranges, and the table.
fn ranged() -> (Kit, Oid) {
    let mut kit = kit_over(&[], |services| {
        let store = Rc::new(Ranged { inner: services.store.clone(), division: None });
        Services { store, ..services }
    });
    let list: Vec<_> = (1..=ROWS).map(|a| [Some(a), Some(0)]).collect();
    let of = table(&mut kit, "t", &list);
    kit.placed(of, &LEADERS);
    (kit, of)
}

fn crew(kit: &mut Kit, free: usize, there: Option<Vec<u64>>) -> Crew {
    Crew::at(kit, || ranged().0, free, there)
}

#[test]
fn the_workers_are_asked_for_where_the_rows_are() {
    let wanted: Vec<_> = (1..=ROWS).collect();
    let (mut kit, of) = ranged();
    let crew = crew(&mut kit, 3, None);
    let tree = gather(part(vec![]));
    assert!(sorted(&mut kit, parallel(&[of], tree.clone(), 0)) == wanted);
    // Node 7 leads three of the four ranges: with two workers there, each one has as much as that of node 4.
    assert_eq!(crew.asked(), [[Some(7), Some(7), Some(4)]]);
    let tree = Gather { num_workers: 4, ..tree };
    assert!(sorted(&mut kit, parallel(&[of], tree.clone(), 0)) == wanted);
    assert_eq!(crew.asked()[1], [Some(7), Some(7), Some(4), Some(7)]);
    // Nobody knows who leads it.
    kit.placed(of, &[]);
    assert!(sorted(&mut kit, parallel(&[of], tree, 0)) == wanted);
    assert_eq!((crew.asked()[2].clone(), crew.failed()), (vec![None; 4], 0));
}

#[test]
fn the_rows_are_given_out_by_the_nodes_the_workers_are_in() {
    let wanted: Vec<_> = (1..=ROWS).collect();
    for there in [vec![7, 4], vec![4, 7], vec![0, 0], vec![9, 7]] {
        for leads in ["on", "off"] {
            let (mut kit, of) = ranged();
            kit.session.guc.set("parallel_leader_participation", leads);
            let crew = crew(&mut kit, 2, Some(there.clone()));
            assert!(sorted(&mut kit, parallel(&[of], gather(part(vec![])), 0)) == wanted);
            assert_eq!((crew.launches(), crew.failed()), (1, 0));
        }
    }
}

#[test]
fn the_rows_are_given_out_again_with_other_workers() {
    let (mut kit, of) = ranged();
    let crew = crew(&mut kit, 2, None);
    let outer = read(1, vec![op(LT, var(1, 1), int(4))]);
    let mut child = part(vec![op(LT, var(1, 1), int(ROWS))]);
    child.plan_mut().unwrap().all_param = [0].into_iter().collect();
    let inner = Gather { rescan_param: 0, ..gather(child) };
    let list = vec![var(INNER, 1)];
    let tree = NestLoop {
        join: join(outer, inner.into(), JoinType::JoinInner, list),
        ..Default::default()
    };
    let wanted: Vec<_> = (1..ROWS).flat_map(|n| [n; 3]).collect();
    assert!(sorted(&mut kit, parallel(&[of], tree, 1)) == wanted);
    assert_eq!((crew.launches(), crew.failed()), (3, 0));
}
