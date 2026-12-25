use teseladb_rel_catalog::events::CommandWatch;
use teseladb_rel_catalog::forms::PgClass;
use teseladb_rel_catalog::lsyscache::get_relname_relid;
use teseladb_rel_core::ids::pg_authid;

use super::*;
use crate::rows::add;
use crate::testing::{fails, kit, run, told};

fn oid(s: &mut Session, name: &str) -> Oid {
    get_namespace_oid(s, name, true).unwrap()
}

/// A role that is nothing special.
fn role(s: &mut Session, name: &str) -> Oid {
    use teseladb_rel_catalog::forms::PgAuthid;
    let oid = s.catalog().new_oid(s, pg_authid::AUTH_ID_RELATION_ID).unwrap();
    add(s, &PgAuthid { oid, rolname: name.to_owned(), ..PgAuthid::default() }).unwrap();
    increment(s).unwrap();
    oid
}

thread_local! {
    static HEARD: std::cell::RefCell<Vec<(Oid, bool)>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[test]
fn whoever_watches_hears_of_a_schema_before_what_is_in_it() {
    let mut kit = kit();
    let s = &mut kit.session;
    s.slot::<Definitions>().schema_elements = |_, elements, _, _| Ok(elements.to_vec());
    s.slot::<CommandWatch>().collect = Some(|_, object, _, command| {
        HEARD.with_borrow_mut(|heard| {
            heard.push((object.catalog, matches!(command, Node::CreateSchemaStmt(_))))
        });
        Ok(())
    });
    run(s, "CREATE SCHEMA one CREATE SEQUENCE q").unwrap();
    let heard = [(PgNamespace::CATALOG, true), (PgClass::CATALOG, false)];
    assert_eq!(HEARD.take(), heard);
}

#[test]
fn a_schema_holds_what_its_command_makes() {
    let mut kit = kit();
    let s = &mut kit.session;
    s.slot::<Definitions>().schema_elements = |_, elements, _, _| Ok(elements.to_vec());
    run(s, "CREATE SCHEMA one CREATE SEQUENCE q CREATE SEQUENCE r").unwrap();
    let one = oid(s, "one");
    assert!(get_relname_relid(s, "q", one).unwrap().is_valid());
    assert!(get_relname_relid(s, "r", one).unwrap().is_valid());
    // The path of the session is what it was.
    assert_eq!(s.guc.get("search_path"), Some("\"$user\", public"));
    s.guc.set("search_path", "public");
    run(s, "CREATE SCHEMA two CREATE SEQUENCE q").unwrap();
    assert_eq!(s.guc.get("search_path"), Some("public"));
    assert_eq!(
        fails(s, "DROP SCHEMA one"),
        "cannot drop schema one because other objects depend on it\nDETAIL: sequence one.q depends on schema one\nsequence one.r depends on schema one\nHINT: Use DROP ... CASCADE to drop the dependent objects too."
    );
    run(s, "DROP SCHEMA one CASCADE").unwrap();
    assert!(!oid(s, "one").is_valid());
    assert!(!get_relname_relid(s, "q", one).unwrap().is_valid());
}

#[test]
fn the_names_of_schemas_are_unique_and_not_of_the_system() {
    let mut kit = kit();
    let s = &mut kit.session;
    run(s, "CREATE SCHEMA a; CREATE SCHEMA b; CREATE SCHEMA IF NOT EXISTS a").unwrap();
    assert_eq!(fails(s, "CREATE SCHEMA a"), "schema \"a\" already exists");
    let reserved = "unacceptable schema name \"pg_asdf\"\nDETAIL: The prefix \"pg_\" is reserved for system schemas.";
    assert_eq!(fails(s, "CREATE SCHEMA pg_asdf"), reserved);
    let text = |e: SqlError| e.message.clone();
    assert_eq!(text(rename_schema(s, "a", "b").unwrap_err()), "schema \"b\" already exists");
    assert_eq!(text(rename_schema(s, "z", "y").unwrap_err()), "schema \"z\" does not exist");
    assert_eq!(
        text(rename_schema(s, "a", "pg_asdf").unwrap_err()),
        "unacceptable schema name \"pg_asdf\""
    );
    let a = oid(s, "a");
    rename_schema(s, "a", "c").unwrap();
    increment(s).unwrap();
    assert_eq!(oid(s, "c"), a);
    assert_eq!(told(&kit), ["schema \"a\" already exists, skipping"]);
}

#[test]
fn only_who_can_create_in_the_database_makes_schemas() {
    let mut kit = kit();
    let s = &mut kit.session;
    let mut last = role(s, "plain");
    run(s, "CREATE SCHEMA a; CREATE SCHEMA AUTHORIZATION plain").unwrap();
    let own = oid(s, "plain");
    assert_eq!(row(s, own).unwrap().nspowner, last);
    std::mem::swap(&mut s.user, &mut last);
    let name = get_database_name(s, s.database).unwrap().unwrap();
    let denied = format!("permission denied for database {name}");
    assert_eq!(fails(s, "CREATE SCHEMA x"), denied);
    assert_eq!(rename_schema(s, "a", "x").unwrap_err().message, "must be owner of schema a");
    assert_eq!(rename_schema(s, "plain", "x").unwrap_err().message, denied);
    assert_eq!(fails(s, "DROP SCHEMA a"), "must be owner of schema a");
    run(s, "DROP SCHEMA plain").unwrap();
}

#[test]
fn a_new_owner_takes_the_privileges_of_the_old_one() {
    let mut kit = kit();
    let s = &mut kit.session;
    let plain = role(s, "plain");
    run(s, "CREATE SCHEMA a").unwrap();
    let a = oid(s, "a");
    let (user, kind) = (s.user, ObjectType::ObjectSchema);
    let nspacl = Some(teseladb_rel_catalog::acl::acl_default(kind, user).unwrap());
    let form = row(s, a).unwrap();
    let nspacl = nspacl.map(|l| l.to_datum().unwrap());
    save(s, &PgNamespace { nspacl, ..form }).unwrap();
    increment(s).unwrap();
    change_schema_owner(s, a, plain).unwrap();
    increment(s).unwrap();
    let form = row(s, a).unwrap();
    assert_eq!(form.nspowner, plain);
    let list = Acl::from_datum(&form.nspacl.unwrap()).unwrap();
    assert_eq!(list, teseladb_rel_catalog::acl::acl_default(kind, plain).unwrap());
}
