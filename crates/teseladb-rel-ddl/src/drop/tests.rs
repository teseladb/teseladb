use teseladb_rel_catalog::forms::PgClass;
use teseladb_rel_catalog::known::PG_PUBLIC_NAMESPACE;
use teseladb_rel_core::Oid;
use teseladb_rel_core::ids::pg_type::INT4OID;
use teseladb_rel_core::table_use::TablesInUse;

use super::*;
use crate::rows::class;
use crate::table::{NewRelation, create_relation, not_a_system_catalog};
use crate::testing::{column, fails, kit, run, told};

fn relation(s: &mut Session, name: &str, kind: u8) -> Oid {
    let new = NewRelation {
        columns: vec![column(s, "x", INT4OID)],
        ..NewRelation::new(name, PG_PUBLIC_NAMESPACE, s.user, kind)
    };
    create_relation(s, new).unwrap()
}

#[test]
fn what_is_not_there_is_an_error_or_a_notice() {
    let mut kit = kit();
    relation(&mut kit.session, "test_exists", b'r');
    for (what, error, notice) in [
        ("TABLE t", "table \"t\" does not exist", ""),
        ("VIEW v", "view \"v\" does not exist", ""),
        ("MATERIALIZED VIEW v", "materialized view \"v\" does not exist", ""),
        ("INDEX i", "index \"i\" does not exist", ""),
        ("FOREIGN TABLE f", "foreign table \"f\" does not exist", ""),
        ("SCHEMA s", "schema \"s\" does not exist", ""),
        ("TABLE no.t", "schema \"no\" does not exist", ""),
        ("TYPE t", "type \"t\" does not exist", ""),
        ("DOMAIN d", "type \"d\" does not exist", ""),
        ("COLLATION c", "collation \"c\" for encoding \"UTF8\" does not exist", "collation \"c\""),
        ("CONVERSION c", "conversion \"c\" does not exist", ""),
        ("TEXT SEARCH PARSER p", "text search parser \"p\" does not exist", ""),
        ("TEXT SEARCH DICTIONARY d", "text search dictionary \"d\" does not exist", ""),
        ("TEXT SEARCH TEMPLATE t", "text search template \"t\" does not exist", ""),
        ("TEXT SEARCH CONFIGURATION c", "text search configuration \"c\" does not exist", ""),
        ("EXTENSION e", "extension \"e\" does not exist", ""),
        ("LANGUAGE l", "language \"l\" does not exist", ""),
        ("CAST (text AS text)", "cast from type text to type text does not exist", ""),
        (
            "TRIGGER g ON test_exists",
            "trigger \"g\" for table \"test_exists\" does not exist",
            "trigger \"g\" for relation \"test_exists\"",
        ),
        ("TRIGGER g ON no_table", "relation \"no_table\" does not exist", ""),
        ("TRIGGER g ON no.t", "schema \"no\" does not exist", ""),
        ("RULE r ON test_exists", "rule \"r\" for relation \"test_exists\" does not exist", ""),
        ("FOREIGN DATA WRAPPER f", "foreign-data wrapper \"f\" does not exist", ""),
        ("SERVER s", "server \"s\" does not exist", ""),
        ("PUBLICATION p", "publication \"p\" does not exist", ""),
        ("ACCESS METHOD m", "access method \"m\" does not exist", ""),
        ("EVENT TRIGGER e", "event trigger \"e\" does not exist", ""),
    ] {
        let s = &mut kit.session;
        assert_eq!(fails(s, &format!("DROP {what}")), error, "{what}");
        let (kind, name) = what.rsplit_once(" ON ").map_or_else(
            || what.rsplit_once(' ').unwrap(),
            |(left, _)| left.rsplit_once(' ').unwrap(),
        );
        let text = if what.starts_with("CAST") {
            "DROP CAST IF EXISTS (text AS text)".to_owned()
        } else {
            let rest = &what[kind.len() + 1..];
            assert!(rest.starts_with(name));
            format!("DROP {kind} IF EXISTS {rest}")
        };
        run(s, &text).unwrap();
        let notice = if notice.is_empty() {
            format!("{error}, skipping")
        } else {
            format!("{notice} does not exist, skipping")
        };
        assert_eq!(told(&kit), [notice], "{text}");
    }
    let s = &mut kit.session;
    run(s, "DROP OPERATOR CLASS IF EXISTS c USING btree").unwrap();
    assert_eq!(
        told(&kit),
        ["operator class \"c\" does not exist for access method \"btree\", skipping"]
    );
}

