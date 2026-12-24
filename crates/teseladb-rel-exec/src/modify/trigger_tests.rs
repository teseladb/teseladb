//! Triggers. What they are given, their order and the errors are those the reference gives for the same statements over the
//! same tables.

use std::rc::Rc;

use teseladb_rel_catalog::forms::{Form, PgTrigger, Vector};
use teseladb_rel_core::functions::{F_SUPPRESS_REDUNDANT_UPDATES_TRIGGER, F_UNIQUE_KEY_RECHECK};
use teseladb_rel_core::ids::{
    pg_class, pg_constraint, pg_index, pg_namespace, pg_trigger as tg, pg_type as t,
};
use teseladb_rel_core::services::{Isolation, RowId};
use teseladb_rel_core::sites::{RowSite, TriggerSites};
use teseladb_rel_core::table_use::check_not_in_use;
use teseladb_rel_core::trigger::TriggerData;
use teseladb_rel_core::{Datum, FnCall, Oid, PgFn, Row, Session, SqlResult, record, states};
use teseladb_rel_nodes::{
    Bitmapset, CmdType, Const, ConstraintsSetStmt, MergeMatchKind, ModifyTable, Node,
    OnConflictAction, RangeVar, to_text,
};
use teseladb_rel_testkit::Kit;

use super::merge_tests::{self, merge, merged, partitions, when};
use super::race_tests::{Left, blind};
use super::recheck::Recheck;
use super::target::Target;
use super::tests::{
    INNER, add, change, contents, equal, functions, insert, new, old, on_conflict, prepared,
    remove, row, run, statement, update, with_triggers, write,
};
use super::write::Writer;
use crate::instrument::tests::{COUNTS, measured};
use crate::node::tests::{LT, PLUS, int, op, targets, var};
use crate::state::EState;

pub(super) const ROW: i32 = tg::TRIGGER_TYPE_ROW;
pub(super) const BEFORE: i32 = tg::TRIGGER_TYPE_BEFORE;
const INSTEAD: i32 = tg::TRIGGER_TYPE_INSTEAD;
pub(super) const INSERT: i32 = tg::TRIGGER_TYPE_INSERT;
pub(super) const UPDATE: i32 = tg::TRIGGER_TYPE_UPDATE;
pub(super) const DELETE: i32 = tg::TRIGGER_TYPE_DELETE;
pub(super) const ANY: i32 = INSERT | UPDATE | DELETE;

/// The function of a trigger that is not of the executor, which the tests put in the place of one of a user.
const FUNCTION: Oid = Oid(3752);
/// The constraint of the key that is checked later.
const LATER: Oid = Oid(90100);

/// What the triggers saw.
#[derive(Default)]
struct Log(Vec<String>);

/// Where the rows they were given were.
#[derive(Default)]
struct Sites(Vec<TriggerSites>);

fn text(row: &Row) -> String {
    let value =
        |v: &Option<Datum>| v.as_ref().map_or(String::new(), |v| v.as_i32().unwrap().to_string());
    format!("({})", row.0.iter().map(value).collect::<Vec<_>>().join(","))
}

/// Notes what it is given, and does with the row what the argument of its trigger says.
fn notes(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let data: Rc<TriggerData> = call.state.context.clone().unwrap().downcast().unwrap();
    let mut line = format!("{} {:?} {:?}", data.trigger.name, data.when, data.op);
    for row in [&data.row, &data.new_row].into_iter().flatten() {
        line += &format!(" {}", text(row));
    }
    for (name, rows) in [("gone", &data.old_rows), ("come", &data.new_rows)] {
        if let Some(rows) = rows {
            line += &format!(" {name}{}", rows.iter().map(text).collect::<String>());
        }
    }
    s.slot::<Log>().0.push(line);
    let sites = std::mem::take(s.slot::<TriggerSites>());
    s.slot::<Sites>().0.push(sites);
    let row = data.new_row.clone().or(data.row.clone());
    let plus = |at: i16, by: i32| {
        row.as_ref().map(|r| r.with(at, Some((r.need(at).unwrap().as_i32().unwrap() + by).into())))
    };
    let result = match data.trigger.arguments.first().map(String::as_str) {
        Some("skip") => None,
        Some("more") if data.op != teseladb_rel_core::trigger::TriggerOp::Delete => plus(2, 1),
        Some("moves") => plus(1, 10),
        _ => row,
    };
    // The language of the function gives nothing for a statement.
    *data.result.borrow_mut() = result.filter(|_| data.for_each_row);
    Ok(None)
}

