//! The foreign keys against the answers of the reference, and what a statement alone does not show.

use std::rc::Rc;

use teseladb_rel_catalog::forms::*;
use teseladb_rel_catalog::increment;
use teseladb_rel_core::ids::{pg_am, pg_type};
use teseladb_rel_core::security::SecurityContext;
use teseladb_rel_core::services::{CheckMoment, Isolation, StoredRow, WaitPolicy, WriteOutcome};
use teseladb_rel_core::trigger::{
    KeySide, Trigger, TriggerData, TriggerOp, TriggerPlaces, TriggerWhen,
};
use teseladb_rel_core::{CacheId, Datum, Oid, Relation, Row, Session, SqlError, SqlResult};
use teseladb_rel_nodes::RangeVar;

use super::FUNCTIONS;
use crate::double::rows::{Kept, call, fire, foreign_keys, statement, trigger_of};
use crate::double::shell::{Shell, compare};
use crate::double::spi::done;
use crate::double::views::stored;
use crate::tables::open;

#[test]
fn the_foreign_keys_do_what_the_reference_does() {
    compare(include_str!("foreign_key.txt"));
}

/// A session with these statements done.
fn after(statements: &[&str]) -> Shell {
    let mut shell = Shell::new();
    for text in statements {
        assert_eq!(shell.run(text), Vec::<String>::new(), "{text}");
    }
    shell
}

const TABLES: [&str; 5] = [
    "create table pk (a int primary key)",
    "create table fk (x int)",
    "alter table fk add constraint k foreign key (x) references pk on update cascade",
    "insert into pk values (1), (2)",
    "insert into fk values (1)",
];

fn begin(s: &mut Session, isolation: Isolation, read_only: bool) {
    s.txn().begin(s, isolation, read_only, false).unwrap();
}

fn table(s: &mut Session, name: &str) -> Rc<Relation> {
    let var = RangeVar { relname: Some(name.to_owned()), ..RangeVar::default() };
    open(s, &var, 1).unwrap()
}

fn row(s: &mut Session, name: &str, at: usize) -> StoredRow {
    let table = table(s, name);
    stored(s, &table).unwrap()[at].clone()
}

fn run(s: &mut Session, text: &str) -> SqlResult<()> {
    let parsed = teseladb_rel_parse::parse(s, text)?;
    statement(s, parsed[0].stmt.as_ref().unwrap(), text)
}

/// The trigger that looks for the key of a new row.
fn looks(s: &mut Session) -> Rc<Trigger> {
    let key = foreign_keys(s).unwrap().remove(0);
    Rc::new(trigger_of(&key, KeySide::Referencing, TriggerOp::Insert))
}

fn look(s: &mut Session, trigger: Trigger) -> SqlResult<()> {
    let (fk, row) = (table(s, "fk"), row(s, "fk", 0));
    fire(s, &Rc::new(trigger), &fk, TriggerOp::Insert, (Some(row.row), None), row.id)
}

fn change_key(s: &mut Session, change: impl Fn(&mut PgConstraint)) {
    let mut key = foreign_keys(s).unwrap().remove(0);
    change(&mut key);
    s.catalog().update(s, PgConstraint::CATALOG, key.row()).unwrap();
    increment(s).unwrap();
}

#[test]
fn a_function_is_called_only_by_its_trigger() {
    let mut shell = after(&TABLES);
    let s = &mut shell.kit.session;
    begin(s, Isolation::ReadCommitted, false);
    let (trigger, fk) = (looks(s), table(s, "fk"));
    let told = |s: &mut Session, when, for_each_row, op| {
        let data = TriggerData {
            op,
            when,
            for_each_row,
            relation: fk.clone(),
            row: None,
            new_row: None,
            trigger: trigger.clone(),
            old_rows: None,
            new_rows: None,
            result: Default::default(),
        };
        let error = call(s, trigger.function, Rc::new(data)).unwrap_err();
        (error.code.as_str().to_owned(), error.message)
    };
    let wrong = |text: &str| ("39P01".to_owned(), format!("function \"RI_FKey_check_ins\" {text}"));
    let (after, before) = (TriggerWhen::After, TriggerWhen::Before);
    let insert = TriggerOp::Insert;
    assert_eq!(told(s, before, true, insert), wrong("must be fired AFTER ROW"));
    assert_eq!(told(s, after, false, insert), wrong("must be fired AFTER ROW"));
    assert_eq!(told(s, after, true, TriggerOp::Delete), wrong("must be fired for INSERT"));
    let alone = s.call(trigger.function, Oid::INVALID, &[]).unwrap_err();
    assert_eq!(alone.message, wrong("was not called by trigger manager").1);
    assert_eq!(FUNCTIONS.len(), 12);
}

