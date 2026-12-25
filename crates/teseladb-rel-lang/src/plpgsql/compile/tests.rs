use teseladb_rel_core::ids::pg_proc::{self, PROARGMODE_IN, PROARGMODE_OUT};
use teseladb_rel_core::ids::pg_type;

use super::*;
use crate::double::{Definition, kit};

fn shape(function: Oid) -> CallShape {
    CallShape { function, ..CallShape::default() }
}

fn name(slot: &Slot) -> &str {
    match slot {
        Slot::Scalar(v) => &v.name,
        Slot::Record(r) => &r.name,
        Slot::Several(_) => "(row)",
        Slot::Field(f) => &f.name,
    }
}

fn names(function: &Function) -> Vec<&str> {
    function.slots.iter().map(name).collect()
}

#[test]
fn a_function_is_compiled_once_until_it_is_defined_again() {
    let mut kit = kit();
    let s = &mut kit.session;
    let definition = Definition { body: "begin end", ..Definition::default() };
    let oid = definition.create(s);
    let first = function(s, shape(oid)).unwrap();
    assert!(Rc::ptr_eq(&first, &function(s, shape(oid)).unwrap()));
    let changed = Definition { body: "begin null; perform 1; end", ..definition };
    let catalog = s.catalog();
    catalog.update(s, pg_proc::PROCEDURE_RELATION_ID, changed.row(oid)).unwrap();
    let second = function(s, shape(oid)).unwrap();
    // The one that was running keeps its statements.
    assert_eq!((first.action.body.len(), second.action.body.len()), (1, 2));
}

/// The first call runs what `CREATE FUNCTION` compiled, whose name does not follow the path of the call.
#[test]
fn a_call_finds_what_the_definition_compiled() {
    let mut kit = kit();
    let s = &mut kit.session;
    let arguments =
        &[("a", pg_type::ANYELEMENTOID, PROARGMODE_IN), ("b", pg_type::INT8OID, PROARGMODE_IN)];
    let result = pg_type::ANYELEMENTOID;
    let oid =
        Definition { arguments, result, body: "begin end", ..Definition::default() }.create(s);
    check(s, oid, TriggerKind::Not).unwrap();
    let kept = |s: &mut Session| s.slot::<Compiled>().0.len();
    let mut call = |of: Oid| {
        let (arguments, result) = (vec![of, pg_type::INT8OID], of);
        function(s, CallShape { arguments, result, ..shape(oid) }).unwrap();
        kept(s)
    };
    assert_eq!((call(pg_type::INT4OID), call(pg_type::TEXTOID)), (1, 2));
    let result = pg_type::TRIGGEROID;
    let oid = Definition { result, body: "begin end", ..Definition::default() }.create(s);
    check(s, oid, TriggerKind::Row).unwrap();
    assert_eq!(kept(s), 2);
}

#[test]
fn the_types_of_a_call_are_of_its_own_function() {
    let mut kit = kit();
    let s = &mut kit.session;
    let oid = Definition {
        arguments: &[
            ("a", pg_type::ANYELEMENTOID, PROARGMODE_IN),
            ("", pg_type::ANYARRAYOID, PROARGMODE_OUT),
        ],
        result: pg_type::ANYARRAYOID,
        body: "begin end",
        ..Definition::default()
    }
    .create(s);
    let mut call = |argument, result| {
        let arguments = vec![argument];
        function(s, CallShape { function: oid, arguments, result, ..CallShape::default() })
    };
    let ints = call(pg_type::INT4OID, pg_type::INT4ARRAYOID).unwrap();
    let texts = call(pg_type::TEXTOID, pg_type::TEXTARRAYOID).unwrap();
    assert_eq!(names(&ints), ["a", "$2", "found"]);
    let argument = |f: &Function| match &f.slots[f.arguments[0]] {
        Slot::Scalar(v) => v.var_type.oid,
        other => panic!("{other:?}"),
    };
    assert_eq!((argument(&ints), ints.result_type), (pg_type::INT4OID, pg_type::INT4ARRAYOID));
    assert_eq!((argument(&texts), texts.result_type), (pg_type::TEXTOID, pg_type::TEXTARRAYOID));
    let e = call(Oid::INVALID, Oid::INVALID).unwrap_err();
    let message = "could not determine actual argument type for polymorphic function \"f\"";
    assert_eq!(e.message, message);
}

#[test]
fn a_trigger_has_its_variables() {
    let mut kit = kit();
    let s = &mut kit.session;
    let definition =
        Definition { result: pg_type::TRIGGEROID, body: "begin end", ..Definition::default() };
    let oid = definition.create(s);
    let f = function(s, CallShape { trigger: TriggerKind::Row, ..shape(oid) }).unwrap();
    let expected = [
        "new",
        "old",
        "tg_name",
        "tg_when",
        "tg_level",
        "tg_op",
        "tg_relid",
        "tg_relname",
        "tg_table_name",
        "tg_table_schema",
        "tg_nargs",
        "tg_argv",
        "found",
    ];
    assert_eq!(names(&f), expected);
    assert_eq!(f.new_old, Some((0, 1)));
    // Without a `RETURN` of its own, reaching the end is an error when it runs.
    assert!(f.action.body.is_empty());
    let f = function(s, CallShape { trigger: TriggerKind::Event, ..shape(oid) }).unwrap();
    assert_eq!(names(&f), ["tg_event", "tg_tag", "found"]);
    let arguments = &[("x", pg_type::INT4OID, PROARGMODE_IN)];
    let oid = Definition { arguments, ..definition }.create(s);
    let e = function(s, CallShape { trigger: TriggerKind::Row, ..shape(oid) }).unwrap_err();
    assert_eq!(e.message, "trigger functions cannot have declared arguments");
}

#[test]
fn a_block_without_a_function() {
    let mut kit = kit();
    let f = compile_inline(&mut kit.session, "begin end").unwrap();
    assert_eq!((f.signature.as_str(), f.result_type), (INLINE, pg_type::VOIDOID));
    let texts = [
        ("\nbegin raise nosuch; end", 2),
        ("\nbegin\nnull;\nraise notice 'a %'; end", 4),
        ("\nbegin\nif true then raise notice 'a %'; end if; end", 3),
    ];
    for (text, line) in texts {
        let e = compile_inline(&mut kit.session, text).unwrap_err();
        let function = "PL/pgSQL function \"inline_code_block\"";
        assert_eq!(e.fields.context, [format!("compilation of {function} near line {line}")]);
    }
}

#[test]
fn a_type_taken_from_a_relation_that_is_not_there() {
    let mut kit = kit();
    let cases = [
        ("foo%rowtype", "relation \"foo\" does not exist"),
        ("foo.bar%type", "relation \"foo\" does not exist"),
        ("foo.bar%rowtype", "schema \"foo\" does not exist"),
        ("foo.bar.baz%type", "schema \"foo\" does not exist"),
        ("foo.bar.baz%rowtype", "cross-database references are not implemented: \"foo.bar.baz\""),
    ];
    for (of, message) in cases {
        let text = format!("declare x {of}; begin end");
        let e = compile_inline(&mut kit.session, &text).unwrap_err();
        assert_eq!((of, e.message.as_str()), (of, message));
    }
}
