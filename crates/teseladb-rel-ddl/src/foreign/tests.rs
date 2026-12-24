use teseladb_names::rel;
use teseladb_rel_catalog::forms::PgProc;
use teseladb_rel_core::ids::pg_type::FDW_HANDLEROID;
use teseladb_rel_core::{CacheId, Oid, Session};
use teseladb_rel_nodes::DropBehavior;
use teseladb_rel_nodes::foreign_import::{SchemaImports, TableTruncates};

use crate::rows::{add, cached};
use crate::testing::{fails, kit, rows, run, script};

#[test]
fn the_commands_of_the_data_of_other_places_are_those_of_the_reference() {
    let expected = include_str!("../testing/data/foreign_data.out");
    script::check(&mut kit(), &expected.replace("VALIDATOR", rel::SERVER_OPTIONS_VALIDATOR));
}

/// A function that would give the routine of a wrapper.
fn handler(s: &mut Session, oid: u32, name: &str) {
    const LIKE: Oid = teseladb_rel_core::functions::F_PG_BACKEND_PID;
    let mut form: PgProc = cached(s, CacheId::Procoid, &[LIKE.into()], "function").unwrap();
    form.oid = Oid(oid);
    form.proname = name.to_owned();
    form.prosrc = name.to_owned();
    form.prorettype = FDW_HANDLEROID;
    add(s, &form).unwrap();
    teseladb_rel_catalog::increment(s).unwrap();
}

fn with_wrappers(s: &mut Session) {
    handler(s, 70_001, "reads_handler");
    handler(s, 70_002, "plain_handler");
    s.slot::<SchemaImports>().add("reads_handler", |_, stmt, server| {
        assert!(server.is_valid());
        let of = stmt.remote_schema.as_deref().unwrap();
        Ok(match of {
            "good" => vec![
                "create foreign table one (a int) server here".to_owned(),
                "create foreign table two (b text) server here; create foreign table three () server here"
                    .to_owned(),
            ],
            "unreadable" => vec!["create foreign tabl one ()".to_owned()],
            "missing" => vec!["create foreign table one (a nothing) server here".to_owned()],
            _ => vec!["select 1".to_owned()],
        })
    });
    let text = "create foreign data wrapper reads handler reads_handler;
        create foreign data wrapper plain handler plain_handler;
        create server here foreign data wrapper reads;
        create server there foreign data wrapper plain;
        create schema local";
    run(s, text).unwrap();
}

const TABLES: &str = "select relname, relkind from pg_class where relnamespace = 'local'::regnamespace \
                      order by relname";

#[test]
fn a_schema_is_imported_with_the_tables_that_are_asked_for() {
    let mut kit = kit();
    let s = &mut kit.session;
    with_wrappers(s);
    run(s, "import foreign schema good limit to (one, three) from server here into local").unwrap();
    assert_eq!(rows(s, TABLES).unwrap(), "one|f\nthree|f\n");
    run(s, "import foreign schema good except (one, three) from server here into local").unwrap();
    assert_eq!(rows(s, TABLES).unwrap(), "one|f\nthree|f\ntwo|f\n");
    let error = fails(s, "import foreign schema good from server here into local");
    assert_eq!(error, "relation \"one\" already exists");
}

#[test]
fn the_errors_of_an_import_say_the_command_that_failed() {
    let mut kit = kit();
    let s = &mut kit.session;
    with_wrappers(s);
    let error = fails(s, "import foreign schema good from server there into local");
    assert_eq!(error, "foreign-data wrapper \"plain\" does not support IMPORT FOREIGN SCHEMA");
    let mut import = |schema: &str| {
        let text = format!("import foreign schema {schema} from server here into local");
        run(s, &text).unwrap_err()
    };
    let error = import("unreadable");
    assert_eq!(error.message, "syntax error at or near \"tabl\"");
    assert_eq!((error.fields.position, error.fields.internal_position), (None, Some(16)));
    let query = error.fields.internal_query.as_deref();
    assert_eq!(query, Some("create foreign tabl one ()"));
    let error = import("missing");
    assert_eq!(error.message, "type \"nothing\" does not exist");
    assert_eq!(error.fields.internal_position, Some(29));
    assert_eq!(error.fields.context, ["importing foreign table \"one\""]);
    let error = import("other");
    let text = "foreign-data wrapper \"reads\" returned incorrect statement type SelectStmt";
    assert!(error.message.starts_with(text), "{}", error.message);
}

/// What is said of the functions of a wrapper is kept in its dependencies.
#[test]
fn a_wrapper_depends_on_its_functions() {
    let mut kit = kit();
    let s = &mut kit.session;
    with_wrappers(s);
    let on = "select count(*) from pg_depend where classid = 'pg_foreign_data_wrapper'::regclass \
              and refclassid = 'pg_proc'::regclass";
    assert_eq!(rows(s, on).unwrap(), "2\n");
    run(s, "alter foreign data wrapper plain no handler").unwrap();
    assert_eq!(rows(s, on).unwrap(), "1\n");
    let error = fails(s, "create foreign data wrapper x connection plain_handler");
    assert_eq!(error, "function plain_handler(oid, oid, internal) does not exist");
}

/// What a wrapper was asked to leave empty.
#[derive(Default)]
struct Emptied(Vec<String>);

#[test]
fn each_server_leaves_its_tables_empty_at_once() {
    let mut kit = kit();
    let s = &mut kit.session;
    with_wrappers(s);
    s.slot::<TableTruncates>().add("reads_handler", |s, tables, behavior, restarts| {
        let names: Vec<_> = tables.iter().map(|t| t.name.to_string()).collect();
        let cascades = behavior == DropBehavior::DropCascade;
        s.slot::<Emptied>().0.push(format!("{} {cascades} {restarts}", names.join(",")));
        Ok(())
    });
    let text = "create server other foreign data wrapper reads;
        create table base (a int);
        create foreign table f1 (a int) server here;
        create foreign table f2 (a int) server other;
        create foreign table f3 (a int) inherits (base) server here;
        create foreign table f4 (a int) server there";
    run(s, text).unwrap();
    run(s, "truncate f1, f2, base restart identity cascade").unwrap();
    run(s, "truncate only base, f2").unwrap();
    let asked = std::mem::take(&mut s.slot::<Emptied>().0);
    assert_eq!(asked, ["f1,f3 true true", "f2 true true", "f2 false false"]);
    assert_eq!(fails(s, "truncate f1, f4"), "cannot truncate foreign table \"f4\"");
    assert!(s.slot::<Emptied>().0.is_empty());
}