#[test]
fn a_trigger_whose_constraint_is_damaged_is_an_error() {
    let mut shell = after(&TABLES);
    let s = &mut shell.kit.session;
    begin(s, Isolation::ReadCommitted, false);
    let trigger = (*looks(s)).clone();
    let error = look(s, Trigger { constraint: Oid::INVALID, ..trigger.clone() }).unwrap_err();
    let on = "for trigger \"RI_ConstraintTrigger\" on table \"fk\"";
    assert_eq!(error.message, format!("no pg_constraint entry {on}"));
    assert_eq!(error.code.as_str(), "42P17");
    let hint = "Remove this referential integrity trigger and its mates, then do ALTER TABLE ADD \
                CONSTRAINT.";
    assert_eq!(error.fields.hint.as_deref(), Some(hint));
    let other = Trigger { constraint_relation: Oid(1), ..trigger.clone() };
    let error = look(s, other).unwrap_err();
    assert_eq!(error.message, format!("wrong pg_constraint entry {on}"));
    let mut wrong = |change: &dyn Fn(&mut PgConstraint)| {
        s.txn().sub_begin(s).unwrap();
        change_key(s, change);
        let error = look(s, trigger.clone()).unwrap_err();
        s.txn().sub_abort(s).unwrap();
        error.message
    };
    let oid = trigger.constraint;
    assert_eq!(wrong(&|k| k.confmatchtype = b'p'), "MATCH PARTIAL not yet implemented");
    assert_eq!(wrong(&|k| k.confmatchtype = b'x'), "unrecognized confmatchtype: 120");
    let none = format!("null conpfeqop for constraint {oid}");
    assert_eq!(wrong(&|k| k.conpfeqop = None), none);
    let short = format!("confkey of constraint {oid} is not a list of 1 values");
    assert_eq!(wrong(&|k| k.confkey = Some(vec![1, 2])), short);
}

/// Who ran the queries of a statement, and the moment they read at.
fn ran(s: &mut Session, text: &str) -> Vec<(CheckMoment, u64)> {
    run(s, text).unwrap();
    let limits =
        SecurityContext { local_user: true, no_force_rls: true, ..SecurityContext::default() };
    let user = s.user;
    let ran = std::mem::take(&mut s.slot::<Kept>().ran);
    assert!(ran.iter().all(|r| (r.0, r.1, r.2.read_only) == (user, limits, false)), "{ran:?}");
    ran.into_iter().map(|r| (r.2.moment, r.2.limit)).collect()
}

#[test]
fn a_transaction_with_one_snapshot_sees_the_rows_of_the_others() {
    let mut shell = after(&TABLES);
    let s = &mut shell.kit.session;
    begin(s, Isolation::ReadCommitted, false);
    let (statement, latest) = (CheckMoment::Statement, CheckMoment::LatestCrosschecked);
    assert_eq!(ran(s, "delete from pk where a = 2"), [(statement, 1), (statement, 1)]);
    s.txn().rollback(s).unwrap();
    begin(s, Isolation::RepeatableRead, false);
    assert_eq!(ran(s, "delete from pk where a = 2"), [(latest, 1), (latest, 1)]);
    assert_eq!(ran(s, "update pk set a = 3 where a = 1"), [(latest, 0)]);
    s.txn().rollback(s).unwrap();
    let mut shell = after(&[
        "create table pk (a numeric primary key)",
        "create table whole (a int primary key) partition by range (a)",
        "create table part partition of whole for values from (1) to (9)",
        "insert into pk values (1)",
        "insert into part values (1)",
        "create table fk (x int, y int)",
        "alter table fk add foreign key (x) references pk",
        "alter table fk add foreign key (y) references whole",
    ]);
    let s = &mut shell.kit.session;
    begin(s, Isolation::Serializable, false);
    // The key of a new row has to be one the transaction sees, but the partitions have to be those there are.
    assert_eq!(ran(s, "insert into fk values (1, 1)"), [(statement, 1), (latest, 1)]);
}

