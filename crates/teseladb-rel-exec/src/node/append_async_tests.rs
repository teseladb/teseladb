//! Additions of scans that do not wait for their rows, over connections that answer when the test says.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::Duration;

use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::remote::{
    Answer, Block, Copied, Dial, Network, Remote, Request, SharedRemote,
};
use teseladb_rel_core::{Datum, Oid, Row, Session, SqlError, SqlResult};
use teseladb_rel_nodes::{
    Append, ForeignScan, Join, JoinType, NestLoop, Node, OUTER_VAR, Plan, PlannedStmt,
    RangeTblEntry, Scan, ValuesScan,
};
use teseladb_rel_testkit::Kit;

use super::tests::{FUNCTIONS, GT, fetches, int, op, plan, rows, select, var};
use crate::foreign::{
    AtHand, ForeignAccess, ForeignAccesses, ForeignCall, ForeignRow, ForeignRows,
};

/// The text of the code of a function of the initial catalogs, which the test names as a handler.
const HANDLER: &str = "boolin";
const SERVER: Oid = Oid(70_002);

/// A connection. It only has its number.
struct Line(i32);

fn unused<T>() -> SqlResult<T> {
    Err(SqlError::internal("the test does not send anything"))
}

impl Remote for Line {
    fn send(&mut self, _: &mut Session, _: Request<'_>) -> SqlResult<()> {
        unused()
    }
    fn busy(&mut self, _: &mut Session) -> SqlResult<bool> {
        unused()
    }
    fn next(&mut self, _: &mut Session) -> SqlResult<Option<Answer>> {
        unused()
    }
    fn put_copy(&mut self, _: &mut Session, _: &[u8]) -> SqlResult<()> {
        unused()
    }
    fn end_copy(&mut self, _: &mut Session, _: Option<&str>) -> SqlResult<()> {
        unused()
    }
    fn get_copy(&mut self, _: &mut Session, _: bool) -> SqlResult<Copied> {
        unused()
    }
    fn cancel(&mut self, _: &mut Session, _: Option<Duration>) -> SqlResult<Result<(), String>> {
        unused()
    }
    fn block(&self) -> Block {
        Block::InTransaction
    }
    fn is_open(&self) -> bool {
        true
    }
    fn parameter(&self, _: &str) -> Option<&str> {
        None
    }
    fn version(&self) -> i32 {
        190_000
    }
    fn pid(&self) -> i32 {
        self.0
    }
    fn peer(&self) -> (&str, u16) {
        ("", 0)
    }
    fn password_used(&self) -> bool {
        false
    }
    fn notices(&mut self) -> Vec<SqlError> {
        Vec::new()
    }
    fn notifications(&mut self) -> Vec<(i32, String, String)> {
        Vec::new()
    }
}

/// What the scans of a test find and what happened to them.
#[derive(Default)]
struct World {
    /// The rows of each scan, in the parts in which they come.
    parts: Vec<Vec<Vec<i32>>>,
    /// The connection of each scan.
    lines: Vec<(SharedRemote, Rc<Cell<Option<usize>>>)>,
    /// The connections that answer to each wait; 0 for none.
    ready: RefCell<VecDeque<i32>>,
    log: RefCell<Vec<String>>,
}

impl World {
    fn say(&self, what: String) {
        self.log.borrow_mut().push(what);
    }
}

struct Far {
    world: Rc<World>,
    scan: usize,
    parts: VecDeque<Vec<i32>>,
    here: VecDeque<i32>,
    ended: bool,
}

impl Far {
    fn new(world: &Rc<World>, scan: usize) -> Far {
        let parts = world.parts[scan].iter().cloned().collect();
        Far { world: world.clone(), scan, parts, here: VecDeque::new(), ended: false }
    }
}

struct Wrapper(Rc<World>);

impl ForeignAccess for Wrapper {
    fn open(&self, _: &mut Session, call: &ForeignCall<'_>) -> SqlResult<Box<dyn ForeignRows>> {
        assert!(call.asynchronous);
        let Some(Datum::Int4(scan)) = call.parameters[0] else { panic!("the number of a scan") };
        Ok(Box::new(Far::new(&self.0, scan as usize)))
    }
}

