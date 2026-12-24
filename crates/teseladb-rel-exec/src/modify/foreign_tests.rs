//! Changes of the rows of a wrapper that keeps them in memory. The order of the triggers and the errors are those of
//! executor/nodeModifyTable.c and executor/execMain.c of the reference.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::{Datum, Oid, Relation, Row, Session, SqlError, SqlResult, record, states};
use teseladb_rel_nodes::explain::Purpose;
use teseladb_rel_nodes::{
    CmdType, Const, ForeignScan, ModifyTable, Node, OnConflictAction, PlannedStmt,
    RTEPermissionInfo, RangeTblEntry, TargetEntry, Var,
};
use teseladb_rel_testkit::Kit;

use super::merge_tests::{self, over, partitions};
use super::tests::{functions, insert, new, old, remove, row, run, statement, update};
use super::trigger_tests::{
    ANY, BEFORE, DELETE, INSERT, ROW, all_functions, argument, given, kit as with_functions, plain,
    seen,
};
use crate::execute;
use crate::expr::tid;
use crate::foreign::{
    ForeignAccess, ForeignAccesses, ForeignCall, ForeignChange, ForeignChanges, ForeignOrder,
    ForeignRow, ForeignRows, ForeignWrites, NOWHERE,
};
use crate::instrument::tests::shown;
use crate::node::tests::{int, var};
use teseladb_rel_nodes::pipeline::Collect;

const HANDLER: &str = "boolin";
const SERVER: Oid = Oid(70_002);
const ALL: ForeignChanges = ForeignChanges { inserts: true, updates: true, deletes: true };

/// Rows kept in another place, the first column their key.
struct Far {
    rows: Rc<RefCell<Vec<Row>>>,
    allowed: Option<ForeignChanges>,
    batch: usize,
    /// How many rows went each time, and what else was asked.
    sent: Rc<RefCell<Vec<String>>>,
    direct: Cell<bool>,
    /// How many scans were opened.
    opened: Cell<u32>,
    /// Who made the last change.
    user: Cell<Oid>,
}

struct Reading {
    rows: Vec<Row>,
    next: usize,
    /// They are changed as they are read.
    direct: bool,
}

struct Writing {
    rows: Rc<RefCell<Vec<Row>>>,
    sent: Rc<RefCell<Vec<String>>>,
    batch: usize,
    /// The column of the plan with the key.
    key: Option<usize>,
}

impl ForeignAccess for Far {
    fn open(&self, _: &mut Session, call: &ForeignCall<'_>) -> SqlResult<Box<dyn ForeignRows>> {
        assert_eq!(call.changed.is_some(), self.direct.get());
        self.opened.set(self.opened.get() + 1);
        let rows = self.rows.borrow().clone();
        Ok(Box::new(Reading { rows, next: 0, direct: self.direct.get() }))
    }

    fn changes(&self, _: &mut Session, _: &Rc<Relation>) -> SqlResult<Option<ForeignChanges>> {
        Ok(self.allowed)
    }

    fn change(
        &self,
        _: &mut Session,
        change: &ForeignChange<'_>,
    ) -> SqlResult<Box<dyn ForeignWrites>> {
        self.user.set(change.user);
        let mut key = None;
        match &change.order {
            ForeignOrder::Planned { columns, .. } => {
                let is_key = |c: &Node| matches!(c, Node::TargetEntry(c) if c.resname.as_deref() == Some("key"));
                key = columns.iter().position(is_key);
            }
            ForeignOrder::Routed(insert) => {
                let line = format!("routed, nothing {}", insert.nothing);
                self.sent.borrow_mut().push(line);
            }
        }
        let (rows, sent) = (self.rows.clone(), self.sent.clone());
        Ok(Box::new(Writing { rows, sent, batch: self.batch, key }))
    }
}

impl ForeignRows for Reading {
    fn next(&mut self, _: &mut Session) -> SqlResult<Option<ForeignRow>> {
        let Some(row) = self.rows.get(self.next).cloned() else { return Ok(None) };
        self.next += 1;
        let changed = self.direct.then(|| row.with(2, Some(100.into())));
        Ok(Some(ForeignRow { row, ctid: Some((7, self.next as u16)), changed }))
    }