#[test]
fn a_row_that_changed_since_is_left_to_its_own_trigger() {
    let mut shell = after(&TABLES);
    let s = &mut shell.kit.session;
    begin(s, Isolation::ReadCommitted, false);
    let (trigger, fk, new) = (looks(s), table(s, "fk"), row(s, "fk", 0));
    let look = |s: &mut Session, value: i32| {
        let row = Some(Row(vec![Some(value.into())]));
        fire(s, &trigger, &fk, TriggerOp::Insert, (row, None), new.id.clone())
    };
    // The row has a 1 now: whoever put it there has its trigger.
    assert_eq!(look(s, 9), Ok(()));
    s.store().delete(s, &fk, &new.id, WaitPolicy::Block).unwrap();
    assert_eq!(look(s, 1), Ok(()));
    s.store().insert(s, &fk, &Row(vec![Some(9.into())]), None).unwrap();
    let now = row(s, "fk", 0);
    let given = (Some(now.row), None);
    let error = fire(s, &trigger, &fk, TriggerOp::Insert, given, now.id).unwrap_err();
    assert_eq!(error.fields.detail.as_deref(), Some("Key (x)=(9) is not present in table \"pk\"."));
}

/// The rows that were there when the key is made come one by one, each as the only one of the trigger.
#[test]
fn a_row_that_was_there_is_looked_for() {
    let mut shell = after(&TABLES);
    let s = &mut shell.kit.session;
    begin(s, Isolation::ReadCommitted, false);
    let (trigger, fk) = (looks(s), table(s, "fk"));
    s.store().insert(s, &fk, &Row(vec![Some(9.into())]), None).unwrap();
    let told = [0, 1].map(|at| {
        let found = row(s, "fk", at);
        *s.slot::<TriggerPlaces>() = TriggerPlaces { old: Some(found.id), new: None };
        let data = TriggerData {
            op: TriggerOp::Insert,
            when: TriggerWhen::After,
            for_each_row: true,
            relation: fk.clone(),
            row: Some(found.row),
            new_row: None,
            trigger: trigger.clone(),
            old_rows: None,
            new_rows: None,
            result: Default::default(),
        };
        call(s, trigger.function, Rc::new(data)).map_err(|e| e.code.as_str().to_owned())
    });
    assert_eq!(told, [Ok(()), Err("23503".to_owned())]);
}

#[test]
fn an_operator_that_someone_defined_says_whether_a_row_has_the_key() {
    let mut shell = after(&TABLES);
    let texts = [
        "create function never(int, int) returns bool language plpgsql as 'begin return false; end'",
    ];
    for text in texts {
        assert_eq!(shell.run(text), Vec::<String>::new());
    }
    let s = &mut shell.kit.session;
    begin(s, Isolation::ReadCommitted, false);
    let all = s.catalog().scan(s, PgProc::CATALOG, &[]).unwrap();
    let never = all.iter().map(|r| PgProc::of(r).unwrap()).find(|p| p.proname == "never").unwrap();
    // The `=` of `int4`.
    let equal = s.need(CacheId::Operoid, &[Oid(96).into()]).unwrap();
    let equal = PgOperator { oprcode: never.oid, ..PgOperator::of(&equal).unwrap() };
    let trigger = (*looks(s)).clone();
    assert_eq!(look(s, trigger.clone()), Ok(()));
    s.catalog().update(s, PgOperator::CATALOG, equal.row()).unwrap();
    increment(s).unwrap();
    assert_eq!(look(s, trigger).unwrap_err().code.as_str(), "23503");
}