impl ForeignRows for Far {
    fn next(&mut self, _: &mut Session) -> SqlResult<Option<ForeignRow>> {
        let row = |n: i32| ForeignRow { row: Row(vec![Some(n.into())]), ..Default::default() };
        Ok(self.here.pop_front().map(row))
    }
    fn restart(&mut self, _: &mut Session, _: &[Option<Datum>], _: bool) -> SqlResult<()> {
        assert_ne!(self.world.lines[self.scan].1.get(), Some(self.scan), "its request goes on");
        self.world.say(format!("restart {}", self.scan));
        *self = Far::new(&self.world, self.scan);
        Ok(())
    }
    fn at_hand(&self) -> AtHand {
        match (self.here.is_empty(), self.ended) {
            (false, _) => AtHand::Rows,
            (true, true) => AtHand::End,
            (true, false) => AtHand::Nothing,
        }
    }
    fn ask(&mut self, _: &mut Session, _: usize) -> SqlResult<()> {
        let busy = &self.world.lines[self.scan].1;
        if busy.get().is_none() {
            busy.set(Some(self.scan));
            self.world.say(format!("ask {}", self.scan));
        }
        Ok(())
    }
    fn wait_for(
        &mut self,
        s: &mut Session,
        append: usize,
        _: bool,
    ) -> SqlResult<Option<SharedRemote>> {
        self.ask(s, append)?;
        let (line, busy) = &self.world.lines[self.scan];
        Ok((busy.get() == Some(self.scan)).then(|| line.clone()))
    }
    fn arrived(&mut self, _: &mut Session) -> SqlResult<()> {
        let (line, busy) = &self.world.lines[self.scan];
        if line.borrow().is_none() {
            return Err(SqlError::internal("the connection was closed"));
        }
        assert_eq!(busy.take(), Some(self.scan));
        match self.parts.pop_front() {
            Some(part) => self.here.extend(part),
            None => self.ended = true,
        }
        Ok(())
    }
}

struct Waits(Rc<World>);

impl Dial for Waits {
    fn connect(
        &self,
        _: &mut Session,
        _: &[(String, String)],
    ) -> SqlResult<Result<Box<dyn Remote>, String>> {
        unused()
    }
    fn wait(
        &self,
        _: &mut Session,
        of: &mut [&mut dyn Remote],
        limit: Option<Duration>,
    ) -> SqlResult<Option<usize>> {
        let lines: Vec<i32> = of.iter().map(|r| r.pid()).collect();
        self.0.say(format!("{} {lines:?}", if limit.is_some() { "look" } else { "wait" }));
        let first = self.0.ready.borrow_mut().pop_front().expect("a wait the test does not have");
        assert!(first > 0 || limit == Some(Duration::ZERO));
        Ok(lines.iter().position(|line| *line == first))
    }
}

/// A foreign table whose scans have these parts, each with its connection, and what answers to each wait.
fn world(scans: &[(i32, &[&[i32]])], ready: &[i32]) -> (Kit, Oid, Rc<World>) {
    let mut kit = Kit::new(FUNCTIONS);
    let table = kit.table("remote", &[("n", t::INT4OID)], &[]);
    kit.foreign(table, SERVER);
    let ready = RefCell::new(ready.iter().copied().collect());
    let world = Rc::new(World { ready, ..World::default() }.with(scans));
    kit.session.slot::<ForeignAccesses>().add(HANDLER, Rc::new(Wrapper(world.clone())));
    kit.session.slot::<Network>().0 = Some(Rc::new(Waits(world.clone())));
    (kit, table, world)
}

impl World {
    fn with(mut self, scans: &[(i32, &[&[i32]])]) -> World {
        for (line, parts) in scans {
            let same = scans.iter().position(|(other, _)| other == line).unwrap_or(0);
            let shared = self.lines.get(same).cloned().unwrap_or_else(|| {
                let line: Box<dyn Remote> = Box::new(Line(*line));
                (Rc::new(RefCell::new(Some(line))), Rc::default())
            });
            self.lines.push(shared);
            self.parts.push(parts.iter().map(|part| part.to_vec()).collect());
        }
        self
    }
}

fn far(scan: i32, qual: Vec<Node>) -> Node {
    let plan = Plan { qual, async_capable: true, ..plan(vec![var(1, 1)]) };
    let scan_of = Scan { plan, scanrelid: 1 };
    let fdw_exprs = vec![int(scan)];
    ForeignScan { scan: scan_of, fs_server: SERVER, fdw_exprs, ..ForeignScan::default() }.into()
}

fn near(numbers: &[i32]) -> Node {
    let scan = Scan { plan: plan(vec![var(1, 1)]), scanrelid: 1 };
    let values_lists = numbers.iter().map(|n| Node::List(vec![int(*n)])).collect();
    ValuesScan { scan, values_lists }.into()
}

fn append(appendplans: Vec<Node>) -> Append {
    let plan = plan(vec![var(OUTER_VAR, 1)]);
    Append { plan, appendplans, part_prune_index: -1, ..Default::default() }
}

