use teseladb_rel_core::ids::{pg_proc, pg_type};
use teseladb_rel_core::{Oid, SqlResult};
use teseladb_rel_nodes::hooks::StatementContext;
use teseladb_rel_testkit::Kit;

use crate::double::{Definition, kit};
use crate::plpgsql::ast::{Function, Slot, Stmt, StmtKind};
use crate::plpgsql::compile::{CallShape, compile};

/// The bodies and what the reference answers when a function is created with each one: `ok`, or the code, the place in the
/// body, the message, the hint and the context.
const VECTORS: &str = include_str!("errors.txt");

fn create(kit: &mut Kit, returns: &str, body: &str) -> SqlResult<Function> {
    use pg_proc::{PROARGMODE_IN, PROARGMODE_OUT, PROKIND_FUNCTION, PROKIND_PROCEDURE};
    let int = pg_type::INT4OID;
    let definition = Definition {
        arguments: if returns == "out" {
            &[("i", pg_type::INT4OID, PROARGMODE_IN), ("o", pg_type::INT4OID, PROARGMODE_OUT)]
        } else {
            &[]
        },
        result: if matches!(returns, "void" | "procedure") { pg_type::VOIDOID } else { int },
        set: returns.starts_with("setof"),
        kind: if returns == "procedure" { PROKIND_PROCEDURE } else { PROKIND_FUNCTION },
        body,
        ..Definition::default()
    };
    let s = &mut kit.session;
    s.slot::<StatementContext>().text = Some(format!("$f${body}$f$").into());
    let oid = definition.create(s);
    let shape = CallShape { function: oid, ..CallShape::default() };
    compile(s, &definition.row(oid), &shape, true)
}

#[test]
fn the_errors_are_those_of_the_reference() {
    let mut kit = kit();
    let mut wrong = Vec::new();
    let mut count = 0;
    for case in VECTORS.split("-- ").skip(1) {
        let (returns, rest) = case.split_once('\n').unwrap();
        let (body, expected) = rest.rsplit_once("\n=> ").unwrap();
        let got = match create(&mut kit, returns, body) {
            Ok(_) => "ok".to_owned(),
            Err(e) => {
                let f = &e.fields;
                let place = f.position.map_or(0, |p| p - "$f$".len() as u32);
                let (hint, context) = (f.hint.as_deref().unwrap_or(""), f.context.join("\\n"));
                format!("{}\t{place}\t{}\t{hint}\t{context}", e.code.as_str(), e.message)
            }
        };
        count += 1;
        if got != expected.trim_end_matches('\n') {
            wrong.push(format!("{body}\n  expected {expected}  got      {got}\n"));
        }
    }
    assert_eq!(count, VECTORS.matches("\n=> ").count());
    assert!(wrong.is_empty(), "{} differ:\n{}", wrong.len(), wrong.join("\n"));
}

#[test]
fn the_types_that_cannot_be_used() {
    let mut kit = kit();
    let mut message = |arguments: &[(&str, Oid, u8)], result| {
        let definition =
            Definition { arguments, result, body: "begin end", ..Definition::default() };
        let oid = definition.create(&mut kit.session);
        let shape = CallShape { function: oid, ..CallShape::default() };
        compile(&mut kit.session, &definition.row(oid), &shape, true).unwrap_err().message
    };
    let accept = message(&[("x", pg_type::CSTRINGOID, b'i')], pg_type::VOIDOID);
    assert_eq!(accept, "PL/pgSQL functions cannot accept type cstring");
    let give = message(&[], pg_type::CSTRINGOID);
    assert_eq!(give, "PL/pgSQL functions cannot return type cstring");
    let trigger = message(&[], pg_type::TRIGGEROID);
    assert_eq!(trigger, "trigger functions can only be called as triggers");
    let twice = message(&[("x", pg_type::INT4OID, b'i'), ("x", pg_type::INT4OID, b'i')], Oid(23));
    assert_eq!(twice, "parameter name \"x\" used more than once");
}

fn body(function: &Function) -> &[Stmt] {
    &function.action.body
}

#[test]
fn the_tree_of_the_statements() {
    let mut kit = kit();
    let text = "declare c cursor (a int, b int) for select a; x int; begin\n\
        open c(b => 77, a := 42);\n  select 1 into strict x from t;\n perform f(x); end";
    let f = create(&mut kit, "void", text).unwrap();
    let [open, sql, perform, end] = body(&f) else { panic!("{:?}", f.action) };
    assert_eq!((open.line, sql.line, perform.line, end.line), (2, 3, 4, 0));
    let StmtKind::Open { source, .. } = &open.kind else { panic!("{open:?}") };
    assert!(format!("{source:?}").contains("42 AS a, 77 AS b"));
    let StmtKind::Sql { query, into: Some(_), strict: true } = &sql.kind else { panic!("{sql:?}") };
    assert_eq!(query.text, "select 1               from t");
    let StmtKind::Perform(query) = &perform.kind else { panic!("{perform:?}") };
    assert_eq!(query.text, "SELECT f(x)");
    assert!(matches!(end.kind, StmtKind::Return { value: None, var: None }));
}

#[test]
fn a_block_with_handlers_gets_its_return_outside() {
    let mut kit = kit();
    let text = "\nbegin null; exception when others or unique_violation then null; end";
    let f = create(&mut kit, "void", text).unwrap();
    let [Stmt { line: 2, kind: StmtKind::Block(inner) }, last] = body(&f) else {
        panic!("{:?}", f.action)
    };
    assert_eq!(inner.handlers.as_ref().unwrap().list[0].conditions.len(), 2);
    assert_eq!((last.line, last.name()), (0, "RETURN"));
}

#[test]
fn a_case_compares_its_own_variable() {
    let mut kit = kit();
    let f = create(&mut kit, "void", "begin case 1 when 2, 3 then null; end case; end").unwrap();
    let StmtKind::Case { subject: Some((_, var)), arms, otherwise: None } = &body(&f)[0].kind
    else {
        panic!("{:?}", f.action)
    };
    let Slot::Scalar(v) = &f.slots[*var] else { panic!("{:?}", f.slots) };
    assert_eq!(arms[0].condition.text, format!("\"{}\" IN (2, 3)", v.name));
}

#[test]
fn a_shadowed_name_warns_or_fails() {
    let mut kit = kit();
    let text = "declare i int; begin end";
    create(&mut kit, "out", text).unwrap();
    assert!(kit.notices.borrow().is_empty());
    kit.session.guc.set("plpgsql.extra_warnings", "shadowed_variables");
    create(&mut kit, "out", text).unwrap();
    let message = "variable \"i\" shadows a previously defined variable";
    let warning = kit.notices.borrow()[0].clone();
    // Its place is that of the name in the statement that creates the function.
    let place = (warning.fields.position, warning.fields.internal_query.as_deref());
    assert_eq!((&*warning.message, place), (message, (Some(12), None)));
    kit.session.guc.set("plpgsql.extra_errors", "all");
    assert_eq!(create(&mut kit, "out", text).unwrap_err().message, message);
}