pub(super) fn all_functions() -> Vec<(&'static str, PgFn)> {
    let mut all = functions();
    all.push(("tsvector_update_trigger_byid", notes));
    all.extend(crate::trigger::FUNCTIONS);
    all
}

pub(super) fn kit() -> (Kit, Oid) {
    prepared(Kit::new(&all_functions()))
}

pub(super) fn given(
    kit: &mut Kit,
    table: Oid,
    name: &str,
    kind: i32,
    to: impl FnOnce(&mut PgTrigger),
) {
    with_triggers(kit, table);
    let s = &mut kit.session;
    let mut row = PgTrigger {
        oid: s.catalog().new_oid(s, PgTrigger::CATALOG).unwrap(),
        tgrelid: table,
        tgname: name.to_owned(),
        tgfoid: FUNCTION,
        tgtype: kind as i16,
        tgenabled: b'O',
        ..PgTrigger::default()
    };
    to(&mut row);
    s.catalog().insert(s, PgTrigger::CATALOG, row.row()).unwrap();
}

pub(super) fn argument(row: &mut PgTrigger, value: &str) {
    let bytes = [value.as_bytes(), b"\0"].concat();
    (row.tgnargs, row.tgargs) = (1, Some(Datum::bytes(bytes)));
}

pub(super) fn plain(_: &mut PgTrigger) {}

pub(super) fn seen(kit: &mut Kit) -> Vec<String> {
    std::mem::take(&mut kit.session.slot::<Log>().0)
}

/// The triggers of the script the reference ran.
fn with_all(kit: &mut Kit, m: Oid) {
    given(kit, m, "a_bs", BEFORE | ANY, plain);
    given(kit, m, "b_br", ROW | BEFORE | ANY, plain);
    given(kit, m, "c_ar", ROW | ANY, plain);
    given(kit, m, "d_as", ANY, plain);
    given(kit, m, "e_of", ROW | UPDATE, |row| {
        row.tgattr = Vector(vec![2]);
        row.tgqual = Some(to_text(&op(LT, var(1, 2), var(2, 2))));
    });
    given(kit, m, "f_ofid", ROW | UPDATE, |row| row.tgattr = Vector(vec![1]));
    given(kit, m, "g_ofd", BEFORE | UPDATE, |row| row.tgattr = Vector(vec![3]));
    given(kit, m, "h_ins", INSERT, |row| row.tgnewtable = Some("come".to_owned()));
    given(kit, m, "i_upd", UPDATE, |row| {
        (row.tgoldtable, row.tgnewtable) = (Some("gone".to_owned()), Some("come".to_owned()));
    });
    given(kit, m, "j_del", DELETE, |row| row.tgoldtable = Some("gone".to_owned()));
}

fn at(id: i32) -> Option<Node> {
    Some(equal(var(1, 1), int(id)))
}

