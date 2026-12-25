use std::rc::Rc;

use teseladb_rel_core::ids::{pg_language, pg_proc, pg_type};
use teseladb_rel_core::security::SecurityContext;
use teseladb_rel_core::{CacheId, Datum, Oid, Session, SqlError};
use teseladb_rel_nodes::hooks::{Settings, StatementContext};
use teseladb_rel_nodes::pipeline::Collect;
use teseladb_rel_nodes::{CallStmt, Const, DefElem, DoStmt, FuncExpr, Param};

use super::*;
use crate::double::{Definition, PLPGSQL, running};

const SQL: Oid = pg_language::SQLLANGUAGE_ID;
const INPUT: u8 = pg_proc::PROARGMODE_IN;
const NOBODY: Oid = Oid(20_100);

fn run(s: &mut Session, stmt: Node, params: &Params, atomic: bool) -> SqlResult<Collect> {
    let plan = PlannedStmt { utility_stmt: Some(stmt), ..PlannedStmt::default() };
    let mut found = Collect::default();
    let command = Command { plan: &plan, text: "do $$x$$ as 'y'", params, atomic };
    process(s, &command, &mut found).map(|known| {
        assert!(known.is_some());
        found
    })
}

fn option(name: &str, value: &str) -> Node {
    let (defname, arg) = (Some(name.to_owned()), Some(Node::string(value)));
    Node::DefElem(Box::new(DefElem { defname, arg, location: 9, ..DefElem::default() }))
}

fn block(s: &mut Session, options: &[(&str, &str)]) -> SqlResult<()> {
    let args = options.iter().map(|(n, v)| option(n, v)).collect();
    run(s, Node::DoStmt(Box::new(DoStmt { args })), &Params::from([]), false).map(|_| ())
}

fn call(function: Oid, result: Oid, args: Vec<Node>) -> Node {
    let expr = FuncExpr { funcid: function, funcresulttype: result, args, ..FuncExpr::default() };
    let funcexpr = Some(Box::new(expr));
    Node::CallStmt(Box::new(CallStmt { funcexpr, ..CallStmt::default() }))
}

fn message<T: std::fmt::Debug>(result: SqlResult<T>) -> (String, String) {
    let SqlError { code, message, .. } = result.unwrap_err();
    (String::from_utf8_lossy(&code.0).into_owned(), message)
}

fn said(state: &str, text: &str) -> (String, String) {
    (state.to_owned(), text.to_owned())
}

/// Changes a column of a row of the catalogs.
fn set(s: &mut Session, cache: CacheId, catalog: Oid, oid: Oid, column: i16, value: Datum) {
    let row = s.need(cache, &[oid.into()]).unwrap().with(column, Some(value));
    s.catalog().update(s, catalog, row).unwrap();
}

fn set_function(s: &mut Session, oid: Oid, column: i16, value: Datum) {
    set(s, CacheId::Procoid, pg_proc::PROCEDURE_RELATION_ID, oid, column, value);
}

#[test]
fn a_block_says_what_is_wrong_in_its_options() {
    let mut kit = running().0;
    let s = &mut kit.session;
    let absent = |name| format!("language \"{name}\" does not exist");
    let inline = |name| format!("language \"{name}\" does not support inline code execution");
    let cases: [(&[(&str, &str)], _, _); 6] = [
        (&[], "42601", "no inline code specified".to_owned()),
        (&[("as", "x"), ("as", "y")], "42601", "conflicting or redundant options".to_owned()),
        (&[("as", "x"), ("language", "nn")], "42704", absent("nn")),
        (&[("as", "x"), ("language", "plperl")], "42704", absent("plperl")),
        (&[("as", "x"), ("language", "sql")], "0A000", inline("sql")),
        (&[("as", "x"), ("language", "c")], "0A000", inline("c")),
    ];
    for (options, state, text) in cases {
        s.user = Oid(10);
        assert_eq!(message(block(s, options)), said(state, &text));
    }
    let twice = block(s, &[("as", "x"), ("as", "y")]).unwrap_err();
    assert_eq!(twice.fields.position, Some(10));
    s.user = NOBODY;
    let denied = message(block(s, &[("as", "x"), ("language", "c")]));
    assert_eq!(denied, said("42501", "permission denied for language c"));
    // Anyone can use a trusted one.
    block(s, &[("as", "begin end")]).unwrap();
}

