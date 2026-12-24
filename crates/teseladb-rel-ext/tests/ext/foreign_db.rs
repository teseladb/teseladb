//! The wrapper for other servers of the same kind.

use teseladb_names::rel::foreign_db as names;
use teseladb_rel_core::ids::{
    pg_attribute, pg_depend, pg_extension, pg_foreign_data_wrapper, pg_foreign_server,
    pg_foreign_table, pg_proc, pg_type, pg_user_mapping,
};
use teseladb_rel_core::{Datum, Oid, Row, SqlError};
use teseladb_rel_ext::foreign_db::EXTENSION;
use teseladb_rel_ext::foreign_db::options::of_connection;
use teseladb_rel_ext::foreign_db::shippable::Shippable;

use super::common::Library;

const OPTIONS: &str = include_str!("vectors/foreign_db_options.tsv");
const CUBE: Oid = Oid(50_000);

fn library() -> Library {
    let mut library = Library::new(&EXTENSION);
    let name = Datum::text("cube");
    let mut row = Row(vec![None; pg_extension::NATTS_PG_EXTENSION as usize]);
    row = row.with(pg_extension::OID, Some(CUBE.into())).with(pg_extension::EXTNAME, Some(name));
    let s = &mut library.kit.session;
    *s.slot() = teseladb_rel_session::guc::WRITTEN;
    s.catalog().insert(s, pg_extension::EXTENSION_RELATION_ID, row).unwrap();
    library
}

fn check(library: &mut Library, catalog: Oid, options: &str) -> Result<(), SqlError> {
    let options = library.read(pg_type::TEXTARRAYOID, options);
    let result = library.call(names::VALIDATOR, &[Some(options), Some(catalog.into())], &[]);
    result.map(|value| assert_eq!(value, None))
}

#[test]
fn the_options_are_checked_as_in_the_reference() {
    let mut library = library();
    assert_eq!(OPTIONS.lines().count(), 80);
    for line in OPTIONS.lines() {
        let [of, options, code, message, hint] = line.split('\t').collect::<Vec<_>>()[..] else {
            panic!("{line}")
        };
        let catalog = match of {
            "w" => pg_foreign_data_wrapper::FOREIGN_DATA_WRAPPER_RELATION_ID,
            "s" => pg_foreign_server::FOREIGN_SERVER_RELATION_ID,
            "u" => pg_user_mapping::USER_MAPPING_RELATION_ID,
            "t" => pg_foreign_table::FOREIGN_TABLE_RELATION_ID,
            _ => pg_attribute::ATTRIBUTE_RELATION_ID,
        };
        let (made, text, advice) = match check(&mut library, catalog, options) {
            Ok(()) => ("00000".to_owned(), String::new(), String::new()),
            Err(e) => (e.code.as_str().to_owned(), e.message, e.fields.hint.unwrap_or_default()),
        };
        assert_eq!((&*made, &*text, &*advice), (code, message, hint), "{options}");
    }
}

#[test]
fn an_extension_that_is_not_there_gives_a_warning() {
    let mut library = library();
    let server = pg_foreign_server::FOREIGN_SERVER_RELATION_ID;
    check(&mut library, server, "{\"extensions=cube, nothing\"}").unwrap();
    let notices = library.kit.notices.borrow();
    let texts: Vec<_> = notices.iter().map(|n| n.message.as_str()).collect();
    assert_eq!(texts, ["extension \"nothing\" is not installed"]);
}

#[test]
fn some_options_are_only_for_a_superuser() {
    let mut library = library();
    library.kit.session.user = Oid(60_000);
    let (user, server) =
        (pg_user_mapping::USER_MAPPING_RELATION_ID, pg_foreign_server::FOREIGN_SERVER_RELATION_ID);
    for (options, message, hint) in [
        (
            "{password_required=false}",
            "password_required=false is superuser-only",
            "User mappings with the password_required option set to false may only be created or modified by the superuser.",
        ),
        (
            "{sslkey=x}",
            "sslcert and sslkey are superuser-only",
            "User mappings with the sslcert or sslkey options set may only be created or modified by the superuser.",
        ),
    ] {
        let error = check(&mut library, user, options).unwrap_err();
        assert_eq!((error.code.as_str(), &*error.message), ("42501", message));
        assert_eq!(error.fields.hint.as_deref(), Some(hint));
    }
    check(&mut library, user, "{password_required=true}").unwrap();
    check(&mut library, server, "{sslkey=x}").unwrap();
}

#[test]
fn a_connection_takes_only_its_own_options() {
    let of = |name: &str| (name.to_owned(), "x".to_owned());
    let given = ["host", "fetch_size", "user", "sslcert", "client_encoding", "gssdelegation"];
    let kept = of_connection(&given.map(of));
    assert_eq!(kept, ["host", "user", "sslcert", "gssdelegation"].map(of));
}

#[test]
fn what_an_extension_has_is_there_when_the_server_says_so() {
    let mut library = library();
    let s = &mut library.kit.session;
    let (functions, own, other) = (pg_proc::PROCEDURE_RELATION_ID, Oid(50_001), Oid(50_002));
    let member = Row(vec![None; pg_depend::NATTS_PG_DEPEND as usize])
        .with(pg_depend::CLASSID, Some(functions.into()))
        .with(pg_depend::OBJID, Some(own.into()))
        .with(pg_depend::OBJSUBID, Some(0.into()))
        .with(pg_depend::REFCLASSID, Some(pg_extension::EXTENSION_RELATION_ID.into()))
        .with(pg_depend::REFOBJID, Some(CUBE.into()))
        .with(pg_depend::REFOBJSUBID, Some(0.into()))
        .with(pg_depend::DEPTYPE, Some(Datum::Char(b'e')));
    s.catalog().insert(s, pg_depend::DEPEND_RELATION_ID, member).unwrap();
    let without = Shippable { server: Oid(1), extensions: Vec::new() };
    let with = Shippable { server: Oid(2), extensions: vec![CUBE] };
    let built_in = Oid(65);
    for (server, object, has) in [
        (&without, built_in, true),
        (&without, own, false),
        (&with, built_in, true),
        (&with, own, true),
        (&with, other, false),
        // The second time it is known.
        (&with, own, true),
    ] {
        assert_eq!(server.has(s, functions, object).unwrap(), has, "{object}");
    }
}
