//! What the triggers of the foreign keys need of the executor. Their functions are of the languages: here they are doubles
//! that note what they are given.

use std::rc::Rc;

use teseladb_rel_catalog::forms::{Form, PgTrigger};
use teseladb_rel_core::functions::{
    F_RI_FKEY_CASCADE_DEL, F_RI_FKEY_CASCADE_UPD, F_RI_FKEY_CHECK_INS, F_RI_FKEY_CHECK_UPD,
};
use teseladb_rel_core::ids::{pg_trigger as tg, pg_type as t};
use teseladb_rel_core::services::{
    CheckMoment, CheckRun, EndHook, Isolation, Snapshot, Txn, WaitPolicy,
};
use teseladb_rel_core::trigger::{KeyChanges, TriggerData, TriggerPlaces};
use teseladb_rel_core::{Datum, FnCall, Oid, PgFn, Row, Session, SqlResult, TupleDesc, states};
use teseladb_rel_nodes::kept::{KeptStatement, Portals};
use teseladb_rel_nodes::partition::PARTITION_STRATEGY_LIST;
use teseladb_rel_nodes::pipeline::{Params, Pipeline};
use teseladb_rel_nodes::{CmdType, PartitionBoundSpec, PlannedStmt, RawStmt};
use teseladb_rel_testkit::Kit;

use super::merge_tests::{self, partitions};
use super::race_tests::{Reading, unseen};
use super::tests::{
    contents, functions, insert, prepared, remove, row, run, statement, update, with_triggers,
    write,
};
use crate::node::tests::{PLUS, int, op, var};

const ROW: i32 = tg::TRIGGER_TYPE_ROW;
const INSERT: i32 = tg::TRIGGER_TYPE_INSERT;
const UPDATE: i32 = tg::TRIGGER_TYPE_UPDATE;
const DELETE: i32 = tg::TRIGGER_TYPE_DELETE;
/// The function of a trigger of a user.
const FUNCTION: Oid = Oid(3752);

#[derive(Default)]
struct Log(Vec<String>);

/// The statement the trigger `runs` runs, and how.
#[derive(Default)]
struct Inside(Option<(Rc<PlannedStmt>, CheckRun)>);

fn text(row: &Row) -> String {
    let value =
        |v: &Option<Datum>| v.as_ref().map_or(String::new(), |v| v.as_i32().unwrap().to_string());
    format!("({})", row.0.iter().map(value).collect::<Vec<_>>().join(","))
}

/// Notes the rows it is given, and whether each one has its place.
fn notes(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let data: Rc<TriggerData> = call.state.context.clone().unwrap().downcast().unwrap();
    let mut line = format!("{} {:?}", data.trigger.name, data.op);
    for row in [&data.row, &data.new_row].into_iter().flatten() {
        line += &format!(" {}", text(row));
    }
    let places = s.slot::<TriggerPlaces>().clone();
    for (name, place) in [("old", places.old), ("new", places.new)] {
        if place.is_some_and(|p| !p.0.is_empty()) {
            line += &format!(" {name}");
        }
    }
    s.slot::<Log>().0.push(line);
    if data.trigger.name.starts_with("runs")
        && let Some((plan, how)) = s.slot::<Inside>().0.take()
    {
        checked(s, plan, how)?;
    }
    *data.result.borrow_mut() = data.row.clone();
    Ok(None)
}

/// The snapshot there was when a statement was planned.
#[derive(Default)]
struct Planned(Option<&'static str>);

/// A statement that is always the same.
struct Same(Rc<PlannedStmt>);

impl KeptStatement for Same {
    fn tag(&self) -> &'static str {
        "UPDATE"
    }
    fn desc(&self) -> Option<Rc<TupleDesc>> {
        None
    }
    fn plans(&self, s: &mut Session, _: &Params) -> SqlResult<Vec<Rc<PlannedStmt>>> {
        s.slot::<Planned>().0 = s.slot::<Reading>().0.last().copied();
        Ok(vec![self.0.clone()])
    }
}

#[derive(Default)]
struct Next(Option<Rc<PlannedStmt>>);

/// Runs a plan as the query of a foreign key. Gives how many rows it changed.
fn checked(s: &mut Session, plan: Rc<PlannedStmt>, how: CheckRun) -> SqlResult<u64> {
    s.slot::<Pipeline>().parse = |_, _| Ok(vec![RawStmt::default()]);
    s.slot::<Pipeline>().execute = crate::execute;
    s.slot::<Portals>().keep = |s, _, _, _| Ok(Rc::new(Same(s.slot::<Next>().0.take().unwrap())));
    s.slot::<Next>().0 = Some(Rc::new(PlannedStmt { can_set_tag: true, ..(*plan).clone() }));
    let spi = crate::spi();
    let plan = spi.prepare(s, "", &[])?;
    Ok(spi.execute_check(s, &plan, &[], how)?.processed)
}