#[test]
fn a_call_gives_the_row_of_its_results() {
    let mut kit = running().0;
    let s = &mut kit.session;
    let arguments = [("a", pg_type::INT4OID, pg_proc::PROARGMODE_INOUT)];
    let kind = pg_proc::PROKIND_PROCEDURE;
    let (result, body) = (pg_type::RECORDOID, "begin a := a + 1; end");
    let definition = Definition { arguments: &arguments, kind, result, body, ..Default::default() };
    let oid = definition.create(s);
    let param = Param { paramid: 1, paramtype: pg_type::INT4OID, ..Param::default() };
    let param = Node::Param(Box::new(param));
    let stmt = call(oid, result, vec![param.clone()]);
    let params: Params = Rc::new([(pg_type::INT4OID, Some(6.into()))]);
    let found = run(s, stmt.clone(), &params, false).unwrap();
    assert_eq!(found.rows, [teseladb_rel_core::Row(vec![Some(7.into())])]);
    let Node::CallStmt(mut stmt) = stmt else { unreachable!() };
    stmt.outargs = vec![param];
    let desc = crate::call::result_desc(s, &stmt).unwrap().unwrap();
    assert_eq!((&*desc.attributes[0].name, desc.len()), ("a", 1));
    s.user = NOBODY;
    let acl = teseladb_rel_catalog::acl::Acl::default().to_datum().unwrap();
    set_function(s, oid, pg_proc::PROACL, acl);
    let denied = message(run(s, Node::CallStmt(stmt), &params, false));
    assert_eq!(denied, said("42501", "permission denied for procedure f"));
}

/// A procedure with its own variables, or that runs as its owner, cannot end the transaction.
#[test]
fn what_a_call_changes_keeps_the_transaction() {
    let mut kit = running().0;
    let s = &mut kit.session;
    let kind = pg_proc::PROKIND_PROCEDURE;
    let oid = Definition { kind, body: "begin commit; end", ..Default::default() }.create(s);
    let stmt = call(oid, pg_type::VOIDOID, Vec::new());
    let none = Params::from([]);
    run(s, stmt.clone(), &none, false).unwrap();
    let refused = said("2D000", "invalid transaction termination");
    assert_eq!(message(run(s, stmt.clone(), &none, true)), refused);
    set_function(s, oid, pg_proc::PROSECDEF, true.into());
    assert_eq!(message(run(s, stmt, &none, false)), refused);
    assert!(s.slot::<StatementContext>().nonatomic);
}

#[test]
fn a_function_runs_as_its_owner_and_with_its_variables() {
    let mut kit = running().0;
    let s = &mut kit.session;
    fn log(s: &mut Session, line: String) {
        s.slot::<Vec<String>>().push(line);
    }
    *s.slot::<Settings>() = Settings {
        enter: |s, _| {
            let limits = *s.slot::<SecurityContext>();
            let line = format!("enter {} {}", s.user, limits.local_user);
            log(s, line);
            Ok(3)
        },
        leave: |s, level| {
            log(s, format!("leave {level}"));
            Ok(())
        },
        ..Settings::default()
    };
    // An alias of a function written in Rust goes through the same way.
    let internal = pg_language::INTERNALLANGUAGE_ID;
    let of = |language, body| Definition {
        result: pg_type::TEXTOID,
        arguments: &[("a", pg_type::TEXTOID, INPUT)],
        language,
        body,
        ..Default::default()
    };
    for (language, body) in
        [(internal, "quote_ident"), (SQL, "select a"), (PLPGSQL, "begin return a; end")]
    {
        let oid = of(language, body).create(s);
        set_function(s, oid, pg_proc::PROSECDEF, true.into());
        set_function(s, oid, pg_proc::PROOWNER, NOBODY.into());
        set_function(s, oid, pg_proc::PROCONFIG, "{}".into());
        assert_eq!(s.call(oid, Oid::INVALID, &[Some("x".into())]).unwrap(), Some("x".into()));
        assert_eq!(std::mem::take(s.slot::<Vec<String>>()), ["enter 20100 true", "leave 3"]);
        assert_eq!((s.user, *s.slot::<SecurityContext>()), (Oid(10), SecurityContext::default()));
        // What fails leaves the user as it was.
        set_function(s, oid, pg_proc::PROSRC, "nosuch".into());
        s.call(oid, Oid::INVALID, &[Some("x".into())]).unwrap_err();
        assert_eq!(std::mem::take(s.slot::<Vec<String>>()), ["enter 20100 true"]);
        assert_eq!(s.user, Oid(10));
    }
}