#[test]
fn a_key_that_others_change_is_followed() {
    let mut shell = after(&TABLES);
    let others = shell.others.clone();
    let s = &mut shell.kit.session;
    let insert = |s: &mut Session, isolation, found: WriteOutcome| {
        begin(s, isolation, false);
        others.0.borrow_mut().push_back(found);
        let done = run(s, "insert into fk values (1)");
        s.txn().rollback(s).unwrap();
        done.map_err(|e: SqlError| (e.code.as_str().to_owned(), e.message))
    };
    let (one, two) = (row(s, "pk", 0).id, row(s, "pk", 1).id);
    let gone = "insert or update on table \"fk\" violates foreign key constraint \"k\"";
    let gone = Err(("23503".to_owned(), gone.to_owned()));
    let level = Isolation::ReadCommitted;
    assert_eq!(insert(s, level, WriteOutcome::Updated(one.clone())), Ok(()));
    assert_eq!(insert(s, level, WriteOutcome::Updated(two)), gone);
    assert_eq!(insert(s, level, WriteOutcome::Deleted), gone);
    assert_eq!(insert(s, level, WriteOutcome::SelfModified), gone);
    let moved =
        "tuple to be locked was already moved to another partition due to concurrent update";
    let moved = Err(("40001".to_owned(), moved.to_owned()));
    assert_eq!(insert(s, level, WriteOutcome::MovedAway), moved);
    let level = Isolation::RepeatableRead;
    let failed = |what: &str| {
        let message = format!("could not serialize access due to concurrent {what}");
        Err(("40001".to_owned(), message))
    };
    assert_eq!(insert(s, level, WriteOutcome::Updated(one)), failed("update"));
    assert_eq!(insert(s, level, WriteOutcome::MovedAway), failed("update"));
    assert_eq!(insert(s, level, WriteOutcome::Deleted), failed("delete"));
}

#[test]
fn a_key_is_not_locked_in_a_transaction_that_only_reads() {
    let mut shell = after(&TABLES);
    let s = &mut shell.kit.session;
    begin(s, Isolation::ReadCommitted, true);
    let trigger = (*looks(s)).clone();
    let error = look(s, trigger).unwrap_err();
    let text = "cannot execute SELECT FOR KEY SHARE in a read-only transaction";
    assert_eq!((error.code.as_str(), &*error.message), ("25006", text));
}

#[test]
fn a_rule_that_changes_a_query_is_an_error() {
    let mut shell = after(&TABLES);
    let s = &mut shell.kit.session;
    begin(s, Isolation::ReadCommitted, false);
    s.slot::<Kept>().answers.push_back(done("SELECT", 1));
    let parsed = teseladb_rel_parse::parse(s, "update pk set a = 5 where a = 1").unwrap();
    let error = statement(s, parsed[0].stmt.as_ref().unwrap(), "").unwrap_err();
    let text = "referential integrity query on \"pk\" from constraint \"k\" on \"fk\" gave \
                unexpected result";
    assert_eq!((error.code.as_str(), &*error.message), ("XX000", text));
    let hint = "This is most likely due to a rule having rewritten the query.";
    assert_eq!(error.fields.hint.as_deref(), Some(hint));
}

/// A foreign key over `(id, PERIOD at)` between two tables, whose index is one of ranges.
fn with_period(s: &mut Session) -> PgConstraint {
    let class = |s: &mut Session| {
        let found = s.catalog().scan(s, PgOpclass::CATALOG, &[]).unwrap();
        let mut all = found.iter().map(|r| PgOpclass::of(r).unwrap());
        all.find(|c| c.opcmethod == pg_am::GIST_AM_OID && c.opcname == "range_ops").unwrap()
    };
    let class = class(s);
    let pk = table(s, "pk");
    let index = s.need(CacheId::Indexrelid, &[pk.indexes[0].into()]).unwrap();
    let mut index = PgIndex::of(&index).unwrap();
    index.indclass.0 = vec![class.oid; 2];
    s.catalog().update(s, PgIndex::CATALOG, index.row()).unwrap();
    // `=` and `&&` between ranges.
    let operators = Some(vec![Oid(3882), Oid(3888)]);
    change_key(s, |k| {
        k.conperiod = true;
        k.conpfeqop = operators.clone();
        k.conppeqop = operators.clone();
        k.conffeqop = operators.clone();
    });
    foreign_keys(s).unwrap().remove(0)
}