    fn restart(&mut self, _: &mut Session, _: &[Option<Datum>], _: bool) -> SqlResult<()> {
        self.next = 0;
        Ok(())
    }

    fn changed(&self) -> u64 {
        if self.direct { self.rows.len() as u64 } else { 0 }
    }
}

impl Writing {
    fn at(&self, plan: &Row) -> Option<usize> {
        let key = &plan.0[self.key.expect("the column of the key")];
        self.rows.borrow().iter().position(|row| row.0[0] == *key)
    }
}

impl ForeignWrites for Writing {
    fn insert(&mut self, _: &mut Session, row: Row, _: &Row) -> SqlResult<Option<Row>> {
        self.rows.borrow_mut().push(row.clone());
        Ok(Some(row))
    }

    fn insert_all(&mut self, _: &mut Session, rows: Vec<Row>) -> SqlResult<Vec<Row>> {
        self.sent.borrow_mut().push(format!("{} rows", rows.len()));
        self.rows.borrow_mut().extend(rows.iter().cloned());
        Ok(rows)
    }

    fn batch(&self) -> usize {
        self.batch
    }

    fn update(&mut self, _: &mut Session, row: Row, plan: &Row) -> SqlResult<Option<Row>> {
        Ok(self.at(plan).map(|at| {
            self.rows.borrow_mut()[at] = row.clone();
            row
        }))
    }

    fn delete(&mut self, _: &mut Session, plan: &Row) -> SqlResult<Option<Row>> {
        Ok(self.at(plan).map(|at| self.rows.borrow_mut().remove(at)))
    }

    fn place(&self) -> Option<(u32, u16)> {
        self.batch.checked_sub(2).map(|n| (9, n as u16))
    }

    fn finish(&mut self, _: &mut Session) -> SqlResult<()> {
        self.sent.borrow_mut().push("end".to_owned());
        Ok(())
    }
}

fn far(kit: &mut Kit, table: Oid, allowed: Option<ForeignChanges>, batch: usize) -> Rc<Far> {
    let of = |id: i32, n: i32| Row(vec![Some(id.into()), Some(n.into()), Some((n + 1).into())]);
    let rows = Rc::new(RefCell::new(vec![of(1, 10), of(2, 20)]));
    kit.foreign(table, SERVER);
    let (sent, direct) = (Rc::default(), Cell::new(false));
    let far = Rc::new(Far {
        rows,
        allowed,
        batch,
        sent,
        direct,
        opened: Cell::new(0),
        user: Cell::default(),
    });
    kit.session.slot::<ForeignAccesses>().add(HANDLER, far.clone());
    far
}

fn foreign(allowed: Option<ForeignChanges>, batch: usize) -> (Kit, Oid, Rc<Far>) {
    let (mut kit, m) = with_functions();
    let far = far(&mut kit, m, allowed, batch);
    (kit, m, far)
}

impl Far {
    fn sent(&self) -> Vec<String> {
        std::mem::take(&mut self.sent.borrow_mut())
    }

    fn contents(&self) -> Vec<[i32; 3]> {
        let number = |v: &Option<Datum>| v.as_ref().unwrap().as_i32().unwrap();
        let of = |r: &Row| [number(&r.0[0]), number(&r.0[1]), number(&r.0[2])];
        self.rows.borrow().iter().map(of).collect()
    }
}