#[test]
fn each_language_checks_its_functions() {
    let mut kit = running().0;
    let s = &mut kit.session;
    let (internal, c) = (pg_language::INTERNALLANGUAGE_ID, pg_language::CLANGUAGE_ID);
    let mut check = |language: Oid, body: &str, library: Option<&str>, by: Option<Oid>| {
        let oid = Definition { language, body, ..Default::default() }.create(s);
        if let Some(library) = library {
            set_function(s, oid, pg_proc::PROBIN, library.into());
        }
        let row = s.need(CacheId::Langoid, &[by.unwrap_or(language).into()]).unwrap();
        let validator = row.oid(pg_language::LANVALIDATOR).unwrap();
        s.call(validator, Oid::INVALID, &[Some(oid.into())])
    };
    let library = Some("$libdir/plpgsql");
    for (language, body, library) in [
        (internal, "quote_ident", None),
        (c, "plpgsql_validator", library),
        (SQL, "select 1", None),
        (PLPGSQL, "begin end", None),
    ] {
        assert_eq!(check(language, body, library, None).unwrap(), None);
    }
    let wrong = check(internal, "nofn", None, None);
    assert_eq!(message(wrong), said("42883", "there is no built-in function named \"nofn\""));
    let wrong = check(c, "x", Some("nolib"), None);
    let text = "could not access file \"nolib\": No such file or directory";
    assert_eq!(message(wrong), said("58P01", text));
    for (file, shown) in
        [("$libdir/x", "x"), ("$libdir/a/x", "$libdir/a/x"), ("$libdir/", ""), ("$other", "$other")]
    {
        let wrong = check(c, "x", Some(file), None);
        let text = format!("could not access file \"{shown}\": No such file or directory");
        assert_eq!(message(wrong), said("58P01", &text));
    }
    let wrong = check(c, "x", Some("$other/x"), None);
    assert_eq!(message(wrong), said("42602", "invalid macro name in path: $other/x"));
    let wrong = check(c, "x", library, None);
    let text = "could not find function \"x\" in file \"$libdir/plpgsql\"";
    assert_eq!(message(wrong), said("42883", text));
    let wrong = message(check(internal, "quote_ident", None, Some(SQL)));
    let text = "language validation function 2248 called for language 12 instead of 2246";
    assert_eq!(wrong, said("42501", text));
    let wrong = s.call(Oid(2246), Oid::INVALID, &[Some(Oid(1).into())]);
    assert_eq!(message(wrong), said("42883", "function with OID 1 does not exist"));
}

#[test]
fn a_command_of_another_crate_is_left() {
    let mut kit = running().0;
    let value = Some(Node::Const(Box::<Const>::default()));
    let plan = PlannedStmt { utility_stmt: value, ..PlannedStmt::default() };
    let params = Params::from([]);
    let command = Command { plan: &plan, text: "", params: &params, atomic: true };
    assert_eq!(
        process(&mut kit.session, &command, &mut Collect::default()).map(|r| r.is_some()),
        Ok(false)
    );
}
