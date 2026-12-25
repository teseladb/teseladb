//! The messages are those of the reference; the rows are those its functions find and write for the same tables.

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_rel_catalog::forms::{Form, PgTrigger};
use teseladb_rel_core::ids::{pg_class, pg_index, pg_publication, pg_trigger as tg, pg_type as t};
use teseladb_rel_core::services::{RowLock, StoredRow};
use teseladb_rel_core::trigger::TriggerData;
use teseladb_rel_core::{
    Datum, FnCall, Oid, Relation, Row, Session, Severity, SqlError, SqlResult, SqlState, states,
};
use teseladb_rel_nodes::pipeline::Pipeline;
use teseladb_rel_nodes::{Bitmapset, Const, Node, OnConflictAction, to_text};
use teseladb_rel_testkit::Kit;

use super::find::conflicts;
use super::{
    Applied, Published, Publishing, ReplicaWriter, check_subscription_target, find_by_index,
    find_by_scan,
};
use crate::modify::merge_tests::partitions;
use crate::modify::race_tests::race;
use crate::modify::tests::{
    change, contents, functions, insert, kit, on_conflict, prepared, remove, row, update,
    with_triggers, write,
};
use crate::modify::{key_text, row_text};
use crate::node::tests::int;

/// The function of a trigger of a user.
const FUNCTION: Oid = Oid(3752);

fn values(row: &[Option<i32>]) -> Row {
    Row(row.iter().map(|v| v.map(Datum::from)).collect())
}

/// The row of `m` with this key, as the other server sends it: without its generated column.
fn sent(id: i32, n: i32) -> Row {
    values(&[Some(id), Some(n), None])
}

fn relation(kit: &mut Kit, table: Oid) -> Rc<Relation> {
    kit.session.relation(table).unwrap()
}

/// The row of `m` with this key, found by its index.
fn found(kit: &mut Kit, m: Oid, id: i32) -> StoredRow {
    let rel = relation(kit, m);
    let wanted = values(&[Some(id), None, None]);
    let lock = RowLock::Update;
    let row = find_by_index(&mut kit.session, &rel, rel.indexes[0], true, lock, &wanted);
    row.unwrap().expect("the row")
}

fn apply(
    kit: &mut Kit,
    table: Oid,
    f: impl FnOnce(&mut Session, &mut ReplicaWriter) -> SqlResult<Applied>,
) -> SqlResult<Applied> {
    let rel = relation(kit, table);
    let s = &mut kit.session;
    let mut writer = ReplicaWriter::new(s, &rel)?;
    let applied = f(s, &mut writer)?;
    writer.finish(s)?;
    Ok(applied)
}

#[test]
fn a_row_is_found_by_its_identity_or_by_all_its_columns() {
    let (mut kit, m) = kit();
    let rel = relation(&mut kit, m);
    let (s, key, lock) = (&mut kit.session, rel.indexes[0], RowLock::NoKeyUpdate);
    let mut by_index = |only_one, wanted: Row| {
        let row = find_by_index(s, &rel, key, only_one, lock, &wanted).unwrap();
        row.map(|r| r.row)
    };
    let second = values(&[Some(2), Some(20), Some(21)]);
    assert_eq!(by_index(true, sent(2, 7)), Some(second.clone()));
    assert_eq!(by_index(true, sent(3, 20)), None);
    // Without an identity the other columns count, but not the generated ones.
    assert_eq!(by_index(false, sent(2, 7)), None);
    assert_eq!(by_index(false, sent(2, 20)), Some(second.clone()));

    let row = find_by_scan(s, &rel, lock, &sent(2, 20)).unwrap();
    assert_eq!(row.map(|r| r.row), Some(second));
    assert_eq!(find_by_scan(s, &rel, lock, &sent(2, 21)).unwrap().map(|r| r.row), None);
}

#[test]
fn a_null_is_found_as_a_null() {
    let mut kit = Kit::new(&functions());
    let table = kit.table("t", &[("a", t::INT4OID), ("b", t::INT4OID)], &[]);
    let index = kit.index(table, "t_a", &[1], false);
    let rows = [[Some(1), None], [None, None], [None, Some(2)]];
    kit.rows(table, rows.iter().map(|r| values(r).0).collect());
    let rel = relation(&mut kit, table);
    let s = &mut kit.session;
    for wanted in rows {
        let wanted = values(&wanted);
        let row = find_by_scan(s, &rel, RowLock::Update, &wanted).unwrap();
        assert_eq!(row.map(|r| r.row).as_ref(), Some(&wanted));
        let row = find_by_index(s, &rel, index, false, RowLock::Update, &wanted).unwrap();
        assert_eq!(row.map(|r| r.row).as_ref(), Some(&wanted));
    }
}