#[test]
fn the_triggers_of_a_statement_run_in_their_order() {
    let (mut kit, m) = kit();
    with_all(&mut kit, m);
    write(&mut kit, m, insert(&[(3, Some(30)), (4, Some(40))], vec![])).unwrap();
    let wanted = [
        "a_bs Before Insert",
        "b_br Before Insert (3,30,)",
        "b_br Before Insert (4,40,)",
        "c_ar After Insert (3,30,31)",
        "c_ar After Insert (4,40,41)",
        "d_as After Insert",
        "h_ins After Insert come(3,30,31)(4,40,41)",
    ];
    assert_eq!(seen(&mut kit), wanted);

    write(&mut kit, m, update(2, op(PLUS, var(1, 2), int(1)), at(1), vec![])).unwrap();
    // It is the language of the function that empties the generated column of the new row.
    let wanted = [
        "a_bs Before Update",
        "g_ofd Before Update",
        "b_br Before Update (1,10,11) (1,11,11)",
        "c_ar After Update (1,10,11) (1,11,12)",
        "e_of After Update (1,10,11) (1,11,12)",
        "d_as After Update",
        "i_upd After Update gone(1,10,11) come(1,11,12)",
    ];
    assert_eq!(seen(&mut kit), wanted);

    write(&mut kit, m, update(2, int(5), at(1), vec![])).unwrap();
    assert!(!seen(&mut kit).iter().any(|l| l.starts_with("e_of")));

    write(&mut kit, m, remove(at(4), vec![])).unwrap();
    let wanted = [
        "a_bs Before Delete",
        "b_br Before Delete (4,40,41)",
        "c_ar After Delete (4,40,41)",
        "d_as After Delete",
        "j_del After Delete gone(4,40,41)",
    ];
    assert_eq!(seen(&mut kit), wanted);

    // Those of the statement run without any row too.
    write(&mut kit, m, remove(at(40), vec![])).unwrap();
    let wanted = ["a_bs Before Delete", "d_as After Delete", "j_del After Delete gone"];
    assert_eq!(seen(&mut kit), wanted);
}

#[test]
fn a_trigger_knows_where_its_rows_are() {
    let (mut kit, m) = kit();
    given(&mut kit, m, "b_br", ROW | BEFORE | ANY, plain);
    given(&mut kit, m, "c_ar", ROW | ANY, plain);
    let mut sites = |node| {
        write(&mut kit, m, node).unwrap();
        std::mem::take(&mut kit.session.slot::<Sites>().0)
    };
    let both = |row, new_row| TriggerSites { row, new_row };
    let (formed, unknown) = (RowSite::Formed, RowSite::Unknown);
    // Nobody read the row after it was written.
    let wanted = [both(formed, unknown), both(unknown, unknown)];
    assert_eq!(sites(insert(&[(3, Some(30))], vec![])), wanted);
    let changed = sites(update(2, int(5), at(3), vec![]));
    let old = changed[0].row;
    assert!(matches!(old, RowSite::Stored(site) if site.table == m));
    assert_eq!(changed, [both(old, formed), both(old, unknown)]);
    let gone = sites(remove(at(3), vec![]));
    assert!(gone.iter().all(|g| matches!(g.row, RowSite::Stored(_)) && g.new_row == unknown));
    assert_eq!(gone.len(), 2);
}

#[test]
fn a_repeated_key_runs_the_triggers_of_both() {
    let (mut kit, m) = kit();
    with_all(&mut kit, m);
    let action = OnConflictAction::OnconflictUpdate;
    let node = on_conflict(&mut kit, m, action, insert(&[(2, Some(1)), (5, Some(50))], vec![]));
    let node = ModifyTable {
        on_conflict_set: targets(vec![var(INNER, 2)]),
        on_conflict_cols: vec![Node::IntItem(2)],
        ..node
    };
    write(&mut kit, m, node).unwrap();
    let wanted = [
        "a_bs Before Insert",
        "a_bs Before Update",
        "g_ofd Before Update",
        "b_br Before Insert (2,1,)",
        "b_br Before Update (2,20,21) (2,1,21)",
        "b_br Before Insert (5,50,)",
        "c_ar After Update (2,20,21) (2,1,2)",
        "c_ar After Insert (5,50,51)",
        "d_as After Update",
        "i_upd After Update gone(2,20,21) come(2,1,2)",
        "d_as After Insert",
        "h_ins After Insert come(5,50,51)",
    ];
    assert_eq!(seen(&mut kit), wanted);
}

