//! F013: right after `renameCollection`, the first statement on the new name proposes the collection's schema record
//! and is planned with its version 1 on the node that ran it; a fragment on a node whose copy of the catalogue applied
//! the rename but not yet the record answered 115 «not at the version 1 the statement was planned with». The gate waits
//! for its own copy to apply the planned version (025 FR-019, FR-023, contracts/schema-catalog.md).

use std::cell::Cell;

use teseladb_columns::datatypes::{DataType, Field};
use teseladb_meta::catalog::{Catalog, CatalogCommand, Namespace};
use teseladb_sql::catalog::record_of;
use teseladb_sql::schema::{Source, SqlSchema};
use teseladb_sql::schema_gate::{SchemaAt, schema_at, wait_for_planned};

fn ns(coll: &str) -> Namespace {
    Namespace { db: "f013".into(), coll: coll.into() }
}

/// The catalogue changes of the repro up to the rename: `create`, then `renameCollection` c0 to c0r.
fn up_to_rename() -> Vec<CatalogCommand> {
    vec![
        CatalogCommand::Create {
            ns: ns("c0"),
            uuid: [1; 16],
            options: Vec::new(),
            if_absent: false,
        },
        CatalogCommand::Rename { from: ns("c0"), to: ns("c0r"), drop_target: false, uuid: [0; 16] },
    ]
}

/// The record the first statement on c0r proposes at version 0.
fn first_record(collection: u32) -> CatalogCommand {
    let schema = SqlSchema::new(vec![Field::new("num", DataType::Int64, true)], Source::Sampled);
    CatalogCommand::SetSqlSchema {
        collection,
        expected_version: 0,
        schema: Some(record_of(&schema).expect("record")),
    }
}

fn applied(commands: &[CatalogCommand]) -> Catalog {
    let mut catalog = Catalog::default();
    for (index, command) in commands.iter().enumerate() {
        catalog.apply(index as u64 + 1, command).expect("applied");
    }
    catalog
}

fn id_of(catalog: &Catalog, coll: &str) -> u32 {
    catalog.collections.get(&ns(coll)).expect("the renamed collection").id
}

#[test]
fn a_fragment_after_a_rename_waits_for_the_record_its_statement_was_planned_with() {
    // The coordinator applied the rename and the record the statement proposed: it planned with version 1.
    let mut log = up_to_rename();
    let id = id_of(&applied(&log), "c0r");
    log.push(first_record(id));
    let coordinator = applied(&log);
    let planned = coordinator.sql_schema(id).expect("the record").version;
    assert_eq!(planned, 1);
    // The fragment's node applied the rename, and applies the record while its fragment is being admitted.
    let node = std::cell::RefCell::new(applied(&log[..2]));
    assert!(node.borrow().collections.contains_key(&ns("c0r")));
    assert_eq!(
        schema_at(planned, node.borrow().sql_schema(id).map(|e| e.version)),
        SchemaAt::Behind
    );
    let pauses = Cell::new(0);
    let at = wait_for_planned(
        planned,
        || node.borrow().sql_schema(id).map(|e| e.version),
        || {
            pauses.set(pauses.get() + 1);
            node.borrow_mut().apply(3, &log[2]).expect("the record");
            true
        },
    );
    assert_eq!(at, SchemaAt::Planned);
    assert_eq!(pauses.get(), 1);
}

#[test]
fn a_node_that_never_applies_the_record_gives_up_when_its_time_is_out() {
    let mut log = up_to_rename();
    let id = id_of(&applied(&log), "c0r");
    log.push(first_record(id));
    let node = applied(&log[..2]);
    let pauses = Cell::new(0);
    let at = wait_for_planned(
        1,
        || node.sql_schema(id).map(|e| e.version),
        || {
            pauses.set(pauses.get() + 1);
            pauses.get() < 3
        },
    );
    assert_eq!(at, SchemaAt::Behind);
    assert_eq!(pauses.get(), 3);
}

#[test]
fn a_schema_changed_after_planning_is_not_waited_for() {
    let mut log = up_to_rename();
    let id = id_of(&applied(&log), "c0r");
    log.push(first_record(id));
    log.push(CatalogCommand::SetSqlSchema { collection: id, expected_version: 1, schema: None });
    let node = applied(&log);
    let at = wait_for_planned(1, || node.sql_schema(id).map(|e| e.version), || panic!("no wait"));
    // Taken away, the record stays at version 2 without a schema: newer than the planned one.
    assert_eq!(node.sql_schema(id).map(|e| e.version), Some(2));
    assert_eq!(at, SchemaAt::Changed);
}