fn all_functions() -> Vec<(&'static str, PgFn)> {
    let mut all = functions();
    for name in [
        "tsvector_update_trigger_byid",
        "RI_FKey_cascade_del",
        "RI_FKey_cascade_upd",
        "RI_FKey_check_ins",
        "RI_FKey_check_upd",
    ] {
        all.push((name, notes));
    }
    all
}

fn given(kit: &mut Kit, table: Oid, name: &str, (function, event): (Oid, i32), is_clone: bool) {
    with_triggers(kit, table);
    let s = &mut kit.session;
    let row = PgTrigger {
        oid: s.catalog().new_oid(s, PgTrigger::CATALOG).unwrap(),
        tgrelid: table,
        tgparentid: if is_clone { Oid(1) } else { Oid::INVALID },
        tgname: name.to_owned(),
        tgfoid: function,
        tgtype: (ROW | event) as i16,
        tgenabled: b'O',
        ..PgTrigger::default()
    };
    s.catalog().insert(s, PgTrigger::CATALOG, row.row()).unwrap();
}

fn seen(kit: &mut Kit) -> Vec<String> {
    std::mem::take(&mut kit.session.slot::<Log>().0)
}

/// A key on the first column, and a foreign key on the second.
fn keys(kit: &mut Kit) {
    *kit.session.slot::<KeyChanges>() = KeyChanges {
        referenced: |_, _, _, old, new| Ok(new.is_none_or(|new| new.get(1) != old.get(1))),
        referencing: |s, _, _, old, new, ours| {
            s.slot::<Log>().0.push(format!("asks {ours}"));
            Ok(new.get(2) != old.get(2))
        },
    };
}

const REFERENCED: [(&str, (Oid, i32)); 2] =
    [("k_del", (F_RI_FKEY_CASCADE_DEL, DELETE)), ("k_upd", (F_RI_FKEY_CASCADE_UPD, UPDATE))];

#[test]
fn a_foreign_key_is_looked_at_when_its_columns_change() {
    let (mut kit, m) = prepared(Kit::new(&all_functions()));
    keys(&mut kit);
    for (name, what) in REFERENCED {
        given(&mut kit, m, name, what, false);
    }
    given(&mut kit, m, "c_ins", (F_RI_FKEY_CHECK_INS, INSERT), false);
    given(&mut kit, m, "c_upd", (F_RI_FKEY_CHECK_UPD, UPDATE), false);
    let first = || Some(super::tests::equal(var(1, 1), int(1)));
    write(&mut kit, m, insert(&[(3, Some(30))], vec![])).unwrap();
    assert_eq!(seen(&mut kit), ["c_ins Insert (3,30,31) new"]);
    write(&mut kit, m, update(2, int(10), first(), vec![])).unwrap();
    assert_eq!(seen(&mut kit), ["asks false"]);
    write(&mut kit, m, update(2, int(11), first(), vec![])).unwrap();
    assert_eq!(seen(&mut kit), ["asks false", "c_upd Update (1,10,11) (1,11,12) old new"]);
    write(&mut kit, m, update(1, int(9), first(), vec![])).unwrap();
    assert_eq!(seen(&mut kit), ["asks false", "k_upd Update (1,11,12) (9,11,12) old new"]);
    write(&mut kit, m, remove(None, vec![])).unwrap();
    assert_eq!(seen(&mut kit).len(), 3);
    // Outside the triggers there is no row.
    assert!(kit.session.slot::<TriggerPlaces>().old.is_none());
}

#[test]
fn a_row_that_changes_of_partition_is_a_change_for_the_foreign_keys() {
    let mut kit = Kit::new(&all_functions());
    let tables = partitions(&mut kit);
    run(&mut kit, merge_tests::over(tables, merge_tests::add(&[(1, 5)]))).unwrap();
    keys(&mut kit);
    for (at, table) in tables.into_iter().enumerate() {
        for (name, what) in REFERENCED {
            given(&mut kit, table, name, what, at > 0);
        }
        given(&mut kit, table, "c_ins", (F_RI_FKEY_CHECK_INS, INSERT), at > 0);
        given(&mut kit, table, "c_upd", (F_RI_FKEY_CHECK_UPD, UPDATE), at > 0);
        given(&mut kit, table, "z", (FUNCTION, UPDATE), at > 0);
    }
    // This one is of a key that points to the partition and not to the whole table.
    given(&mut kit, tables[1], "own", (F_RI_FKEY_CASCADE_DEL, DELETE), false);
    run(&mut kit, merge_tests::change(tables, |a| op(PLUS, a, int(10)))).unwrap();
    let wanted =
        ["own Delete (1,5) old", "c_ins Insert (5,11) new", "k_upd Update (1,5) (11,5) old new"];
    assert_eq!(seen(&mut kit), wanted);
}