#[test]
fn a_merge_runs_the_triggers_of_what_it_can_do() {
    let mut kit = Kit::new(&all_functions());
    let table = kit.table("t", &[("id", t::INT4OID), ("n", t::INT4OID)], &["id"]);
    kit.rows(table, vec![vec![Some(1.into()), Some(11.into())]]);
    given(&mut kit, table, "a_bs", BEFORE | ANY, plain);
    given(&mut kit, table, "b_br", ROW | BEFORE | ANY, plain);
    given(&mut kit, table, "c_ar", ROW | ANY, plain);
    given(&mut kit, table, "d_as", ANY, plain);
    given(&mut kit, table, "j_del", DELETE, |row| row.tgoldtable = Some("gone".to_owned()));
    let both = vec![var(INNER, 1), var(INNER, 2)];
    let actions = vec![
        when(MergeMatchKind::MergeWhenMatched, CmdType::CmdDelete, vec![]),
        when(MergeMatchKind::MergeWhenNotMatchedByTarget, CmdType::CmdInsert, both),
    ];
    merged(&mut kit, table, merge(&[(1, 0), (9, 90)], false, actions, vec![])).unwrap();
    let wanted = [
        "a_bs Before Insert",
        "a_bs Before Delete",
        "b_br Before Delete (1,11)",
        "b_br Before Insert (9,90)",
        "c_ar After Delete (1,11)",
        "c_ar After Insert (9,90)",
        "d_as After Delete",
        "j_del After Delete gone(1,11)",
        "d_as After Insert",
    ];
    assert_eq!(seen(&mut kit), wanted);
}

#[test]
fn a_trigger_before_a_row_can_change_it_or_leave_it_out() {
    let (mut kit, m) = kit();
    given(&mut kit, m, "more", ROW | BEFORE | INSERT | UPDATE, |row| argument(row, "more"));
    let list = || vec![var(1, 2), var(1, 3)];
    let done = write(&mut kit, m, insert(&[(3, Some(30))], list()));
    assert_eq!(done, Ok((vec![row([31, 32])], 1)));
    let done = write(&mut kit, m, update(2, int(7), at(1), list()));
    assert_eq!(done, Ok((vec![row([8, 9])], 1)));

    given(&mut kit, m, "skip", ROW | BEFORE | ANY, |row| argument(row, "skip"));
    let before = contents(&mut kit, m);
    assert_eq!(write(&mut kit, m, insert(&[(4, Some(40))], list())), Ok((vec![], 0)));
    assert_eq!(write(&mut kit, m, update(2, int(7), None, list())), Ok((vec![], 0)));
    assert_eq!(write(&mut kit, m, remove(None, list())), Ok((vec![], 0)));
    assert_eq!(contents(&mut kit, m), before);
}

#[test]
fn an_update_that_changes_nothing_can_be_left_out() {
    let (mut kit, m) = kit();
    let suppress = F_SUPPRESS_REDUNDANT_UPDATES_TRIGGER;
    given(&mut kit, m, "z", ROW | BEFORE | UPDATE, |row| row.tgfoid = suppress);
    let done = write(&mut kit, m, update(2, int(10), None, vec![]));
    assert_eq!(done, Ok((vec![vec![]], 1)));
    let error = kit.session.call(suppress, Oid::INVALID, &[]).unwrap_err();
    assert_eq!(error.message, "suppress_redundant_updates_trigger: must be called as trigger");
    assert_eq!(error.code, states::E_R_I_E_TRIGGER_PROTOCOL_VIOLATED);
}

#[test]
fn a_trigger_can_run_only_on_one_side_of_a_replica() {
    let (mut kit, m) = kit();
    given(&mut kit, m, "disabled", ROW | INSERT, |row| row.tgenabled = b'D');
    given(&mut kit, m, "origin", ROW | INSERT, plain);
    given(&mut kit, m, "replica", ROW | INSERT, |row| row.tgenabled = b'R');
    given(&mut kit, m, "always", ROW | INSERT, |row| row.tgenabled = b'A');
    write(&mut kit, m, insert(&[(3, Some(1))], vec![])).unwrap();
    assert_eq!(seen(&mut kit), ["always After Insert (3,1,2)", "origin After Insert (3,1,2)"]);
}

#[test]
fn a_row_changed_by_a_trigger_of_the_statement_is_an_error() {
    // This store takes the lock for the triggers as a write, which is not one of the statement.
    let (mut kit, m) = prepared(blind());
    given(&mut kit, m, "t", ROW | BEFORE | UPDATE | DELETE, |row| row.tgenabled = b'R');
    let says = |what: &str| {
        let by = "was already modified by an operation triggered by the current command";
        (states::TRIGGERED_DATA_CHANGE_VIOLATION, format!("tuple to be {what} {by}"))
    };
    let error = write(&mut kit, m, update(2, int(2), at(1), vec![])).unwrap_err();
    assert_eq!((error.code, error.message), says("updated"));
    let error = write(&mut kit, m, remove(at(2), vec![])).unwrap_err();
    assert_eq!((error.code, error.message), says("deleted"));
}

