use teseladb_rel_catalog::dependency::sequence_owner;
use teseladb_rel_catalog::known::PG_PUBLIC_NAMESPACE;
use teseladb_rel_catalog::lsyscache::get_relname_relid;

use super::*;
use crate::testing::{column, fails, kit, run, told};

fn oid(s: &mut Session, name: &str) -> Oid {
    get_relname_relid(s, name, PG_PUBLIC_NAMESPACE).unwrap()
}

fn table(s: &mut Session, name: &str, schema: Oid) -> Oid {
    let new = NewRelation {
        columns: vec![column(s, "a", pg_type::INT4OID)],
        ..NewRelation::new(name, schema, s.user, pg_class::RELKIND_RELATION)
    };
    create_relation(s, new).unwrap()
}

/// The numbers of a sequence: type, start, increment, maximum, minimum, cache and cycle.
fn numbers(s: &mut Session, name: &str) -> (Oid, [i64; 5], bool) {
    let sequence = oid(s, name);
    let f = row(s, sequence).unwrap();
    (f.seqtypid, [f.seqstart, f.seqincrement, f.seqmax, f.seqmin, f.seqcache], f.seqcycle)
}

#[test]
fn a_type_that_is_not_there_has_a_place() {
    let mut kit = kit();
    let text = "CREATE SEQUENCE q AS nosuchtype";
    let error = run(&mut kit.session, text).unwrap_err();
    assert_eq!(&*error.message, "type \"nosuchtype\" does not exist");
    assert_eq!(error.fields.position, Some(22));
}

#[test]
fn the_options_that_do_not_agree_fail() {
    let mut kit = kit();
    let s = &mut kit.session;
    for (options, expected) in [
        ("INCREMENT BY 0", "INCREMENT must not be zero"),
        ("INCREMENT BY -1 MINVALUE 20", "MINVALUE (20) must be less than MAXVALUE (-1)"),
        ("INCREMENT BY 1 MAXVALUE -20", "MINVALUE (1) must be less than MAXVALUE (-20)"),
        ("INCREMENT BY -1 START 10", "START value (10) cannot be greater than MAXVALUE (-1)"),
        ("INCREMENT BY 1 START -10", "START value (-10) cannot be less than MINVALUE (1)"),
        ("CACHE 0", "CACHE (0) must be greater than zero"),
        (
            "OWNED BY nobody",
            "invalid OWNED BY option\nHINT: Specify OWNED BY table.column or OWNED BY NONE.",
        ),
        (
            "OWNED BY pg_class_oid_index.oid",
            "sequence cannot be owned by relation \"pg_class_oid_index\"\nDETAIL: This operation is not supported for indexes.",
        ),
        ("OWNED BY pg_class.relname", "sequence must be in same schema as table it is linked to"),
        ("AS text", "sequence type must be smallint, integer, or bigint"),
        ("AS nosuchtype", "type \"nosuchtype\" does not exist"),
        (
            "AS smallint MAXVALUE 100000",
            "MAXVALUE (100000) is out of range for sequence data type smallint",
        ),
        (
            "AS smallint MINVALUE -100000",
            "MINVALUE (-100000) is out of range for sequence data type smallint",
        ),
        ("CACHE 2 CACHE 3", "conflicting or redundant options"),
        ("SEQUENCE NAME x", "invalid sequence option SEQUENCE NAME"),
        (
            "START 9223372036854775808",
            "value \"9223372036854775808\" is out of range for type bigint",
        ),
    ] {
        let mut kit = crate::testing::kit();
        let text = format!("CREATE SEQUENCE sequence_testx {options}");
        assert_eq!(fails(&mut kit.session, &text), expected, "{options}");
    }
    let schema = PG_PUBLIC_NAMESPACE;
    table(s, "sequence_test_table", schema);
    assert_eq!(
        fails(s, "CREATE SEQUENCE x OWNED BY sequence_test_table.b"),
        "column \"b\" of relation \"sequence_test_table\" does not exist"
    );
}