#[test]
fn a_key_to_a_table_between_the_partition_and_the_statement_stops_the_move() {
    let mut kit = Kit::new(&all_functions());
    let columns = [("a", t::INT4OID), ("b", t::INT4OID)];
    let of = |values: &[i32]| PartitionBoundSpec {
        strategy: PARTITION_STRATEGY_LIST,
        listdatums: values.iter().map(|v| int(*v)).collect(),
        ..PartitionBoundSpec::default()
    };
    let p = kit.partitioned("p", &columns, PARTITION_STRATEGY_LIST, &[1]);
    let q = kit.partitioned("q", &columns, PARTITION_STRATEGY_LIST, &[1]);
    kit.attach(p, q, of(&[1, 2]));
    let q1 = kit.partition(q, "q1", &columns, of(&[1, 2]));
    let p2 = kit.partition(p, "p2", &[("b", t::INT4OID), ("a", t::INT4OID)], of(&[11, 12]));
    let tables = [p, q1, p2];
    keys(&mut kit);
    let update = (F_RI_FKEY_CASCADE_UPD, UPDATE);
    given(&mut kit, p, "k_upd", update, false);
    for table in [q, q1, p2] {
        given(&mut kit, table, "k_upd", update, true);
    }
    run(&mut kit, merge_tests::over(tables, merge_tests::add(&[(1, 5), (2, 6)]))).unwrap();
    let moves = || merge_tests::change(tables, |a| op(PLUS, a, int(10)));
    run(&mut kit, moves()).unwrap();
    let wanted = ["k_upd Update (1,5) (11,5) old new", "k_upd Update (2,6) (12,6) old new"];
    assert_eq!(seen(&mut kit), wanted);

    run(&mut kit, merge_tests::over(tables, merge_tests::add(&[(1, 5)]))).unwrap();
    given(&mut kit, q, "own", update, false);
    let error = run(&mut kit, moves()).unwrap_err();
    assert_eq!(error.code, states::FEATURE_NOT_SUPPORTED);
    assert_eq!(
        error.message,
        "cannot move tuple across partitions when a non-root ancestor of the source partition is directly referenced in a foreign key"
    );
    let detail = "A foreign key points to ancestor \"q\" but not the root ancestor \"p\".";
    assert_eq!(error.fields.detail.as_deref(), Some(detail));
    let hint = "Consider defining the foreign key on table \"p\".";
    assert_eq!(error.fields.hint.as_deref(), Some(hint));
}

fn how(moment: CheckMoment) -> CheckRun {
    CheckRun { moment, read_only: false, limit: 0 }
}

#[test]
fn the_triggers_of_the_query_of_a_key_wait_for_those_of_the_statement() {
    let (mut kit, m) = prepared(Kit::new(&all_functions()));
    let other = kit.table("o", &[("id", t::INT4OID), ("n", t::INT4OID), ("d", t::INT4OID)], &[]);
    let one = || vec![Some(1.into()), Some(1.into()), Some(1.into())];
    kit.rows(other, vec![one()]);
    given(&mut kit, m, "runs", (FUNCTION, UPDATE), false);
    given(&mut kit, m, "then", (FUNCTION, UPDATE), false);
    given(&mut kit, other, "inner", (FUNCTION, UPDATE), false);
    let first = || Some(super::tests::equal(var(1, 1), int(1)));
    let inside = statement(other, CmdType::CmdUpdate, update(2, int(2), None, vec![]));
    kit.session.slot::<Inside>().0 = Some((Rc::new(inside), how(CheckMoment::Statement)));
    write(&mut kit, m, update(2, int(11), first(), vec![])).unwrap();
    let wanted = [
        "runs Update (1,10,11) (1,11,12) old new",
        "then Update (1,10,11) (1,11,12) old new",
        "inner Update (1,1,1) (1,2,1) old new",
    ];
    assert_eq!(seen(&mut kit), wanted);

    // Outside any statement there is nobody to leave them to.
    let inside = statement(other, CmdType::CmdUpdate, update(2, int(3), None, vec![]));
    let s = &mut kit.session;
    let error = checked(s, Rc::new(inside), how(CheckMoment::Statement)).unwrap_err();
    assert_eq!(error.message, "AfterTriggerSaveEvent() called outside of query");
}

/// The transactions of a session whose snapshots say which ones they are.
struct Named(Rc<dyn Txn>);