#[test]
fn a_view_is_changed_by_its_triggers() {
    let (mut kit, v) = kit();
    // The row of a view comes whole from the plan.
    let s = &mut kit.session;
    let desc = s.relation(v).unwrap().desc.clone();
    let desc = record::bless(s, &desc);
    let whole = Row(vec![Some(1.into()), Some(10.into()), Some(11.into())]);
    let whole = record::form(s, &desc, whole).unwrap();
    let over = |mut node: ModifyTable| {
        let Some(Node::SeqScan(scan)) = &mut node.plan.lefttree else { unreachable!() };
        let last = scan.scan.plan.targetlist.last_mut();
        let Some(Node::TargetEntry(last)) = last else { unreachable!() };
        last.resname = Some("wholerow".to_owned());
        let (consttype, constvalue) = (t::RECORDOID, Some(whole.clone()));
        let constant = Const { consttype, constvalue, constlen: -1, ..Const::default() };
        last.expr = Some(constant.into());
        node
    };
    let is_v = |r: &Row| r.oid(pg_class::OID) == Ok(v);
    let kind = [(pg_class::RELKIND, pg_class::RELKIND_VIEW.into())];
    change(&mut kit.session, pg_class::RELATION_RELATION_ID, is_v, &kind);
    let error = write(&mut kit, v, insert(&[(5, Some(5))], vec![])).unwrap_err();
    assert_eq!(error.code, states::OBJECT_NOT_IN_PREREQUISITE_STATE);
    assert_eq!(error.message, "cannot insert into view \"m\"");
    let hint = "To enable inserting into the view, provide an INSTEAD OF INSERT trigger or an unconditional ON INSERT DO INSTEAD rule.";
    assert_eq!(error.fields.hint.as_deref(), Some(hint));

    given(&mut kit, v, "x", ROW | INSTEAD | ANY, |row| argument(row, "more"));
    let done = write(&mut kit, v, insert(&[(5, Some(5))], vec![var(1, 1), var(1, 2)]));
    assert_eq!(done, Ok((vec![row([5, 6])], 1)));
    let node = over(update(2, int(8), at(1), vec![old(2), new(2)]));
    assert_eq!(write(&mut kit, v, node), Ok((vec![row([10, 9])], 1)));
    let node = over(remove(at(1), vec![var(1, 2)]));
    assert_eq!(write(&mut kit, v, node), Ok((vec![row([10])], 1)));
    let wanted = [
        "x InsteadOf Insert (5,5,)",
        "x InsteadOf Update (1,10,11) (1,8,11)",
        "x InsteadOf Delete (1,10,11)",
    ];
    assert_eq!(seen(&mut kit), wanted);
}

#[test]
fn a_row_that_changes_of_partition_is_deleted_and_inserted() {
    let mut kit = Kit::new(&all_functions());
    let tables = partitions(&mut kit);
    for table in &tables[1..] {
        given(&mut kit, *table, "r_ar", ROW | ANY, |row| row.tgparentid = Oid(1));
        given(&mut kit, *table, "s_br", ROW | BEFORE | ANY, |row| row.tgparentid = Oid(1));
    }
    given(&mut kit, tables[0], "n_upd", UPDATE, |row| {
        (row.tgoldtable, row.tgnewtable) = (Some("gone".to_owned()), Some("come".to_owned()));
    });
    run(&mut kit, merge_tests::over(tables, merge_tests::add(&[(1, 5)]))).unwrap();
    seen(&mut kit);
    let moves = merge_tests::change(tables, |a| op(PLUS, a, int(10)));
    run(&mut kit, moves).unwrap();
    // The columns of the second partition are in the other order.
    let wanted = [
        "s_br Before Update (1,5) (11,5)",
        "s_br Before Delete (1,5)",
        "s_br Before Insert (5,11)",
        "r_ar After Delete (1,5)",
        "r_ar After Insert (5,11)",
        "n_upd After Update gone(1,5) come(11,5)",
    ];
    assert_eq!(seen(&mut kit), wanted);

    given(&mut kit, tables[1], "mv", ROW | BEFORE | INSERT, |row| {
        row.tgparentid = Oid(1);
        argument(row, "moves");
    });
    let error = run(&mut kit, merge_tests::over(tables, merge_tests::add(&[(2, 1)]))).unwrap_err();
    assert_eq!(error.code, states::FEATURE_NOT_SUPPORTED);
    let detail = "Before executing trigger \"mv\", the row was to be in partition \"public.p1\".";
    assert_eq!(error.fields.detail.as_deref(), Some(detail));
}