#[test]
fn the_command_has_to_be_for_the_kind_of_the_relation() {
    let mut kit = kit();
    let s = &mut kit.session;
    relation(s, "t", b'r');
    relation(s, "v", b'v');
    assert_eq!(
        fails(s, "DROP VIEW t"),
        "\"t\" is not a view\nHINT: Use DROP TABLE to remove a table."
    );
    assert_eq!(
        fails(s, "DROP TABLE v"),
        "\"v\" is not a table\nHINT: Use DROP VIEW to remove a view."
    );
    assert_eq!(
        fails(s, "DROP INDEX v"),
        "\"v\" is not an index\nHINT: Use DROP VIEW to remove a view."
    );
    assert_eq!(
        fails(s, "DROP TABLE pg_class"),
        "permission denied: \"pg_class\" is a system catalog"
    );
}

#[test]
fn what_is_of_the_system_changes_only_when_the_session_says_so() {
    let mut kit = kit();
    let s = &mut kit.session;
    let refused = "unacceptable schema name \"pg_own\"\nDETAIL: The prefix \"pg_\" is reserved for system schemas.";
    assert_eq!(fails(s, "CREATE SCHEMA pg_own"), refused);
    let rename = "ALTER TABLE pg_class RENAME COLUMN relname TO other";
    assert_eq!(fails(s, rename), "permission denied: \"pg_class\" is a system catalog");
    s.guc.set("allow_system_table_mods", "on");
    run(s, "CREATE SCHEMA pg_own").unwrap();
    run(s, "ALTER SCHEMA pg_own RENAME TO pg_other").unwrap();
    run(s, "DROP SCHEMA pg_other").unwrap();
    // The check is what lets it by: the row is there to be changed.
    let class = class(s, PgClass::CATALOG).unwrap();
    not_a_system_catalog(s, &class, "pg_class").unwrap();
}

#[test]
fn a_table_a_query_reads_cannot_go() {
    let mut kit = kit();
    let s = &mut kit.session;
    let t = relation(s, "t", b'r');
    s.slot::<TablesInUse>().open(t);
    assert_eq!(
        fails(s, "DROP TABLE t"),
        "cannot DROP TABLE \"t\" because it is being used by active queries in this session"
    );
    s.slot::<TablesInUse>().close(t);
    run(s, "DROP TABLE t").unwrap();
}

#[test]
fn an_index_dropped_while_others_write_goes_alone() {
    let mut kit = kit();
    let s = &mut kit.session;
    *s.slot::<OutsideBlocks>() =
        OutsideBlocks(|_, top, _| if top { Ok(()) } else { Err(SqlError::internal("inside")) });
    assert_eq!(
        fails(s, "DROP INDEX CONCURRENTLY a, b"),
        "DROP INDEX CONCURRENTLY does not support dropping multiple objects"
    );
    assert_eq!(
        fails(s, "DROP INDEX CONCURRENTLY a CASCADE"),
        "DROP INDEX CONCURRENTLY does not support CASCADE"
    );
}

#[test]
fn an_aggregate_is_not_dropped_as_a_function() {
    let mut kit = kit();
    let s = &mut kit.session;
    use teseladb_rel_nodes::definitions::Definitions;
    // `max(integer)`, which the search of functions gives.
    s.slot::<Definitions>().find_function = |_, _, _, _| Ok(Oid(2116));
    assert_eq!(
        fails(s, "DROP FUNCTION max(int4)"),
        "\"max\" is an aggregate function\nHINT: Use DROP AGGREGATE to drop aggregate functions."
    );
}