/// The statement with its rows read by the wrapper, which asks for the key. `whole` is the old row whole.
fn there(m: Oid, mut node: ModifyTable, whole: Option<Datum>) -> PlannedStmt {
    if let Some(Node::SeqScan(scan)) = &node.plan.lefttree {
        let mut scan = scan.scan.clone();
        let list = &mut scan.plan.targetlist;
        let Some(Node::TargetEntry(key)) = list.last_mut() else { unreachable!() };
        (key.resname, key.expr) = (Some("key".to_owned()), Some(var(1, 1)));
        if whole.is_some() {
            let (consttype, constlen) = (t::RECORDOID, -1);
            let value = Const { consttype, constlen, constvalue: whole, ..Const::default() };
            let (resno, resname) = (list.len() as i16 + 1, Some("wholerow".to_owned()));
            let expr = Some(value.into());
            let entry = TargetEntry { expr, resno, resname, resjunk: true, ..Default::default() };
            list.push(entry.into());
        }
        let scan = ForeignScan { scan, fs_server: SERVER, ..ForeignScan::default() };
        node.plan.lefttree = Some(scan.into());
    }
    if node.fdw_direct_modify_plans.is_empty() {
        node.fdw_priv_lists = vec![Node::List(Vec::new())];
    }
    statement(m, node.operation, node)
}

fn whole(kit: &mut Kit, m: Oid, values: [i32; 3]) -> Option<Datum> {
    let s = &mut kit.session;
    let desc = s.relation(m).unwrap().desc.clone();
    let desc = record::bless(s, &desc);
    let row = Row(values.iter().map(|v| Some((*v).into())).collect());
    Some(record::form(s, &desc, row).unwrap())
}

fn silent(mut node: ModifyTable) -> ModifyTable {
    node.returning_lists.clear();
    node.plan.targetlist.clear();
    node
}

fn key(id: i32) -> Option<Node> {
    Some(super::tests::equal(var(1, 1), int(id)))
}

#[test]
fn the_rows_of_another_place_are_added_changed_and_taken_away() {
    let (mut kit, m, far) = foreign(Some(ALL), 1);
    let all = vec![var(1, 1), var(1, 2), var(1, 3)];
    let done = run(&mut kit, there(m, insert(&[(3, Some(30))], all.clone()), None));
    assert_eq!(done, Ok((vec![row([3, 30, 31])], 1)));

    let old_row = whole(&mut kit, m, [2, 20, 21]);
    let node = update(2, int(25), key(2), vec![old(2), new(2), var(1, 3)]);
    let done = run(&mut kit, there(m, node, old_row));
    assert_eq!(done, Ok((vec![row([20, 25, 26])], 1)));

    let done = run(&mut kit, there(m, remove(key(1), all), None));
    assert_eq!(done, Ok((vec![row([1, 10, 11])], 1)));
    assert_eq!(far.contents(), [[2, 25, 26], [3, 30, 31]]);
    assert_eq!(far.sent(), ["end", "end", "end"]);
    // The constraints of the table are not looked at here.
    let done = run(&mut kit, there(m, insert(&[(3, Some(-5))], vec![]), None));
    assert_eq!(done.unwrap().1, 1);
    assert_eq!(far.contents().last(), Some(&[3, -5, -4]));
}

#[test]
fn new_rows_go_several_at_once_when_nothing_is_done_with_each() {
    let (mut kit, m, far) = foreign(Some(ALL), 2);
    let rows = [(3, Some(30)), (4, Some(40)), (5, Some(50))];
    let done = run(&mut kit, there(m, silent(insert(&rows, vec![])), None));
    assert_eq!(done.unwrap().1, 3);
    assert_eq!(far.sent(), ["2 rows", "1 rows", "end"]);
    assert_eq!(far.contents()[2..], [[3, 30, 31], [4, 40, 41], [5, 50, 51]]);

    let done =
        run(&mut kit, there(m, insert(&[(6, Some(60)), (7, Some(70))], vec![var(1, 1)]), None));
    assert_eq!(done, Ok((vec![row([6]), row([7])], 2)));
    assert_eq!(far.sent(), ["end"]);
}