/// Makes the key of `m` one that is checked at the end of the transaction, with the name `m_id_key`.
fn deferred(kit: &mut Kit, m: Oid) {
    let index = kit.session.relation(m).unwrap().indexes[0];
    let is = |r: &Row| r.oid(pg_index::INDEXRELID) == Ok(index);
    let later = [(pg_index::INDIMMEDIATE, false.into())];
    change(&mut kit.session, pg_index::INDEX_RELATION_ID, is, &later);
    let values = [
        (pg_constraint::OID, LATER.into()),
        (pg_constraint::CONNAME, "m_id_key".into()),
        (pg_constraint::CONNAMESPACE, Oid(pg_namespace::PG_PUBLIC_NAMESPACE as u32).into()),
        (pg_constraint::CONTYPE, pg_constraint::CONSTRAINT_UNIQUE.into()),
        (pg_constraint::CONDEFERRABLE, true.into()),
        (pg_constraint::CONPARENTID, Oid::INVALID.into()),
    ];
    let columns = pg_constraint::NATTS_PG_CONSTRAINT;
    add(&mut kit.session, pg_constraint::CONSTRAINT_RELATION_ID, columns, &values);
    given(kit, m, "u", ROW | INSERT | UPDATE, |row| {
        row.tgfoid = F_UNIQUE_KEY_RECHECK;
        row.tgisinternal = true;
        (row.tgdeferrable, row.tginitdeferred) = (true, true);
        (row.tgconstrindid, row.tgconstraint) = (index, LATER);
    });
}

fn begin(kit: &mut Kit) {
    let s = &mut kit.session;
    s.txn().begin(s, Isolation::ReadCommitted, false, false).unwrap();
}

fn commit(kit: &mut Kit) -> SqlResult<()> {
    let s = &mut kit.session;
    s.txn().commit(s)
}

fn rollback(kit: &mut Kit) {
    let s = &mut kit.session;
    s.txn().rollback(s).unwrap();
}

fn set_constraints(kit: &mut Kit, names: &[&str], deferred: bool) -> SqlResult<()> {
    let name = |n: &&str| RangeVar { relname: Some((*n).to_owned()), ..RangeVar::default() }.into();
    let constraints = names.iter().map(name).collect();
    crate::set_constraints(&mut kit.session, &ConstraintsSetStmt { constraints, deferred })
}

#[test]
fn a_key_can_be_checked_at_the_end_of_the_transaction() {
    let (mut kit, m) = kit();
    deferred(&mut kit, m);
    let repeated = |id: i32| insert(&[(id, Some(1))], vec![]);
    let detail = |id: i32| Some(format!("Key (id)=({id}) already exists."));
    begin(&mut kit);
    write(&mut kit, m, repeated(1)).unwrap();
    assert_eq!(contents(&mut kit, m).len(), 3);
    let error = check_not_in_use(&mut kit.session, m, "m", "ALTER TABLE").unwrap_err();
    assert_eq!(error.message, "cannot ALTER TABLE \"m\" because it has pending trigger events");
    let error = set_constraints(&mut kit, &["m_id_key"], false).unwrap_err();
    assert_eq!(error.code, states::UNIQUE_VIOLATION);
    assert_eq!(error.fields.detail, detail(1));
    rollback(&mut kit);
    check_not_in_use(&mut kit.session, m, "m", "ALTER TABLE").unwrap();

    // The first row has the key of the second one for a moment.
    begin(&mut kit);
    write(&mut kit, m, update(1, op(PLUS, var(1, 1), int(1)), None, vec![])).unwrap();
    commit(&mut kit).unwrap();
    assert_eq!(contents(&mut kit, m).len(), 2);

    begin(&mut kit);
    write(&mut kit, m, repeated(3)).unwrap();
    assert_eq!(commit(&mut kit).unwrap_err().fields.detail, detail(3));
    rollback(&mut kit);

    // It can be asked for at once from the start.
    begin(&mut kit);
    set_constraints(&mut kit, &[], false).unwrap();
    let error = write(&mut kit, m, repeated(3)).unwrap_err();
    assert_eq!(error.code, states::UNIQUE_VIOLATION);
    rollback(&mut kit);
}