#[test]
fn a_type_without_equality_cannot_be_looked_for() {
    let mut kit = Kit::new(&functions());
    let table = kit.table("t", &[("a", t::JSONOID)], &[]);
    let row = Row(vec![Some(Datum::text("1"))]);
    kit.rows(table, vec![row.0.clone()]);
    let rel = relation(&mut kit, table);
    let error = find_by_scan(&mut kit.session, &rel, RowLock::Update, &row).unwrap_err();
    assert_eq!(error.code, states::UNDEFINED_FUNCTION);
    assert_eq!(error.message, "could not identify an equality operator for type json");
}

#[test]
fn a_row_that_changes_before_its_lock_is_looked_for_again() {
    for (left, notice) in
        [(Some(5), "concurrent update, retrying"), (None, "concurrent delete, retrying")]
    {
        let (mut kit, m) = race(left);
        let rel = relation(&mut kit, m);
        let (s, wanted) = (&mut kit.session, sent(1, 0));
        let row = find_by_index(s, &rel, rel.indexes[0], true, RowLock::Update, &wanted).unwrap();
        let after = left.map(|n| values(&[Some(1), Some(n), Some(n + 1)]));
        assert_eq!(row.map(|r| r.row), after);
        let notices = kit.notices.borrow();
        let log = notices.last().expect("a notice");
        assert_eq!((log.severity, log.code), (Severity::Log, states::T_R_SERIALIZATION_FAILURE));
        assert_eq!(log.message, notice);
    }
}

#[test]
fn the_changes_of_another_server_are_written() {
    let (mut kit, m) = kit();
    let done = apply(&mut kit, m, |s, w| w.insert(s, &sent(3, 30)));
    assert!(matches!(done, Ok(Applied::Done)));
    let first = found(&mut kit, m, 1);
    let done = apply(&mut kit, m, |s, w| w.update(s, &first, &sent(4, 40), &[1, 2]));
    assert!(matches!(done, Ok(Applied::Done)));
    let second = found(&mut kit, m, 2);
    let done = apply(&mut kit, m, |s, w| w.delete(s, &second));
    assert!(matches!(done, Ok(Applied::Done)));
    let mut rows = contents(&mut kit, m);
    rows.sort();
    assert_eq!(rows, [row([3, 30, 31]), row([4, 40, 41])]);
}

#[test]
fn a_row_the_table_does_not_take_is_an_error() {
    let (mut kit, m) = kit();
    let error = apply(&mut kit, m, |s, w| w.insert(s, &sent(3, -1))).unwrap_err();
    assert_eq!(error.code, states::CHECK_VIOLATION);
    assert_eq!(error.fields.detail.as_deref(), Some("Failing row contains (3, -1, 0)."));
    let first = found(&mut kit, m, 1);
    let nothing = values(&[Some(1), None, None]);
    let error = apply(&mut kit, m, |s, w| w.update(s, &first, &nothing, &[2])).unwrap_err();
    assert_eq!(error.code, states::NOT_NULL_VIOLATION);
}

#[test]
fn the_rows_in_the_way_are_given_with_their_indexes() {
    let (mut kit, m) = kit();
    let by_n = kit.index(m, "m_n", &[2], true);
    let key = relation(&mut kit, m).indexes[0];
    let mut in_the_way =
        |f: &dyn Fn(&mut Session, &mut ReplicaWriter) -> SqlResult<Applied>| match apply(
            &mut kit, m, f,
        )
        .unwrap()
        {
            Applied::Conflicts(rows) => {
                rows.into_iter().map(|c| (c.index, c.row.row)).collect::<Vec<_>>()
            }
            other => panic!("{other:?}"),
        };
    let (one, two) =
        (values(&[Some(1), Some(10), Some(11)]), values(&[Some(2), Some(20), Some(21)]));
    let both = in_the_way(&|s, w| w.insert(s, &sent(1, 20)));
    assert_eq!(both, [(key, one.clone()), (by_n, two)]);
    assert_eq!(in_the_way(&|s, w| w.insert(s, &sent(5, 10))), [(by_n, one.clone())]);

    // The row that changes is not in its own way.
    let second = found(&mut kit, m, 2);
    let mut in_the_way =
        |row: Row| match apply(&mut kit, m, |s, w| w.update(s, &second, &row, &[2])) {
            Ok(Applied::Conflicts(rows)) => rows.into_iter().map(|c| c.index).collect::<Vec<_>>(),
            other => panic!("{other:?}"),
        };
    assert_eq!(in_the_way(sent(2, 10)), [by_n]);
    assert_eq!(contents(&mut kit, m).len(), 2);
}