#[test]
fn the_triggers_of_a_foreign_table_see_the_rows() {
    let (mut kit, m, far) = foreign(Some(ALL), 2);
    given(&mut kit, m, "b", ROW | BEFORE | ANY, |row| argument(row, "more"));
    given(&mut kit, m, "c", ROW | ANY, plain);
    run(&mut kit, there(m, silent(insert(&[(3, Some(30)), (4, Some(40))], vec![])), None)).unwrap();
    let old_row = whole(&mut kit, m, [2, 20, 21]);
    run(&mut kit, there(m, silent(update(2, int(25), key(2), vec![])), old_row)).unwrap();
    let old_row = whole(&mut kit, m, [1, 10, 11]);
    run(&mut kit, there(m, silent(remove(key(1), vec![])), old_row)).unwrap();
    let wanted = [
        "b Before Insert (3,30,)",
        "b Before Insert (4,40,)",
        "c After Insert (3,31,32)",
        "c After Insert (4,41,42)",
        "b Before Update (2,20,21) (2,25,21)",
        "c After Update (2,20,21) (2,26,27)",
        "b Before Delete (1,10,11)",
        "c After Delete (1,10,11)",
    ];
    assert_eq!(seen(&mut kit), wanted);
    assert_eq!(far.contents(), [[2, 26, 27], [3, 31, 32], [4, 41, 42]]);
    assert_eq!(far.sent(), ["end", "end", "end"]);
}

#[test]
fn a_change_made_there_whole_gives_its_rows() {
    let (mut kit, m, far) = foreign(Some(ALL), 1);
    far.direct.set(true);
    let node = update(2, int(0), None, vec![var(1, 1), var(1, 2)]);
    let done = run(&mut kit, direct(m, node));
    let wanted = Ok((vec![row([1, 100]), row([2, 100])], 2));
    assert_eq!(done, wanted);
    assert!(far.sent().is_empty());

    // The plan of a join has a column for the old row, which is null: the change does not need it.
    let mut stmt = direct(m, update(2, int(0), None, vec![var(1, 1), var(1, 2)]));
    let Some(Node::ModifyTable(node)) = &mut stmt.plan_tree else { unreachable!() };
    let Some(Node::ForeignScan(scan)) = &mut node.plan.lefttree else { unreachable!() };
    let list = &mut scan.scan.plan.targetlist;
    let (resno, resname) = (list.len() as i16 + 1, Some("wholerow".to_owned()));
    let null = Const { consttype: t::RECORDOID, constlen: -1, ..Const::default() };
    let expr = Some(null.into());
    list.push(TargetEntry { expr, resno, resname, resjunk: true, ..Default::default() }.into());
    assert_eq!(run(&mut kit, stmt), wanted);
}

#[test]
fn a_wrapper_says_what_it_allows() {
    let texts = |error: SqlError| (error.code, error.message);
    let statements = |m| {
        [
            there(m, silent(insert(&[(3, Some(1))], vec![])), None),
            there(m, silent(update(2, int(1), None, vec![])), None),
            there(m, silent(remove(None, vec![])), None),
        ]
    };
    let (mut kit, m, _) = foreign(None, 1);
    for (stmt, what) in statements(m).into_iter().zip(["insert into", "update", "delete from"]) {
        let error = texts(run(&mut kit, stmt).unwrap_err());
        let message = format!("cannot {what} foreign table \"m\"");
        assert_eq!(error, (states::FEATURE_NOT_SUPPORTED, message));
    }
    let nothing = ForeignChanges { inserts: false, updates: false, deletes: false };
    let (mut kit, m, _) = foreign(Some(nothing), 1);
    for (stmt, what) in statements(m).into_iter().zip(["inserts", "updates", "deletes"]) {
        let error = texts(run(&mut kit, stmt).unwrap_err());
        let message = format!("foreign table \"m\" does not allow {what}");
        assert_eq!(error, (states::OBJECT_NOT_IN_PREREQUISITE_STATE, message));
    }
}

#[test]
fn a_row_goes_to_a_partition_of_another_place() {
    let mut kit = Kit::new(&functions());
    let tables = partitions(&mut kit);
    let far = far(&mut kit, tables[1], Some(ALL), 10);
    far.rows.borrow_mut().clear();
    let mut node = silent(merge_tests::add(&[(1, 10), (11, 20), (2, 30)]));
    node.on_conflict_action = OnConflictAction::OnconflictNothing;
    let done = run(&mut kit, over(tables, node));
    assert_eq!(done.unwrap().1, 3);
    assert_eq!(far.rows.borrow().len(), 2);
    assert_eq!(far.sent(), ["routed, nothing true", "2 rows", "end"]);
}