#[test]
fn a_part_of_a_transaction_that_is_undone_takes_its_triggers() {
    let (mut kit, m) = kit();
    deferred(&mut kit, m);
    let repeated = || insert(&[(30, Some(1))], vec![]);
    begin(&mut kit);
    write(&mut kit, m, repeated()).unwrap();
    let s = &mut kit.session;
    s.txn().sub_begin(s).unwrap();
    write(&mut kit, m, repeated()).unwrap();
    let s = &mut kit.session;
    s.txn().sub_abort(s).unwrap();
    commit(&mut kit).unwrap();
    assert_eq!(contents(&mut kit, m).len(), 3);

    begin(&mut kit);
    let s = &mut kit.session;
    s.txn().sub_begin(s).unwrap();
    write(&mut kit, m, repeated()).unwrap();
    let s = &mut kit.session;
    s.txn().sub_commit(s).unwrap();
    assert_eq!(commit(&mut kit).unwrap_err().code, states::UNIQUE_VIOLATION);
}

#[test]
fn a_constraint_to_defer_has_to_exist_and_to_allow_it() {
    let (mut kit, m) = kit();
    deferred(&mut kit, m);
    begin(&mut kit);
    let error = set_constraints(&mut kit, &["nope"], true).unwrap_err();
    let message = "constraint \"nope\" does not exist";
    assert_eq!((error.code, &*error.message), (states::UNDEFINED_OBJECT, message));
    let is = |r: &Row| r.oid(pg_constraint::OID) == Ok(LATER);
    let fixed = [(pg_constraint::CONDEFERRABLE, false.into())];
    change(&mut kit.session, pg_constraint::CONSTRAINT_RELATION_ID, is, &fixed);
    let error = set_constraints(&mut kit, &["m_id_key"], true).unwrap_err();
    let message = "constraint \"m_id_key\" is not deferrable";
    assert_eq!((error.code, &*error.message), (states::WRONG_OBJECT_TYPE, message));
}

#[test]
fn a_table_is_emptied_between_its_triggers() {
    let (mut kit, m) = kit();
    given(&mut kit, m, "a", BEFORE | tg::TRIGGER_TYPE_TRUNCATE, plain);
    given(&mut kit, m, "b", tg::TRIGGER_TYPE_TRUNCATE, plain);
    let s = &mut kit.session;
    let rel = s.relation(m).unwrap();
    let mut empty = |s: &mut Session| {
        s.slot::<Log>().0.push("emptied".to_owned());
        s.store().truncate(s, &rel)
    };
    crate::truncating(s, std::slice::from_ref(&rel), &mut empty).unwrap();
    assert_eq!(seen(&mut kit), ["a Before Truncate", "emptied", "b After Truncate"]);
}

#[test]
fn rows_from_outside_run_the_triggers() {
    let (mut kit, m) = kit();
    with_all(&mut kit, m);
    let s = &mut kit.session;
    let rel = s.relation(m).unwrap();
    let mut sink = crate::insert(s, &rel).unwrap();
    assert_eq!(sink.row(s, &Row(vec![Some(3.into()), Some(30.into()), None])), Ok(true));
    sink.finish(s).unwrap();
    let wanted = [
        "a_bs Before Insert",
        "b_br Before Insert (3,30,)",
        "c_ar After Insert (3,30,31)",
        "d_as After Insert",
        "h_ins After Insert come(3,30,31)",
    ];
    assert_eq!(seen(&mut kit), wanted);
}