impl Txn for Named {
    fn begin(&self, s: &mut Session, level: Isolation, reads: bool, waits: bool) -> SqlResult<()> {
        self.0.begin(s, level, reads, waits)
    }
    fn commit(&self, s: &mut Session) -> SqlResult<()> {
        self.0.commit(s)
    }
    fn rollback(&self, s: &mut Session) -> SqlResult<()> {
        self.0.rollback(s)
    }
    fn sub_begin(&self, s: &mut Session) -> SqlResult<()> {
        self.0.sub_begin(s)
    }
    fn sub_commit(&self, s: &mut Session) -> SqlResult<()> {
        self.0.sub_commit(s)
    }
    fn sub_abort(&self, s: &mut Session) -> SqlResult<()> {
        self.0.sub_abort(s)
    }
    fn depth(&self, s: &mut Session) -> usize {
        self.0.depth(s)
    }
    fn isolation(&self, s: &mut Session) -> Isolation {
        self.0.isolation(s)
    }
    fn read_only(&self, s: &mut Session) -> bool {
        self.0.read_only(s)
    }
    fn statement_snapshot(&self, _: &mut Session) -> SqlResult<Snapshot> {
        Ok(Snapshot(Rc::new("statement")))
    }
    fn catalog_snapshot(&self, _: &mut Session) -> SqlResult<Snapshot> {
        Ok(Snapshot(Rc::new("latest")))
    }
    fn push_snapshot(&self, s: &mut Session, snapshot: Snapshot) {
        let name = *snapshot.0.downcast_ref::<&'static str>().unwrap();
        s.slot::<Log>().0.push(name.to_owned());
        s.slot::<Reading>().0.push(name);
    }
    fn pop_snapshot(&self, s: &mut Session) {
        s.slot::<Reading>().0.pop();
    }
    fn update_active_snapshot(&self, s: &mut Session) -> SqlResult<()> {
        s.slot::<Log>().0.push("brought up".to_owned());
        Ok(())
    }
    fn command_counter_increment(&self, s: &mut Session) -> SqlResult<()> {
        s.slot::<Log>().0.push("next".to_owned());
        Ok(())
    }
    fn xid(&self, s: &mut Session) -> SqlResult<u64> {
        self.0.xid(s)
    }
    fn lock_table(&self, s: &mut Session, t: Oid, mode: i32, wait: WaitPolicy) -> SqlResult<bool> {
        self.0.lock_table(s, t, mode, wait)
    }
    fn unlock_table(&self, s: &mut Session, table: Oid, mode: i32) {
        self.0.unlock_table(s, table, mode);
    }
    fn sequence_next(&self, s: &mut Session, sequence: Oid) -> SqlResult<i64> {
        self.0.sequence_next(s, sequence)
    }
    fn sequence_set(&self, s: &mut Session, seq: Oid, value: i64, called: bool) -> SqlResult<()> {
        self.0.sequence_set(s, seq, value, called)
    }
    fn sequence_last(&self, s: &mut Session, sequence: Oid) -> SqlResult<(i64, bool)> {
        self.0.sequence_last(s, sequence)
    }
    fn at_end(&self, s: &mut Session, hook: EndHook) {
        self.0.at_end(s, hook);
    }
}

#[test]
fn the_query_of_a_key_says_when_it_reads() {
    let kit = Kit::with(&all_functions(), |services| {
        let mut services = unseen(services);
        services.txn = Rc::new(Named(services.txn.clone()));
        services
    });
    let (mut kit, m) = prepared(kit);
    let plan = |n| Rc::new(statement(m, CmdType::CmdUpdate, update(2, int(n), None, vec![])));
    let s = &mut kit.session;
    s.slot::<Log>().0.clear();
    assert_eq!(checked(s, plan(5), how(CheckMoment::Statement)), Ok(2));
    assert_eq!(s.slot::<Log>().0, ["statement", "next", "brought up", "next"]);
    assert_eq!(s.slot::<Planned>().0, None);
    s.slot::<Log>().0.clear();
    assert_eq!(checked(s, plan(6), how(CheckMoment::Latest)), Ok(2));
    assert_eq!(s.slot::<Log>().0, ["latest", "next", "brought up", "next"]);
    // The plan depends on it: a partition that is being detached is there or not.
    assert_eq!(s.slot::<Planned>().0, Some("latest"));

    // The rows are there for the latest snapshot and not for that of the transaction.
    let error = checked(s, plan(7), how(CheckMoment::LatestCrosschecked)).unwrap_err();
    let text = "could not serialize access due to concurrent update";
    assert_eq!((error.code, &*error.message), (states::T_R_SERIALIZATION_FAILURE, text));
    assert!(s.slot::<Reading>().0.is_empty());

    // One that only reads stays in the same command.
    let read = super::tests::statement(m, CmdType::CmdSelect, super::tests::all_rows());
    s.slot::<Log>().0.clear();
    let only = CheckRun { moment: CheckMoment::Latest, read_only: true, limit: 1 };
    assert_eq!(checked(s, Rc::new(read), only), Ok(1));
    assert_eq!(s.slot::<Log>().0, ["latest"]);
    assert_eq!(contents(&mut kit, m)[1], row([2, 6, 7]));
}