#[test]
fn the_limits_follow_the_type_and_the_direction() {
    let mut kit = kit();
    let s = &mut kit.session;
    run(
        s,
        "CREATE SEQUENCE s5 AS integer;
         CREATE SEQUENCE s6 AS smallint;
         CREATE SEQUENCE s7 AS bigint;
         CREATE SEQUENCE s12 AS smallint INCREMENT BY -1;
         CREATE SEQUENCE s13 INCREMENT BY 5 START 10 MAXVALUE 100 CACHE 7 CYCLE;",
    )
    .unwrap();
    let (small, int, big) = (pg_type::INT2OID, pg_type::INT4OID, pg_type::INT8OID);
    assert_eq!(numbers(s, "s5"), (int, [1, 1, 2147483647, 1, 1], false));
    assert_eq!(numbers(s, "s6"), (small, [1, 1, 32767, 1, 1], false));
    assert_eq!(numbers(s, "s7"), (big, [1, 1, i64::MAX, 1, 1], false));
    assert_eq!(numbers(s, "s12"), (small, [-1, -1, -1, -32768, 1], false));
    assert_eq!(numbers(s, "s13"), (big, [10, 5, 100, 1, 7], true));
    // The limits of the type change with it, and those the user gave do not.
    run(s, "ALTER SEQUENCE s5 AS smallint").unwrap();
    assert_eq!(numbers(s, "s5").1[2], 32767);
    run(s, "ALTER SEQUENCE s5 AS bigint").unwrap();
    assert_eq!(numbers(s, "s5").1[2], i64::MAX);
    run(s, "CREATE SEQUENCE s14 AS smallint MAXVALUE 20").unwrap();
    run(s, "ALTER SEQUENCE s14 AS int").unwrap();
    assert_eq!(numbers(s, "s14").1[2], 20);
    run(s, "ALTER SEQUENCE s14 NO MAXVALUE").unwrap();
    assert_eq!(numbers(s, "s14").1[2], 2147483647);
}

#[test]
fn a_sequence_that_changes_keeps_its_place_unless_it_starts_again() {
    let mut kit = kit();
    let s = &mut kit.session;
    run(s, "CREATE SEQUENCE q INCREMENT BY 2 START 32").unwrap();
    let q = oid(s, "q");
    assert_eq!(s.txn().sequence_last(s, q).unwrap(), (32, false));
    s.txn().sequence_set(s, q, 34, true).unwrap();
    let place = class(s, q).unwrap().relfilenode;
    run(s, "ALTER SEQUENCE q OWNED BY NONE").unwrap();
    assert_eq!(class(s, q).unwrap().relfilenode, place);
    run(s, "ALTER SEQUENCE q MINVALUE 5 MAXVALUE 36 CYCLE").unwrap();
    assert_ne!(class(s, q).unwrap().relfilenode, place);
    assert_eq!(s.txn().sequence_last(s, q).unwrap(), (34, true));
    run(s, "ALTER SEQUENCE q RESTART").unwrap();
    assert_eq!(s.txn().sequence_last(s, q).unwrap(), (32, false));
    run(s, "ALTER SEQUENCE q RESTART WITH 24").unwrap();
    assert_eq!(s.txn().sequence_last(s, q).unwrap(), (24, false));
    assert_eq!(
        fails(s, "ALTER SEQUENCE q RESTART WITH 4"),
        "RESTART value (4) cannot be less than MINVALUE (5)"
    );
    reset(s, q).unwrap();
    assert_eq!(s.txn().sequence_last(s, q).unwrap(), (32, false));
}

