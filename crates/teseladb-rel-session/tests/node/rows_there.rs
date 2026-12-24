//! Tables of another place whose rows are asked for before they are needed, from the statement to its rows: the planner marks
//! the scans and the executor does not wait for them one after another.

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_rel_core::remote::SharedRemote;
use teseladb_rel_core::{Datum, Oid, Row, Session, SqlResult};
use teseladb_rel_exec::foreign::{
    AtHand, ForeignAccess, ForeignAccesses, ForeignCall, ForeignRow, ForeignRows,
};
use teseladb_rel_nodes::{ForeignScan, Scan};
use teseladb_rel_plan::foreign::{
    ForeignCosts, ForeignPath, ForeignPlanCall, ForeignPlanner, ForeignPlanners, foreign_path,
};
use teseladb_rel_plan::info::path::Path;
use teseladb_rel_plan::info::{Planner, RelId, RootId};
use teseladb_rel_plan::path::make::offer;
use teseladb_rel_plan::util::restrict::extract_actual_clauses;

use crate::statements::Client;

/// The wrapper of the tests takes the place of this one.
const HANDLER: &str = "file_fdw_handler";

/// A wrapper that notes what it is asked. Each table has the rows 1 and 2, with the number at the end of its name before.
#[derive(Clone, Default)]
struct Far(Rc<RefCell<Vec<String>>>);

struct Reading {
    log: Rc<RefCell<Vec<String>>>,
    table: String,
    asynchronous: bool,
    here: Vec<i32>,
    left: Vec<i32>,
}

impl Reading {
    fn say(&self, what: &str) {
        self.log.borrow_mut().push(format!("{what} {}", self.table));
    }

    fn fill(&mut self) {
        self.here.extend(self.left.pop());
    }
}

impl ForeignRows for Reading {
    fn next(&mut self, _: &mut Session) -> SqlResult<Option<ForeignRow>> {
        if !self.asynchronous && self.here.is_empty() {
            self.fill();
        }
        let row = |n: i32| ForeignRow { row: Row(vec![Some(n.into())]), ..ForeignRow::default() };
        Ok(self.here.pop().map(row))
    }

    fn restart(&mut self, _: &mut Session, _: &[Option<Datum>], _: bool) -> SqlResult<()> {
        unreachable!("no scan of these starts again")
    }

    fn at_hand(&self) -> AtHand {
        match (self.here.is_empty(), self.left.is_empty()) {
            (false, _) => AtHand::Rows,
            (true, true) => AtHand::End,
            (true, false) => AtHand::Nothing,
        }
    }

    fn ask(&mut self, _: &mut Session, _: usize) -> SqlResult<()> {
        self.say("ask");
        Ok(())
    }

    fn wait_for(&mut self, _: &mut Session, _: usize, _: bool) -> SqlResult<Option<SharedRemote>> {
        // One that is not open is not waited for.
        Ok(Some(SharedRemote::default()))
    }

    fn arrived(&mut self, _: &mut Session) -> SqlResult<()> {
        self.say("read");
        self.fill();
        Ok(())
    }
}

impl ForeignAccess for Far {
    fn open(&self, _: &mut Session, call: &ForeignCall<'_>) -> SqlResult<Box<dyn ForeignRows>> {
        let table = call.relation.expect("a table").name.to_string();
        let number: i32 = table[table.len() - 1..].parse().expect("a number");
        let left = vec![number * 10 + 2, number * 10 + 1];
        let (log, asynchronous) = (self.0.clone(), call.asynchronous);
        let reading = Reading { log, table, asynchronous, here: Vec::new(), left };
        reading.say(if asynchronous { "open" } else { "open to wait" });
        Ok(Box::new(reading))
    }
}

impl ForeignPlanner for Far {
    fn size(&self, p: &mut Planner<'_>, _: RootId, rel: RelId, _: Oid) -> SqlResult<()> {
        p.st[rel].rows = 2.0;
        Ok(())
    }

    fn paths(&self, p: &mut Planner<'_>, root: RootId, rel: RelId, _: Oid) -> SqlResult<()> {
        let costs = ForeignCosts { rows: 2.0, total_cost: 100.0, ..ForeignCosts::default() };
        let lateral = p.st[rel].lateral_relids.clone();
        let path = foreign_path(p, root, rel, None, costs, &lateral, ForeignPath::default())?;
        offer(p.st, path);
        Ok(())
    }

    fn plan(
        &self,
        p: &mut Planner<'_>,
        _: RootId,
        call: ForeignPlanCall<'_>,
    ) -> SqlResult<ForeignScan> {
        let mut scan = Scan { scanrelid: p.st[call.rel].relid as u32, ..Scan::default() };
        scan.plan.qual = extract_actual_clauses(p.st, &call.clauses, false);
        (scan.plan.targetlist, scan.plan.lefttree) = (call.tlist, call.outer);
        Ok(ForeignScan { scan, ..ForeignScan::default() })
    }

    fn can_be_async(&self, _: &Planner<'_>, _: &Path) -> bool {
        true
    }
}

/// A client with two tables of another place, `far1` and `far2`, that hang from `near`, which has the row 1.
fn client() -> (Client, Far) {
    let mut client = Client::new();
    let far = Far::default();
    client.send("create extension file_fdw");
    client.send("create server elsewhere foreign data wrapper file_fdw");
    client.send("create table near (n int)");
    client.send("insert into near values (1)");
    for n in 1..=2 {
        let options = "server elsewhere options (filename '/none')";
        let told =
            client.send(&format!("create foreign table far{n} () inherits (near) {options}"));
        assert_eq!(told, "[CREATE FOREIGN TABLE]\n");
    }
    client.session.slot::<ForeignPlanners>().add(HANDLER, Rc::new(far.clone()));
    client.session.slot::<ForeignAccesses>().add(HANDLER, Rc::new(far.clone()));
    (client, far)
}

#[test]
fn the_scans_of_other_places_do_not_wait_for_each_other() {
    let (mut client, far) = client();
    let told = client.send("select n from near");
    assert_eq!(told, "n\n1\n21\n11\n22\n12\n[SELECT 5]\n");
    let log = [
        "open far1",
        "open far2",
        "ask far1",
        "ask far2",
        "read far1",
        "read far2",
        "ask far1",
        "ask far2",
        "read far1",
        "read far2",
    ];
    assert_eq!(*far.0.borrow(), log);
}

#[test]
fn they_wait_when_the_setting_is_off_or_there_is_only_one() {
    let (mut client, far) = client();
    client.send("set enable_async_append = off");
    assert_eq!(client.send("select n from near"), "n\n1\n11\n12\n21\n22\n[SELECT 5]\n");
    client.send("reset enable_async_append");
    assert_eq!(client.send("select n from far1"), "n\n11\n12\n[SELECT 2]\n");
    assert_eq!(*far.0.borrow(), ["open to wait far1", "open to wait far2", "open to wait far1"]);
}