#[test]
fn a_part_of_a_with_that_changes_rows_runs_to_its_end() {
    let (mut kit, m) = kit();
    given(&mut kit, m, "c", ROW | INSERT, plain);
    let mut part = insert(&[(3, Some(30)), (4, Some(40))], vec![var(1, 1)]);
    part.can_set_tag = false;
    let mut stmt = statement(m, CmdType::CmdSelect, teseladb_rel_nodes::ResultPlan::default());
    stmt.has_modifying_cte = true;
    stmt.subplans = vec![part.into()];
    run(&mut kit, stmt).unwrap();
    assert_eq!(contents(&mut kit, m).len(), 4);
    assert_eq!(seen(&mut kit).len(), 2);
}

#[test]
fn how_many_times_each_trigger_ran() {
    let (mut kit, m) = kit();
    given(&mut kit, m, "b_br", ROW | BEFORE | ANY, plain);
    given(&mut kit, m, "d_as", ANY, |row| row.tgconstraint = Oid(77));
    let node = insert(&[(3, Some(30)), (4, Some(40))], vec![]);
    let report = measured(&mut kit, statement(m, CmdType::CmdInsert, node), COUNTS);
    let ran = report.triggers.iter().map(|t| (t.relation, &t.name[..], t.constraint, t.calls));
    let wanted = [(m, "b_br", Oid::INVALID, 2), (m, "d_as", Oid(77), 1)];
    assert_eq!(ran.collect::<Vec<_>>(), wanted);
}

#[test]
fn a_trigger_dropped_before_its_event_runs_does_nothing() {
    let (mut kit, m) = kit();
    given(&mut kit, m, "later", ROW | INSERT, |row| {
        (row.tgdeferrable, row.tginitdeferred) = (true, true);
    });
    begin(&mut kit);
    write(&mut kit, m, insert(&[(5, Some(1))], vec![])).unwrap();
    commit(&mut kit).unwrap();
    assert_eq!(seen(&mut kit), ["later After Insert (5,1,2)"]);
    begin(&mut kit);
    write(&mut kit, m, insert(&[(6, Some(1))], vec![])).unwrap();
    let s = &mut kit.session;
    let rows = s.catalog().scan(s, PgTrigger::CATALOG, &[(tg::TGRELID, m.into())]).unwrap();
    s.catalog().delete(s, PgTrigger::CATALOG, &rows[0]).unwrap();
    commit(&mut kit).unwrap();
    assert_eq!(seen(&mut kit), Vec::<String>::new());
}

#[test]
fn the_last_change_of_a_row_can_be_of_another_statement() {
    let (mut kit, m) = prepared(blind());
    let s = &mut kit.session;
    let es = EState::new(Rc::default(), Rc::new([]));
    es.calls_out.set(true);
    let rel = s.relation(m).unwrap();
    let target = Target::over(rel, 1, Bitmapset::default(), Bitmapset::default());
    let recheck = Recheck::new(Node::Null, Vec::new());
    let writer = Writer::new(CmdType::CmdUpdate, vec![target], 0, recheck);
    let [first, now] = [1, 2].map(|n: u8| RowId(Rc::from([n])));
    // The statement does not know who changed a row it has not written.
    assert_eq!(writer.changed_by_another(s, &es, 0, &first), Ok(true));
    // Another transaction left it in another place, and nobody of this one has changed it there.
    writer.follow(&es, 0, &first, &now);
    assert_eq!(writer.changed_by_another(s, &es, 0, &first), Ok(true));
    writer.note(&es, 0, &now, Some(&now));
    assert_eq!(writer.changed_by_another(s, &es, 0, &first), Ok(false));
    // A function changes it after the statement.
    s.slot::<Left>().0.push(now.clone());
    assert_eq!(writer.changed_by_another(s, &es, 0, &first), Ok(true));
    writer.note(&es, 0, &now, None);
    assert_eq!(writer.changed_by_another(s, &es, 0, &first), Ok(false));
}
