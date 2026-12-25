//! The commands that name a type that is not there: what the reference answers.

use crate::statements::Client;

fn check(c: &mut Client, text: &str, answer: &str) {
    assert_eq!(c.send(text), answer, "{text}");
}

/// `IF EXISTS` is also for the schema that a type is in, and without it that is the error.
#[test]
fn a_type_is_dropped_if_its_schema_exists() {
    let c = &mut Client::new();
    c.send("create table t (a int)");
    let skipped =
        |what: &str, tag: &str| format!("NOTICE: {what} does not exist, skipping\n[DROP {tag}]\n");
    let nope = "schema \"nope\"";
    for (text, what, tag) in [
        ("type if exists nope.a", nope, "TYPE"),
        ("type if exists nope", "type \"nope\"", "TYPE"),
        ("domain if exists nope.a", nope, "DOMAIN"),
        ("cast if exists (int as nope.a)", nope, "CAST"),
        ("cast if exists (int as nope[])", "type \"nope[]\"", "CAST"),
        ("transform if exists for nope.a language sql", nope, "TRANSFORM"),
        ("function if exists f(nope.a[])", nope, "FUNCTION"),
        ("function if exists f(nope.a%type)", nope, "FUNCTION"),
        ("function if exists f(t.b%type)", "schema \"t\"", "FUNCTION"),
        ("operator if exists + (nope.a, nope.b)", nope, "OPERATOR"),
        ("aggregate if exists f(nope.a)", nope, "AGGREGATE"),
        ("procedure if exists f(nope.a)", nope, "PROCEDURE"),
    ] {
        check(c, &format!("drop {text}"), &skipped(what, tag));
    }
    let without = |what: &str| format!("ERROR: {what} does not exist\n");
    for (text, what) in [
        ("drop type nope.a", nope),
        ("drop type nope", "type \"nope\""),
        ("drop function f(nope.a[])", nope),
        ("drop function f(t.b%type)", "column \"b\" of relation \"t\""),
        ("comment on type nope.a is 'x'", nope),
        ("comment on type nope is 'x'", "type \"nope\""),
        ("alter extension plpgsql add type nope.a", nope),
        ("alter extension plpgsql add type nope", "type \"nope\""),
    ] {
        check(c, text, &without(what));
    }
}