#[test]
fn the_rows_that_wait_go_before_the_trigger_of_another_table() {
    let (mut kit, m, far) = foreign(Some(ALL), 10);
    let near = kit.table("near", &[("id", t::INT4OID), ("n", t::INT4OID)], &["id"]);
    given(&mut kit, near, "b", ROW | BEFORE | ANY, plain);
    // The rows another part of the statement adds here are those that go there.
    let mut part = insert(&[(3, Some(30)), (4, Some(40))], vec![var(1, 1), var(1, 2), int(None)]);
    if let Some(Node::ValuesScan(scan)) = &mut part.plan.lefttree {
        scan.scan.plan.targetlist.pop();
    }
    (part.can_set_tag, part.nominal_relation) = (false, 3);
    part.result_relations = vec![Node::IntItem(3)];
    let mut node = silent(insert(&[], vec![]));
    node.plan.lefttree = Some(part.into());
    let mut stmt = there(m, node, None);
    let of_near = statement(near, CmdType::CmdInsert, silent(insert(&[], vec![])));
    let Some(Node::RangeTblEntry(mut entry)) = of_near.rtable.into_iter().next() else {
        unreachable!()
    };
    entry.perminfoindex = 2;
    stmt.rtable.push(Node::RangeTblEntry(entry));
    stmt.perm_infos.extend(of_near.perm_infos);
    assert_eq!(run(&mut kit, stmt).unwrap().1, 2);
    assert_eq!(far.sent(), ["1 rows", "1 rows", "end"]);
    assert_eq!(far.contents().len(), 4);
}

#[test]
fn a_trigger_cannot_have_the_rows_of_another_place() {
    for batch in [1, 10] {
        let mut kit = Kit::new(&all_functions());
        let tables = partitions(&mut kit);
        far(&mut kit, tables[1], Some(ALL), batch);
        given(&mut kit, tables[0], "h", INSERT, |row| row.tgnewtable = Some("come".to_owned()));
        let error = run(&mut kit, over(tables, silent(merge_tests::add(&[(1, 10)])))).unwrap_err();
        let message = "cannot collect transition tuples from child foreign tables";
        assert_eq!((error.code, &*error.message), (states::FEATURE_NOT_SUPPORTED, message));
        // The rows of its own partitions it can have.
        run(&mut kit, over(tables, silent(merge_tests::add(&[(11, 10)])))).unwrap();
        assert_eq!(seen(&mut kit), ["h After Insert come(11,10)"]);
    }
}

#[test]
fn a_trigger_cannot_have_the_rows_taken_away_in_another_place() {
    for captures in [true, false] {
        let mut kit = Kit::new(&all_functions());
        let tables = partitions(&mut kit);
        let far = far(&mut kit, tables[1], Some(ALL), 1);
        given(&mut kit, tables[0], "h", DELETE, |row| {
            row.tgoldtable = captures.then(|| "gone".to_owned());
        });
        // The plan gives no whole row: nobody has to see it.
        let mut stmt = there(tables[1], remove(key(1), vec![]), None);
        let Some(Node::ModifyTable(node)) = &mut stmt.plan_tree else { unreachable!() };
        (node.nominal_relation, node.root_relation) = (3, 3);
        let entry = RangeTblEntry { relid: tables[0], relkind: b'p', ..Default::default() };
        stmt.rtable.push(entry.into());
        let error = run(&mut kit, stmt).err().map(|e| e.message.to_string());
        let message = "cannot collect transition tuples from child foreign tables".to_owned();
        assert_eq!(error, captures.then_some(message));
        assert_eq!(far.rows.borrow().len(), 1);
    }
}