#[test]
fn a_period_can_be_covered_by_several_rows() {
    let mut shell = after(&[
        "create table pk (id int4range, at daterange, primary key (id, at))",
        "create table fk (at daterange, up int4range)",
        "alter table fk add constraint k foreign key (up, at) references pk",
    ]);
    let texts = shell.merge.clone();
    let s = &mut shell.kit.session;
    begin(s, Isolation::ReadCommitted, false);
    let key = with_period(s);
    let (pk, fk) = (table(s, "pk"), table(s, "fk"));
    // Nobody reads these values here.
    let value = |n: i32| Some(Datum::from(n));
    let store = s.store();
    let row = Row(vec![value(2), value(1)]);
    let WriteOutcome::Done(place) = store.insert(s, &fk, &row, None).unwrap() else { panic!() };
    texts.texts.borrow_mut().clear();
    s.slot::<Kept>().answers.push_back(done("SELECT", 1));
    let trigger = Rc::new(trigger_of(&key, KeySide::Referencing, TriggerOp::Insert));
    fire(s, &trigger, &fk, TriggerOp::Insert, (Some(row), None), place.clone()).unwrap();
    s.slot::<Kept>().answers.push_back(done("SELECT", 0));
    let trigger = Rc::new(trigger_of(&key, KeySide::Referenced, TriggerOp::Delete));
    let row = Row(vec![value(1), value(2)]);
    fire(s, &trigger, &pk, TriggerOp::Delete, (Some(row), None), place).unwrap();
    // As the reference shows them for tables with these names.
    let any = "::pg_catalog.anyrange";
    let covers = format!(
        "SELECT 1 FROM (SELECT \"at\" AS r FROM ONLY \"public\".\"pk\" x WHERE \"id\"{any} \
         OPERATOR(pg_catalog.=) $1{any} AND \"at\"{any} OPERATOR(pg_catalog.&&) $2{any} FOR KEY \
         SHARE OF x) x1 HAVING   $2{any} OPERATOR(pg_catalog.<@) pg_catalog.range_agg(x1.r)"
    );
    let uncovered = format!(
        "SELECT 1 FROM ONLY \"public\".\"fk\" x WHERE $1{any} OPERATOR(pg_catalog.=) \"up\"{any} \
         AND $2{any} OPERATOR(pg_catalog.&&) \"at\"{any} AND NOT coalesce(  (  \"at\"{any} \
         OPERATOR(pg_catalog.*) $2{any}){any} OPERATOR(pg_catalog.<@) (SELECT \
         pg_catalog.range_agg(r) FROM (SELECT y.\"at\" r FROM ONLY \"public\".\"pk\" y WHERE \
         $1{any} OPERATOR(pg_catalog.=) \"id\"{any} AND $2{any} OPERATOR(pg_catalog.&&) \
         \"at\"{any} FOR KEY SHARE OF y) y2), false) FOR KEY SHARE OF x"
    );
    assert_eq!(*texts.texts.borrow(), [covers, uncovered]);
}

#[test]
fn a_period_is_of_ranges() {
    let mut shell = after(&TABLES);
    let s = &mut shell.kit.session;
    begin(s, Isolation::ReadCommitted, false);
    change_key(s, |k| k.conperiod = true);
    let trigger = (*looks(s)).clone();
    let error = look(s, trigger).unwrap_err();
    assert_eq!(error.message, "invalid type for PERIOD part of foreign key");
    let detail = "Only range and multirange are supported.";
    assert_eq!(error.fields.detail.as_deref(), Some(detail));
}

#[test]
fn a_type_that_nothing_converts_cannot_be_compared() {
    let mut shell = after(&TABLES);
    let s = &mut shell.kit.session;
    begin(s, Isolation::ReadCommitted, false);
    let value = Datum::text("a");
    let of = (pg_type::TEXTOID, Oid::INVALID);
    // The `=` of `int4`.
    let error = super::info::compare(s, Oid(96), of, &value, &value).unwrap_err();
    assert_eq!(error.message, "no conversion function from text to integer");
}