fn over(table: Oid, tree: impl Into<Node>) -> PlannedStmt {
    let entry = RangeTblEntry { relid: table, ..RangeTblEntry::default() };
    PlannedStmt { rtable: vec![entry.into()], ..select(tree, vec![], 0) }
}

fn column(rows: SqlResult<Vec<Vec<Option<i32>>>>) -> SqlResult<Vec<i32>> {
    rows.map(|rows| rows.into_iter().map(|row| row[0].unwrap()).collect())
}

#[test]
fn the_other_plans_go_on_while_the_connections_do_not_answer() {
    let ready = [0, 1, 0, 2, 0, 1, 0, 2, 1];
    let (mut kit, table, world) = world(&[(1, &[&[1, 2], &[3]]), (2, &[&[11]])], &ready);
    let tree = append(vec![far(0, vec![]), near(&[100, 200]), far(1, vec![])]);
    let all = column(rows(&mut kit, over(table, tree)));
    assert_eq!(all, Ok(vec![100, 200, 1, 2, 11, 3]));
    let log = [
        "ask 0",
        "ask 1",
        "look [1, 2]",
        "wait [1, 2]",
        "look [2]",
        "ask 0",
        "wait [1, 2]",
        "look [1]",
        "ask 1",
        "wait [1, 2]",
        "look [2]",
        "ask 0",
        "wait [1, 2]",
        "look [1]",
    ];
    assert_eq!(*world.log.borrow(), log);
}

#[test]
fn a_row_that_is_ready_goes_before_those_of_the_plan_that_waits() {
    let (mut kit, table, _) = world(&[(1, &[&[1, 2]])], &[1, 0, 1]);
    let tree = append(vec![near(&[100]), near(&[200]), far(0, vec![])]);
    let all = column(rows(&mut kit, over(table, tree)));
    assert_eq!(all, Ok(vec![100, 1, 2, 200]));
}

#[test]
fn the_scans_of_one_connection_take_turns() {
    let (mut kit, table, world) = world(&[(1, &[&[1]]), (1, &[&[11]])], &[1, 1, 1, 1]);
    let tree = append(vec![far(0, vec![]), far(1, vec![])]);
    let all = column(rows(&mut kit, over(table, tree)));
    assert_eq!(all, Ok(vec![1, 11]));
    assert_eq!(world.log.borrow().iter().filter(|what| *what == "wait [1]").count(), 4);
}

#[test]
fn rows_that_do_not_meet_the_condition_are_not_an_end() {
    let (mut kit, table, _) = world(&[(1, &[&[1, 2], &[3, 8], &[9]])], &[1, 1, 1, 1]);
    let tree = append(vec![far(0, vec![op(GT, var(1, 1), int(7))])]);
    assert_eq!(column(rows(&mut kit, over(table, tree))), Ok(vec![8, 9]));
}

#[test]
fn an_addition_that_starts_again_first_ends_its_requests() {
    let ready = [1, 0, 2, 1, 0];
    let (mut kit, table, world) = world(&[(1, &[&[1, 2]]), (2, &[&[11]])], &ready);
    let inner = append(vec![far(0, vec![]), far(1, vec![])]);
    let plan = Plan {
        lefttree: Some(near(&[5, 6])),
        righttree: Some(inner.into()),
        ..plan(vec![var(OUTER_VAR, 1)])
    };
    let join = Join { plan, jointype: JoinType::JoinSemi, inner_unique: true, joinqual: vec![] };
    let tree = NestLoop { join, ..NestLoop::default() };
    assert_eq!(column(rows(&mut kit, over(table, tree))), Ok(vec![5, 6]));
    let log = [
        "ask 0",
        "ask 1",
        "wait [1, 2]",
        "look [2]",
        "wait [2]",
        "restart 0",
        "restart 1",
        "ask 0",
        "ask 1",
        "wait [1, 2]",
        "look [2]",
    ];
    assert_eq!(*world.log.borrow(), log);
}

#[test]
fn a_connection_that_closes_is_the_error_of_its_scan() {
    let (mut kit, table, world) = world(&[(1, &[&[1]])], &[]);
    *world.lines[0].0.borrow_mut() = None;
    let error = rows(&mut kit, over(table, append(vec![far(0, vec![])]))).unwrap_err();
    assert_eq!(error.message, "the connection was closed");
}

#[test]
fn it_does_not_go_backward() {
    let (mut kit, table, _) = world(&[(1, &[&[1]])], &[1]);
    let tree = append(vec![far(0, vec![])]);
    let error = fetches(&mut kit, over(table, tree), &[(1, true), (1, false)]).unwrap_err();
    assert_eq!(error.message, "an asynchronous append does not go backward");
}