/// The predicate of an index is of a catalog: it has to be made ready before it is worked out.
#[test]
fn the_index_of_a_part_of_the_table_is_looked_at_for_the_rows_it_has() {
    let (mut kit, m) = kit();
    let by_n = kit.index(m, "m_n", &[2], true);
    let has = |holds: bool| -> Node {
        let constvalue = Some(holds.into());
        Const { consttype: t::BOOLOID, constvalue, ..Const::default() }.into()
    };
    let is_by_n = |r: &Row| r.oid(pg_index::INDEXRELID) == Ok(by_n);
    let kept = [(pg_index::INDPRED, to_text(&has(false)).as_str().into())];
    change(&mut kit.session, pg_index::INDEX_RELATION_ID, is_by_n, &kept);
    let rel = relation(&mut kit, m);
    let mut in_the_way = || {
        let found = conflicts(&mut kit.session, &rel, &sent(5, 10), None).unwrap();
        let indexes = found.into_iter().map(|c| c.index).collect::<Vec<_>>();
        kit.session.slot::<Pipeline>().prepare = |_, _| {
            let constvalue = Some(true.into());
            Ok(Const { consttype: t::BOOLOID, constvalue, ..Const::default() }.into())
        };
        indexes
    };
    assert_eq!(in_the_way(), []);
    assert_eq!(in_the_way(), [by_n]);
}

#[test]
fn a_row_that_is_not_there_any_more_cannot_change() {
    for (left, message) in
        [(Some(5), "tuple concurrently updated"), (None, "tuple concurrently deleted")]
    {
        for deletes in [false, true] {
            let (mut kit, m) = race(left);
            let rel = relation(&mut kit, m);
            let s = &mut kit.session;
            let scan = s.store().scan(s, &rel, Default::default());
            let first = scan.unwrap().next(s, Default::default()).unwrap().expect("a row");
            let done = apply(&mut kit, m, |s, w| match deletes {
                true => w.delete(s, &first),
                false => w.update(s, &first, &sent(1, 9), &[2]),
            });
            let error = done.unwrap_err();
            assert_eq!((error.code, &*error.message), (states::INTERNAL_ERROR, message));
        }
    }
}

/// What the triggers saw.
#[derive(Default)]
struct Log(Vec<String>);

/// Notes the rows it is given and leaves out those with the key 9.
fn notes(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let data: Rc<TriggerData> = call.state.context.clone().unwrap().downcast().unwrap();
    s.slot::<Log>().0.push(format!("{:?} {:?}", data.when, data.op));
    let row = data.new_row.clone().or(data.row.clone());
    let nine = |r: &Row| r.get(1) == Some(&9.into());
    *data.result.borrow_mut() = row.filter(|r| !nine(r) && data.for_each_row);
    Ok(None)
}

#[test]
fn only_the_triggers_of_the_rows_run() {
    let mut all = functions();
    all.push(("tsvector_update_trigger_byid", notes));
    let (mut kit, m) = prepared(Kit::new(&all));
    with_triggers(&mut kit, m);
    let any = tg::TRIGGER_TYPE_INSERT | tg::TRIGGER_TYPE_UPDATE | tg::TRIGGER_TYPE_DELETE;
    let (row, before) = (tg::TRIGGER_TYPE_ROW, tg::TRIGGER_TYPE_BEFORE);
    for (name, kind) in
        [("a", any), ("b", any | before), ("c", any | row), ("d", any | row | before)]
    {
        let s = &mut kit.session;
        let trigger = PgTrigger {
            oid: s.catalog().new_oid(s, PgTrigger::CATALOG).unwrap(),
            tgrelid: m,
            tgname: name.to_owned(),
            tgfoid: FUNCTION,
            tgtype: kind as i16,
            tgenabled: b'A',
            ..PgTrigger::default()
        };
        s.catalog().insert(s, PgTrigger::CATALOG, trigger.row()).unwrap();
    }
    let done = apply(&mut kit, m, |s, w| w.insert(s, &sent(9, 90)));
    assert!(matches!(done, Ok(Applied::Skipped)));
    assert_eq!(std::mem::take(&mut kit.session.slot::<Log>().0), ["Before Insert"]);
    let first = found(&mut kit, m, 1);
    let done = apply(&mut kit, m, |s, w| w.update(s, &first, &sent(1, 11), &[2]));
    assert!(matches!(done, Ok(Applied::Done)));
    let first = found(&mut kit, m, 1);
    let done = apply(&mut kit, m, |s, w| w.delete(s, &first));
    assert!(matches!(done, Ok(Applied::Done)));
    let seen = std::mem::take(&mut kit.session.slot::<Log>().0);
    assert_eq!(seen, ["Before Update", "After Update", "Before Delete", "After Delete"]);
}

