use std::cell::RefCell;

use teseladb_rel_catalog::describe::regtypes::table_oid;
use teseladb_rel_catalog::events::CommandWatch;
use teseladb_rel_catalog::forms::PgIndex;
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::services::Isolation;
use teseladb_rel_core::table_use::check_not_in_use;
use teseladb_rel_core::{CacheId, Oid, Session, SqlResult};
use teseladb_rel_nodes::Node;
use teseladb_rel_nodes::hooks::OutsideBlocks;
use teseladb_rel_testkit::{ActiveSnapshots, Kit};

use crate::links::Links;
use crate::rows::{cached, class, save};
use crate::testing::{fails, kit, run, script, told};

#[test]
fn create_index_says_and_leaves_what_the_reference_does() {
    script::check(&mut kit(), include_str!("../testing/data/index.out"));
}

#[test]
fn reindex_says_what_the_reference_does() {
    script::check(&mut kit(), include_str!("../testing/data/reindex.out"));
}

thread_local! {
    static STEPS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

fn index_row(s: &mut Session, index: Oid) -> PgIndex {
    cached(s, CacheId::Indexrelid, &[index.into()], "an index").unwrap()
}

fn step(s: &mut Session, what: &str, index: Oid) {
    let (name, of) = (class(s, index).unwrap().relname, index_row(s, index));
    let state = (of.indislive, of.indisready, of.indisvalid);
    STEPS.with_borrow_mut(|steps| steps.push(format!("{what} {name} {state:?}")));
}

/// Leaves an index in a state, in a transaction of its own.
fn set(s: &mut Session, index: Oid, live: bool, usable: bool) -> SqlResult<()> {
    let txn = s.txn();
    txn.begin(s, Isolation::ReadCommitted, false, false)?;
    write(s, index, live, usable)?;
    txn.commit(s)
}

fn write(s: &mut Session, index: Oid, live: bool, usable: bool) -> SqlResult<()> {
    let mut of = index_row(s, index);
    (of.indislive, of.indisready, of.indisvalid) = (live, usable, usable);
    save(s, &of)?;
    increment(s)
}

fn by_states() -> Kit {
    let mut kit = kit();
    let s = &mut kit.session;
    *s.slot::<OutsideBlocks>() = OutsideBlocks(|_, _, _| Ok(()));
    let links = s.slot::<Links>();
    links.prepare_index = |s, index| {
        step(s, "prepare", index);
        Ok(())
    };
    links.fill_index = |s, index| {
        step(s, "fill", index);
        set(s, index, true, true)
    };
    links.leave_index = |s, index| {
        step(s, "leave", index);
        set(s, index, false, false)
    };
    run(s, "create table t (a int primary key, b int); create index t_b on t (b)").unwrap();
    kit
}

fn steps() -> Vec<String> {
    STEPS.take()
}

#[test]
fn an_index_made_or_dropped_concurrently_goes_by_states() {
    let mut kit = by_states();
    let s = &mut kit.session;
    run(s, "create index concurrently c on t (b, a)").unwrap();
    let index = table_oid(s, "c").unwrap();
    assert!(index_row(s, index).indisvalid);
    assert_eq!(steps(), ["prepare c (true, false, false)", "fill c (true, false, false)"]);
    run(s, "drop index concurrently c").unwrap();
    assert_eq!(steps(), ["leave c (true, true, true)"]);
    assert_eq!(fails(s, "drop index c"), "index \"c\" does not exist");
    // A temporary table is of this session alone.
    run(s, "create temp table own (a int); create index concurrently own_a on own (a)").unwrap();
    assert!(steps().is_empty());
}

#[test]
fn an_index_made_again_concurrently_takes_the_entries_of_its_copy() {
    let mut kit = by_states();
    let s = &mut kit.session;
    let index = table_oid(s, "t_b").unwrap();
    let before = class(s, index).unwrap().relfilenode;
    run(s, "reindex index concurrently t_b").unwrap();
    let wanted = [
        "prepare t_b_ccnew (true, false, false)",
        "fill t_b_ccnew (true, false, false)",
        "leave t_b_ccnew (true, true, true)",
    ];
    assert_eq!(steps(), wanted);
    assert_eq!(table_oid(s, "t_b").unwrap(), index);
    assert_ne!(class(s, index).unwrap().relfilenode, before);
    assert_eq!(fails(s, "drop index t_b_ccnew"), "index \"t_b_ccnew\" does not exist");
    // One that was left halfway can be read when it ends.
    write(s, index, true, false).unwrap();
    run(s, "reindex index concurrently t_b").unwrap();
    assert!(index_row(s, index).indisvalid);
    steps();
    write(s, index, true, false).unwrap();
    run(s, "reindex table concurrently t").unwrap();
    assert!(steps().is_empty());
    assert_eq!(told(&kit), ["skipping reindex of invalid index \"public.t_b\""]);
}

/// `create_index.sql` of the reference: a function of the index drops another one of the command.
#[test]
fn what_an_index_made_again_concurrently_runs_cannot_drop_those_of_the_command() {
    let mut kit = by_states();
    let s = &mut kit.session;
    s.slot::<Links>().fill_index = |s, _| {
        let txn = s.txn();
        txn.begin(s, Isolation::ReadCommitted, false, false)?;
        let done = run(s, "drop index t_b");
        txn.rollback(s)?;
        done.map(|_| ())
    };
    let refused =
        "cannot DROP INDEX \"t_b\" because it is being used by active queries in this session";
    assert_eq!(fails(s, "reindex index concurrently t_b"), refused);
    let index = table_oid(s, "t_b").unwrap();
    check_not_in_use(s, index, "t_b", "DROP INDEX").unwrap();
}

#[test]
fn reindex_goes_through_the_relations_one_by_one() {
    let mut kit = by_states();
    let s = &mut kit.session;
    run(s, "create table p (a int, b int) partition by list (a)").unwrap();
    run(s, "create table p1 partition of p for values in (1); create index p_b on p (b)").unwrap();
    run(s, "reindex (verbose) table p").unwrap();
    assert_eq!(
        told(&kit),
        ["index \"p1_b_idx\" was reindexed", "table \"public.p1\" was reindexed"]
    );
    let s = &mut kit.session;
    run(s, "reindex (verbose) schema public").unwrap();
    let mut said = told(&kit);
    said.retain(|text| text.starts_with("table"));
    said.sort();
    assert_eq!(said, ["table \"public.p1\" was reindexed", "table \"public.t\" was reindexed"]);
    let s = &mut kit.session;
    run(s, "reindex system").unwrap();
    assert_eq!(
        fails(s, "reindex (concurrently) system"),
        "cannot reindex system catalogs concurrently"
    );
    assert_eq!(fails(s, "reindex database nope"), "can only reindex the currently open database");
}

/// How many snapshots were put since the last time this was asked.
fn snapshots(s: &mut Session) -> usize {
    std::mem::replace(s.slot::<ActiveSnapshots>(), ActiveSnapshots(Some(0))).0.unwrap_or_default()
}

fn sees_rows(s: &mut Session, _: ObjectAddress, _: ObjectAddress, _: &Node) -> SqlResult<()> {
    STEPS.with_borrow_mut(|steps| steps.push(format!("{} snapshots", snapshots(s))));
    Ok(())
}

#[test]
fn the_partitions_are_read_at_a_snapshot_of_their_transaction() {
    let mut kit = by_states();
    let s = &mut kit.session;
    run(s, "create table p (a int, b int) partition by list (a); create index p_b on p (b)")
        .unwrap();
    run(s, "create table p1 partition of p for values in (1)").unwrap();
    run(s, "create table p2 partition of p for values in (2)").unwrap();
    s.slot::<CommandWatch>().collect = Some(sees_rows);
    snapshots(s);
    run(s, "reindex table p").unwrap();
    assert_eq!(steps(), ["1 snapshots", "1 snapshots"]);
    let s = &mut kit.session;
    snapshots(s);
    run(s, "reindex index p_b").unwrap();
    assert_eq!(steps(), ["1 snapshots", "1 snapshots"]);
}

#[test]
fn a_table_with_long_values_has_something_to_make_again() {
    let mut kit = by_states();
    let s = &mut kit.session;
    run(s, "create table short (a int, exclude using hash (a with =))").unwrap();
    run(s, "create table long (a text, exclude using hash (a with =))").unwrap();
    run(s, "reindex table concurrently short").unwrap();
    let skipped = |name| {
        format!(
            "cannot reindex exclusion constraint index \"public.{name}_a_excl\" concurrently, skipping"
        )
    };
    let none = "table \"short\" has no indexes that can be reindexed concurrently".to_owned();
    assert_eq!(told(&kit), [skipped("short"), none]);
    run(&mut kit.session, "reindex table concurrently long").unwrap();
    assert_eq!(told(&kit), [skipped("long")]);
}

#[test]
fn what_follows_a_change_by_states_is_read_at_a_snapshot() {
    let mut kit = by_states();
    let s = &mut kit.session;
    snapshots(s);
    // One for each transaction a command begins.
    for (text, begun) in [
        ("create index concurrently c on t (a)", 1),
        ("reindex index concurrently c", 2),
        ("reindex table concurrently t", 2),
        ("drop index concurrently c", 1),
        ("reindex schema public", 2),
    ] {
        run(s, text).unwrap();
        assert_eq!(snapshots(s), begun, "{text}");
    }
}