#[test]
fn the_rows_of_a_copy_go_there() {
    let (mut kit, m, far) = foreign(Some(ALL), 2);
    let s = &mut kit.session;
    let table = s.relation(m).unwrap();
    let mut sink = super::sink::insert(s, &table).unwrap();
    for n in 5..8 {
        assert_eq!(sink.row(s, &Row(vec![Some(n.into()), Some(n.into()), None])), Ok(true));
    }
    sink.finish(s).unwrap();
    assert_eq!(far.contents()[2..], [[5, 5, 6], [6, 6, 7], [7, 7, 8]]);
    assert_eq!(far.sent(), ["routed, nothing false", "2 rows", "1 rows", "end"]);
}

fn direct(m: Oid, mut node: ModifyTable) -> PlannedStmt {
    node.fdw_direct_modify_plans = [0].into_iter().collect();
    let mut stmt = there(m, node, None);
    let Some(Node::ModifyTable(node)) = &mut stmt.plan_tree else { unreachable!() };
    let Some(Node::ForeignScan(scan)) = &mut node.plan.lefttree else { unreachable!() };
    (scan.operation, scan.result_relation) = (CmdType::CmdUpdate, 1);
    stmt
}

/// The places a statement returns.
fn places(kit: &mut Kit, stmt: PlannedStmt) -> Vec<Option<Datum>> {
    let s = &mut kit.session;
    let mut running = execute(s, Rc::new(stmt), Rc::new([])).unwrap();
    let mut dest = Collect::default();
    running.run(s, true, 0, &mut dest).unwrap();
    running.finish(s).unwrap();
    dest.rows.into_iter().map(|row| row.0[0].clone()).collect()
}

#[test]
fn the_place_of_a_changed_row_is_that_of_the_other_place() {
    let ctid = || vec![Var { varno: 1, varattno: -1, vartype: t::TIDOID, ..Var::default() }.into()];
    // The wrapper of the test knows the places when it takes several rows at once.
    for (batch, place) in [(1, NOWHERE), (5, (9, 3))] {
        let (mut kit, m, _) = foreign(Some(ALL), batch);
        let place = [Some(tid(place))];
        let old_row = whole(&mut kit, m, [2, 20, 21]);
        let added = places(&mut kit, there(m, insert(&[(3, Some(30))], ctid()), None));
        assert_eq!(added, place);
        let changed = places(&mut kit, there(m, update(2, int(25), key(2), ctid()), old_row));
        assert_eq!(changed, place);
        assert_eq!(places(&mut kit, there(m, remove(key(1), ctid()), None)), place);
    }
    let (mut kit, m, far) = foreign(Some(ALL), 1);
    far.direct.set(true);
    let changed = places(&mut kit, direct(m, update(2, int(0), None, ctid())));
    assert_eq!(changed, [Some(tid((7, 1))), Some(tid((7, 2)))]);
}

#[test]
fn a_plan_that_is_only_shown_opens_nothing_in_the_other_place() {
    let (mut kit, m, far) = foreign(Some(ALL), 5);
    for node in [insert(&[(3, Some(30))], vec![]), remove(key(1), vec![])] {
        let stmt = there(m, silent(node), None);
        shown(&mut kit, stmt.clone(), Purpose::Show).unwrap();
        shown(&mut kit, stmt, Purpose::ShowGeneric).unwrap();
    }
    assert!(far.sent().is_empty());
    assert_eq!(far.opened.get(), 0);
}

#[test]
fn the_owner_of_a_view_changes_the_table_below() {
    let (mut kit, m, far) = foreign(Some(ALL), 1);
    let me = kit.session.user;
    let mut stmt = there(m, silent(insert(&[(3, Some(30))], vec![])), None);
    run(&mut kit, stmt.clone()).unwrap();
    assert_eq!(far.user.get(), me);
    // The permissions of the table are asked for the owner, who has them all here.
    let check_as_user = Oid(10);
    let info = RTEPermissionInfo { relid: m, check_as_user, ..RTEPermissionInfo::default() };
    stmt.perm_infos = vec![info.into()];
    let Some(Node::RangeTblEntry(table)) = stmt.rtable.first_mut() else { unreachable!() };
    table.perminfoindex = 1;
    kit.session.user = Oid(77);
    run(&mut kit, stmt).unwrap();
    assert_eq!(far.user.get(), check_as_user);
}