thread_local! {
    static PUBLISHED: RefCell<Option<Published>> = const { RefCell::new(None) };
}

const GOOD: Published = Published { sent: true, filters: true, columns: true, generated: true };

/// Says what the publications of the table need.
fn publish(kit: &mut Kit, published: Published) {
    PUBLISHED.with(|p| p.replace(Some(published)));
    kit.session.slot::<Publishing>().0 =
        |_, _, _| Ok(PUBLISHED.with(|p| *p.borrow()).expect("what is published"));
}

fn identity(kit: &mut Kit, m: Oid, identity: u8) {
    let is_m = |r: &Row| r.oid(pg_class::OID) == Ok(m);
    let set = [(pg_class::RELREPLIDENT, identity.into())];
    change(&mut kit.session, pg_class::RELATION_RELATION_ID, is_m, &set);
}

type Told<'a> = (SqlState, &'a str, Option<&'a str>, Option<&'a str>);

fn told(error: &SqlError) -> Told<'_> {
    let fields = &error.fields;
    (error.code, &error.message, fields.detail.as_deref(), fields.hint.as_deref())
}

#[test]
fn a_published_table_changes_only_with_an_identity() {
    let (mut kit, m) = kit();
    publish(&mut kit, GOOD);
    // The primary key is the identity of a table that says nothing else.
    identity(&mut kit, m, pg_class::REPLICA_IDENTITY_DEFAULT);
    write(&mut kit, m, update(2, int(5), None, vec![])).unwrap();
    identity(&mut kit, m, pg_class::REPLICA_IDENTITY_FULL);
    write(&mut kit, m, update(2, int(6), None, vec![])).unwrap();

    identity(&mut kit, m, pg_class::REPLICA_IDENTITY_NOTHING);
    let error = write(&mut kit, m, update(2, int(5), None, vec![])).unwrap_err();
    let message = "cannot update table \"m\" because it does not have a replica identity and publishes updates";
    let hint = "To enable updating the table, set REPLICA IDENTITY using ALTER TABLE.";
    let code = states::OBJECT_NOT_IN_PREREQUISITE_STATE;
    assert_eq!(told(&error), (code, message, None, Some(hint)));
    let error = write(&mut kit, m, remove(None, vec![])).unwrap_err();
    let message = "cannot delete from table \"m\" because it does not have a replica identity and publishes deletes";
    let hint = "To enable deleting from the table, set REPLICA IDENTITY using ALTER TABLE.";
    assert_eq!(told(&error), (code, message, None, Some(hint)));
    let updates = OnConflictAction::OnconflictUpdate;
    let node = on_conflict(&mut kit, m, updates, insert(&[(1, Some(3))], vec![]));
    assert_eq!(write(&mut kit, m, node).unwrap_err().code, code);
    // A new row needs no identity.
    write(&mut kit, m, insert(&[(7, Some(70))], vec![])).unwrap();
    // An index chosen for it is one.
    identity(&mut kit, m, pg_class::REPLICA_IDENTITY_INDEX);
    assert!(write(&mut kit, m, update(2, int(5), None, vec![])).is_err());
    let key = relation(&mut kit, m).indexes[0];
    let is_key = |r: &Row| r.oid(pg_index::INDEXRELID) == Ok(key);
    let set = [(pg_index::INDISREPLIDENT, true.into())];
    change(&mut kit.session, pg_index::INDEX_RELATION_ID, is_key, &set);
    write(&mut kit, m, update(2, int(5), None, vec![])).unwrap();
}

#[test]
fn the_columns_of_the_publications_are_those_of_the_identity() {
    let (mut kit, m) = kit();
    for (published, detail) in [
        (
            Published { filters: false, columns: false, ..GOOD },
            "Column used in the publication WHERE expression is not part of the replica identity.",
        ),
        (
            Published { columns: false, generated: false, ..GOOD },
            "Column list used by the publication does not cover the replica identity.",
        ),
        (
            Published { generated: false, ..GOOD },
            "Replica identity must not contain unpublished generated columns.",
        ),
    ] {
        publish(&mut kit, published);
        let code = states::INVALID_COLUMN_REFERENCE;
        let error = write(&mut kit, m, update(2, int(5), None, vec![])).unwrap_err();
        assert_eq!(told(&error), (code, "cannot update table \"m\"", Some(detail), None));
        let error = write(&mut kit, m, remove(None, vec![])).unwrap_err();
        assert_eq!(told(&error), (code, "cannot delete from table \"m\"", Some(detail), None));
        write(&mut kit, m, insert(&[(3, Some(30))], vec![])).unwrap();
        let first = found(&mut kit, m, 3);
        apply(&mut kit, m, |s, w| w.delete(s, &first)).unwrap_err();
        publish(&mut kit, Published { sent: false, ..GOOD });
        let done = apply(&mut kit, m, |s, w| w.delete(s, &first));
        assert!(matches!(done, Ok(Applied::Done)));
    }
}

