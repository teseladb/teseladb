use teseladb_rel_core::ids::{pg_authid, pg_collation, pg_operator, pg_proc};
use teseladb_rel_core::{Datum, Oid, Session};

use crate::testing::{fails, kit, run, script};

/// Adds a row of a catalog like another, with a number of the user and some columns changed.
fn copy(s: &mut Session, catalog: Oid, of: u32, number: u32, changes: &[(i16, Datum)]) {
    let service = s.catalog();
    let filter = [(1, Oid(of).into())];
    let mut row = (*service.scan(s, catalog, &filter).unwrap()[0]).clone();
    row.0[0] = Some(Oid(number).into());
    for (column, value) in changes {
        row.0[*column as usize - 1] = Some(value.clone());
    }
    service.insert(s, catalog, row).unwrap();
}

#[test]
fn publications_are_made_and_changed_as_in_the_reference() {
    script::check(&mut kit(), include_str!("../testing/data/publication.out"));
}

#[test]
fn the_filters_are_those_of_the_reference() {
    script::check(&mut kit(), include_str!("../testing/data/publication_filter.out"));
}

#[test]
fn what_is_published_has_to_tell_the_rows_apart() {
    script::check(&mut kit(), include_str!("../testing/data/publication_identity.out"));
}

#[test]
fn the_lists_of_columns_are_those_of_the_reference() {
    script::check(&mut kit(), include_str!("../testing/data/publication_columns.out"));
}

#[test]
fn the_objects_of_a_publication_are_those_of_the_reference() {
    script::check(&mut kit(), include_str!("../testing/data/publication_objects.out"));
}

/// The scripts run in one transaction, where the reference keeps what it knew of a table made in it.
#[test]
fn a_publication_of_all_the_tables_reaches_those_that_were_there() {
    let missing = "ERROR:  cannot update table \"t\" because it does not have a replica identity and \
                   publishes updates\nHINT:  To enable updating the table, set REPLICA IDENTITY using \
                   ALTER TABLE.\n";
    let text = format!(
        "> create table t (a int);\n> \\upd t\n> create publication p for all tables;\n> \\upd t\n\
         {missing}> drop publication p;\n> \\upd t\n"
    );
    script::check(&mut kit(), &text);
}

const NOT_SIMPLE: &str = "invalid publication WHERE expression\nDETAIL: ";

#[test]
fn a_filter_has_nothing_of_the_user() {
    let mut kit = kit();
    let s = &mut kit.session;
    // `integer < integer`, `abs(integer)` and the collation "C" with other names.
    let named = |column, name: &str| [(column, name.into())];
    copy(s, pg_operator::OPERATOR_RELATION_ID, 97, 90_001, &named(pg_operator::OPRNAME, "=#>"));
    copy(s, pg_proc::PROCEDURE_RELATION_ID, 1397, 90_002, &named(pg_proc::PRONAME, "mine"));
    let own = named(pg_collation::COLLNAME, "own");
    copy(s, pg_collation::COLLATION_RELATION_ID, 950, 90_003, &own);
    teseladb_rel_catalog::increment(s).unwrap();
    run(s, "create table t (a int, b text)").unwrap();
    let cases = [
        ("a =#> 27", "User-defined operators are not allowed."),
        ("a >= mine(1)", "User-defined or built-in mutable functions are not allowed."),
        ("a < random()", "User-defined or built-in mutable functions are not allowed."),
        ("b < '2' collate own", "User-defined collations are not allowed."),
    ];
    for (n, (filter, why)) in cases.into_iter().enumerate() {
        let said = fails(s, &format!("create publication p{n} for table t where ({filter})"));
        assert_eq!(said, format!("{NOT_SIMPLE}{why}"), "{filter}");
    }
}

#[test]
fn who_is_not_a_superuser_publishes_only_what_he_owns() {
    let mut kit = kit();
    let s = &mut kit.session;
    let superuser = s.user;
    let plain = [(pg_authid::ROLNAME, "plain".into()), (pg_authid::ROLSUPER, false.into())];
    copy(s, pg_authid::AUTH_ID_RELATION_ID, superuser.0, 90_004, &plain);
    teseladb_rel_catalog::increment(s).unwrap();
    run(s, "create table t (a int); create publication other; create publication schemas for tables in schema public")
        .unwrap();
    s.user = Oid(90_004);
    assert!(fails(s, "create publication p").starts_with("permission denied for database "));
    s.user = superuser;
    run(s, "create publication p; alter publication p owner to plain").unwrap();
    run(s, "create publication everything for all tables").unwrap();
    s.user = Oid(90_004);
    for (text, said) in [
        ("alter publication p add table t", "must be owner of table t"),
        (
            "alter publication p add tables in schema public",
            "must be superuser to add or set schemas",
        ),
        ("alter publication p set all tables", "must be superuser to set ALL TABLES"),
        ("alter publication p set all sequences", "must be superuser to set ALL SEQUENCES"),
        ("alter publication other set (publish = '')", "must be owner of publication other"),
        ("alter publication other rename to more", "must be owner of publication other"),
        ("alter publication other owner to plain", "must be owner of publication other"),
        ("alter publication nope owner to plain", "publication \"nope\" does not exist"),
        ("alter publication nope add table t", "publication \"nope\" does not exist"),
    ] {
        assert_eq!(fails(s, text), said, "{text}");
    }
    run(s, "drop publication p").unwrap();
}

#[test]
fn without_a_schema_to_make_things_in_there_is_no_current_one() {
    let mut kit = kit();
    kit.session.guc.set("search_path", "");
    let said = fails(&mut kit.session, "create publication p for tables in schema current_schema");
    assert_eq!(said, "no schema has been selected for CURRENT_SCHEMA");
}