#[test]
fn a_sequence_goes_with_its_column() {
    let mut kit = kit();
    let t = table(&mut kit.session, "t", PG_PUBLIC_NAMESPACE);
    let s = &mut kit.session;
    run(s, "CREATE SEQUENCE q OWNED BY t.a; CREATE SEQUENCE r").unwrap();
    let q = oid(s, "q");
    let auto = DependencyType::Auto;
    assert_eq!(sequence_owner(s, q, auto).unwrap(), Some((t, 1)));
    run(s, "ALTER SEQUENCE q OWNED BY NONE").unwrap();
    assert_eq!(sequence_owner(s, q, auto).unwrap(), None);
    run(s, "ALTER SEQUENCE q OWNED BY t.a; DROP TABLE t").unwrap();
    assert!(!oid(s, "q").is_valid());
    assert!(row(s, q).is_err());
    assert!(oid(s, "r").is_valid());
}

#[test]
fn what_is_there_or_is_missing_can_be_let_pass() {
    let mut kit = kit();
    table(&mut kit.session, "serialtest1", PG_PUBLIC_NAMESPACE);
    let s = &mut kit.session;
    run(s, "CREATE SEQUENCE q; CREATE SEQUENCE IF NOT EXISTS q").unwrap();
    run(s, "ALTER SEQUENCE IF EXISTS sequence_test2 RESTART WITH 24").unwrap();
    assert_eq!(fails(s, "CREATE SEQUENCE q"), "relation \"q\" already exists");
    assert_eq!(fails(s, "ALTER SEQUENCE x CYCLE"), "relation \"x\" does not exist");
    assert_eq!(fails(s, "ALTER SEQUENCE serialtest1 CYCLE"), "\"serialtest1\" is not a sequence");
    assert_eq!(
        told(&kit),
        [
            "relation \"q\" already exists, skipping",
            "relation \"sequence_test2\" does not exist, skipping",
        ]
    );
}

#[test]
fn the_options_of_a_sequence_make_another_like_it() {
    let mut kit = kit();
    let s = &mut kit.session;
    run(s, "CREATE SEQUENCE a AS smallint INCREMENT -3 CACHE 4 CYCLE START -9").unwrap();
    let a = oid(s, "a");
    let options: Vec<Node> = sequence_options(s, a).unwrap().into_iter().map(Into::into).collect();
    let made = params(s, &options, false, None, "").unwrap().form;
    let old = row(s, a).unwrap();
    assert_eq!(
        PgSequence { seqrelid: a, seqtypid: old.seqtypid, ..made },
        old,
        "the type is not one of the options"
    );
}

#[test]
fn the_analysis_of_the_commands_takes_its_facts_from_here() {
    use teseladb_rel_catalog::known::PG_PUBLIC_NAMESPACE;
    use teseladb_rel_nodes::definitions::CommandFacts;

    let mut kit = crate::testing::kit();
    let s = &mut kit.session;
    crate::install(s);
    let facts = *s.slot::<CommandFacts>();
    let name = |s: &mut teseladb_rel_core::Session| {
        (facts.free_name)(s, "t", Some("a"), "seq", PG_PUBLIC_NAMESPACE, false).unwrap()
    };
    assert_eq!(name(s), "t_a_seq");
    crate::testing::run(s, "CREATE SEQUENCE t_a_seq INCREMENT 5").unwrap();
    assert_eq!(name(s), "t_a_seq1");
    let sequence = get_relname_relid(s, "t_a_seq", PG_PUBLIC_NAMESPACE).unwrap();
    let options = (facts.sequence_options)(s, sequence).unwrap();
    let step = options.iter().find(|o| o.defname.as_deref() == Some("increment")).unwrap();
    assert_eq!(step.arg, Some(teseladb_rel_nodes::Node::Float("5".to_owned())));
    let written = (facts.written_options)(&["fillfactor=70".to_owned()]).unwrap();
    assert_eq!(written[0].defname.as_deref(), Some("fillfactor"));
    assert_eq!(written[0].arg.as_ref().and_then(|a| a.as_string()), Some("70"));
}