#[test]
fn a_publication_nobody_reads_stops_the_changes() {
    let (mut kit, m) = kit();
    let s = &mut kit.session;
    let row = Row(vec![None; pg_publication::NATTS_PG_PUBLICATION as usize]);
    let row = row.with(pg_publication::OID, Some(Oid(90200).into()));
    s.catalog().insert(s, pg_publication::PUBLICATION_RELATION_ID, row).unwrap();
    let error = write(&mut kit, m, update(2, int(5), None, vec![])).unwrap_err();
    assert_eq!(error.code, states::FEATURE_NOT_SUPPORTED);
    assert_eq!(write(&mut kit, m, insert(&[(3, Some(30))], vec![])).unwrap().1, 1);
}

#[test]
fn only_tables_and_sequences_take_changes() {
    let (mut kit, m) = kit();
    let (index, table) = (relation(&mut kit, m).indexes[0], pg_class::RELKIND_RELATION);
    let sequence = pg_class::RELKIND_SEQUENCE;
    let s = &mut kit.session;
    let names = ("there", "x");
    assert_eq!(check_subscription_target(s, m, table, names), Ok(()));
    assert_eq!(check_subscription_target(s, m, pg_class::RELKIND_PARTITIONED_TABLE, names), Ok(()));
    let refused = "cannot use relation \"there.x\" as logical replication target";
    let wrong = states::WRONG_OBJECT_TYPE;
    let error = check_subscription_target(s, index, table, names).unwrap_err();
    let detail = "This operation is not supported for indexes.";
    assert_eq!(told(&error), (wrong, refused, Some(detail), None));
    let class = pg_class::RELATION_RELATION_ID;
    let error = check_subscription_target(s, class, table, names).unwrap_err();
    let detail = "This operation is not supported for system tables.";
    assert_eq!(told(&error), (wrong, refused, Some(detail), None));
    let error = check_subscription_target(s, m, sequence, names).unwrap_err();
    let mismatch = "relation \"there.x\" type mismatch: source \"sequence\", target \"table\"";
    let state = states::OBJECT_NOT_IN_PREREQUISITE_STATE;
    assert_eq!(told(&error), (state, mismatch, None, None));

    let is_m = |r: &Row| r.oid(pg_class::OID) == Ok(m);
    let temporary = [(pg_class::RELPERSISTENCE, pg_class::RELPERSISTENCE_TEMP.into())];
    change(s, class, is_m, &temporary);
    let error = check_subscription_target(s, m, table, names).unwrap_err();
    let detail = "This operation is not supported for temporary tables.";
    assert_eq!(told(&error), (wrong, refused, Some(detail), None));
}

#[test]
fn a_row_of_another_server_goes_to_its_partition() {
    let mut kit = Kit::new(&functions());
    let [p, p1, p2] = partitions(&mut kit);
    let rel = relation(&mut kit, p);
    let s = &mut kit.session;
    let mut writer = ReplicaWriter::new(s, &rel).unwrap();
    let mut goes = |a: i32| {
        let row = values(&[Some(a), Some(100)]);
        writer.partition(s, row).map(|(rel, row)| (rel.oid, row))
    };
    assert_eq!(goes(2).unwrap(), (p1, values(&[Some(2), Some(100)])));
    // The columns of the second partition are in the other order.
    assert_eq!(goes(11).unwrap(), (p2, values(&[Some(100), Some(11)])));
    assert_eq!(goes(4).unwrap_err().message, "no partition of relation \"p\" found for row");
}

#[test]
fn a_row_and_its_key_are_written_for_who_applies_the_change() {
    let (mut kit, m) = kit();
    let rel = relation(&mut kit, m);
    let index = relation(&mut kit, rel.indexes[0]);
    let s = &mut kit.session;
    let row = values(&[Some(1), None, None]);
    let whole = row_text(s, &rel, &row, &Bitmapset::default()).unwrap();
    assert_eq!(whole.as_deref(), Some("(1, null, null)"));
    assert_eq!(key_text(s, &rel, &index, &row).unwrap().as_deref(), Some("(id)=(1)"));
}
