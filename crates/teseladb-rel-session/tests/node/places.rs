//! Where the tables are in the keys of the cluster, and the bounds of their ranges as values (039, D-265).

use teseladb_keys::rel::{ROWS, TableSpace};
use teseladb_rel_core::{Oid, Session, SqlResult};
use teseladb_rel_session::places::{
    Covered, Place, Shape, bound, check_zone, covered, databases, find, inside, key_of, name_of,
    shapes, version,
};

use crate::core::Mute;
use crate::statements::Client;

const DB: Oid = Oid(5);

fn run(c: &mut Client, texts: &[&str]) {
    for text in texts {
        let said = c.send(text);
        assert!(!said.contains("ERROR"), "{text}: {said}");
    }
}

/// A session of the node, that no client has.
fn opened(c: &Client) -> SqlResult<Session> {
    Ok(c.core.session(c.cluster.seat(), Mute::new()).0)
}

fn found(c: &Client, name: &str) -> SqlResult<(Session, Place)> {
    let database = teseladb_names::rel::PRODUCT_LOWER;
    find(&mut || opened(c), &format!("{database}.{name}"))
}

fn place(c: &Client, name: &str) -> Place {
    found(c, name).expect(name).1
}

fn number(c: &mut Client, text: &str) -> u32 {
    let said = c.send(text);
    said.lines().nth(1).expect(text).parse().expect("a number")
}

/// Where the storage of a table is.
fn space(c: &mut Client, table: &str) -> TableSpace {
    let text = format!("select relfilenode from pg_class where oid = '{table}'::regclass");
    TableSpace { database: DB.0, table: number(c, &text) }
}

/// What the rules of some relations are about, with those that went.
fn about(c: &Client, rules: &[&Place]) -> (Vec<Covered>, Vec<Oid>) {
    let mut s = inside(&mut || opened(c), DB).expect("a session");
    covered(&mut s, &rules.iter().map(|p| p.relation).collect::<Vec<_>>()).expect("the keys")
}

fn whole(rule: &Place, space: TableSpace) -> Covered {
    let (start, end) = space.span();
    Covered { rule: rule.relation, is_index: false, start, end }
}

#[test]
fn a_table_is_found_by_its_whole_name() {
    let mut c = Client::new();
    run(
        &mut c,
        &[
            "create table t (a int primary key, b int)",
            "create index i on t (b)",
            "create schema \"My\"",
            "create table \"My\".\"a.b\" (a int)",
            "create view v as select 1",
            "create sequence q",
            "create temp table own (a int)",
            "create table p (a int) partition by range (a)",
        ],
    );
    let product = teseladb_names::rel::PRODUCT_LOWER;
    assert_eq!(place(&c, "public.T").name, format!("{product}.public.t"));
    assert_eq!(place(&c, "public.i").kind, b'i');
    assert!(place(&c, "public.p").is_partitioned());
    let quoted = place(&c, "\"My\".\"a.b\"");
    assert_eq!(quoted.name, format!("{product}.\"My\".\"a.b\""));
    let mut s = inside(&mut || opened(&c), DB).unwrap();
    assert_eq!(name_of(&mut s, quoted.relation).unwrap(), Some(quoted.name));
    assert_eq!(name_of(&mut s, Oid(9_999_999)).unwrap(), None);

    let fails = |name: &str| find(&mut || opened(&c), name).map(|(_, p)| p).unwrap_err();
    for (name, state, message) in [
        ("t".into(), "42602", "not the name of a table: t (it is database.schema.name)".into()),
        ("".into(), "42602", "not the name of a table:  (it is database.schema.name)".into()),
        ("none.public.t".into(), "3D000", "database \"none\" does not exist".into()),
        (format!("{product}.none.t"), "3F000", "schema \"none\" does not exist".to_owned()),
        (
            format!("{product}.public.none"),
            "42P01",
            "relation \"public.none\" does not exist".into(),
        ),
        (format!("{product}.public.v"), "42809", "\"public.v\" is not a table or an index".into()),
        (format!("{product}.public.q"), "42809", "\"public.q\" is not a table or an index".into()),
    ] {
        let e = fails(&name);
        assert_eq!((e.code.as_str(), &*e.message), (state, message.as_str()), "{name}");
    }
}

#[test]
fn what_every_node_reads_and_what_a_session_has_take_no_zone() {
    let mut c = Client::new();
    run(
        &mut c,
        &[
            "create table t (a int primary key, b int unique)",
            "create temp table own (a int)",
            "create table p (a int primary key) partition by range (a)",
            "create table p1 partition of p for values from (0) to (10)",
        ],
    );
    let temporary = c.send("select nspname from pg_namespace where nspname like 'pg\\_temp%'");
    let temporary = format!("{}.own", temporary.lines().nth(1).expect("a schema"));
    for (name, said) in [
        ("pg_catalog.pg_class", "is a catalog, which is in the whole cluster"),
        (&temporary, "is a temporary table, which goes with its session"),
        ("public.t_pkey", "are the rows of its table: set the zone of the table"),
        ("public.p_pkey", "are the rows of its table: set the zone of the table"),
        ("public.p1_pkey", "are the rows of its table: set the zone of the table"),
    ] {
        let (mut s, place) = found(&c, name).expect(name);
        let e = check_zone(&mut s, &place).expect_err(name);
        assert!(e.message.ends_with(said), "{name}: {}", e.message);
    }
    for name in ["public.t", "public.t_b_key", "public.p", "public.p1"] {
        let (mut s, place) = found(&c, name).expect(name);
        check_zone(&mut s, &place).expect(name);
    }
}

#[test]
fn a_rule_goes_on_with_the_table_when_its_storage_changes() {
    let mut c = Client::new();
    run(&mut c, &["create table t (a int primary key, b int)", "insert into t values (1, 1)"]);
    let t = place(&c, "public.t");
    let before = space(&mut c, "t");
    assert_eq!(about(&c, &[&t]), (vec![whole(&t, before)], vec![]));

    run(&mut c, &["truncate t"]);
    let after = space(&mut c, "t");
    assert_ne!(before, after);
    assert_eq!(about(&c, &[&t]), (vec![whole(&t, after)], vec![]));

    run(&mut c, &["alter table t alter b type text", "alter table t rename to u"]);
    let rewritten = space(&mut c, "u");
    assert_ne!(after, rewritten);
    assert_eq!(about(&c, &[&t]), (vec![whole(&t, rewritten)], vec![]));
    assert_eq!(place(&c, "public.u").relation, t.relation);

    run(&mut c, &["create table other (a int)"]);
    let other = place(&c, "public.other");
    run(&mut c, &["drop table u"]);
    let left = space(&mut c, "other");
    assert_eq!(about(&c, &[&t, &other]), (vec![whole(&other, left)], vec![t.relation]));
}

/// Who looks from time to time does not read the tables again while the version is the same.
#[test]
fn every_change_of_where_the_rows_are_has_another_version() {
    let mut c = Client::new();
    let now = |c: &Client| version(&mut inside(&mut || opened(c), DB).unwrap()).unwrap();
    let mut last = now(&c);
    for text in [
        "create table t (a int primary key, b int)",
        "truncate t",
        "create index i on t (b)",
        "reindex index i",
        "alter table t alter b type text",
        "drop table t",
        "create table p (a int) partition by range (a)",
        "create table p1 partition of p for values from (0) to (10)",
        "alter table p detach partition p1",
    ] {
        run(&mut c, &[text]);
        let after = now(&c);
        assert_ne!(last, after, "{text}");
        last = after;
    }
    run(&mut c, &["insert into p1 values (1)"]);
    assert_eq!(last, now(&c));
    let all = databases(&mut || opened(&c)).unwrap();
    assert!(all.contains(&DB) && !all.contains(&Oid(9_999_999)));
}

#[test]
fn a_rule_of_an_index_is_about_its_entries() {
    let mut c = Client::new();
    run(&mut c, &["create table t (a int primary key, b int)", "create index i on t (b)"]);
    let i = place(&c, "public.i");
    let entries = |c: &mut Client| {
        let part = number(c, "select relfilenode from pg_class where relname = 'i'");
        let (start, end) = space(c, "t").part_span(part);
        (vec![Covered { rule: i.relation, is_index: true, start, end }], vec![])
    };
    let first = entries(&mut c);
    assert_eq!(about(&c, &[&i]), first);
    let (start, end) = space(&mut c, "t").span();
    assert!(start < first.0[0].start && first.0[0].end < end, "among the keys of its table");
    run(&mut c, &["reindex index i"]);
    let then = entries(&mut c);
    assert_ne!(first, then);
    assert_eq!(about(&c, &[&i]), then);
    run(&mut c, &["drop index i"]);
    assert_eq!(about(&c, &[&i]), (vec![], vec![i.relation]));
}

#[test]
fn a_rule_is_inherited_by_the_partitions_without_their_own() {
    let mut c = Client::new();
    run(
        &mut c,
        &[
            "create table p (a int, b int) partition by range (a)",
            "create table p1 partition of p for values from (0) to (10)",
            "create table p2 partition of p for values from (10) to (20) partition by list (b)",
            "create table p21 partition of p2 for values in (1)",
            "create table p22 partition of p2 for values in (2)",
            "create index on p (b)",
        ],
    );
    let [p, p2, p21] = ["public.p", "public.p2", "public.p21"].map(|n| place(&c, n));
    let [s1, s21, s22] = ["p1", "p21", "p22"].map(|t| space(&mut c, t));
    let sorted = |c: &Client, rules: &[&Place]| {
        let (mut found, gone) = about(c, rules);
        found.sort_by(|a, b| a.start.cmp(&b.start));
        assert!(gone.is_empty());
        found
    };
    assert_eq!(sorted(&c, &[&p]), [whole(&p, s1), whole(&p, s21), whole(&p, s22)]);
    // The nearest one counts, whatever the order they were set in.
    let nearest = [whole(&p, s1), whole(&p21, s21), whole(&p2, s22)];
    assert_eq!(sorted(&c, &[&p, &p2, &p21]), nearest);
    assert_eq!(sorted(&c, &[&p21, &p, &p2]), nearest);

    // One that is made later has it, and one that is taken out does not.
    run(&mut c, &["create table p3 partition of p for values from (20) to (30)"]);
    let s3 = space(&mut c, "p3");
    assert_eq!(sorted(&c, &[&p]).last(), Some(&whole(&p, s3)));
    run(&mut c, &["alter table p detach partition p3"]);
    assert_eq!(sorted(&c, &[&p]), [whole(&p, s1), whole(&p, s21), whole(&p, s22)]);

    // The index of a partitioned table is those of its partitions.
    let i = place(&c, "public.p_b_idx");
    let of_index = sorted(&c, &[&i]);
    assert_eq!(of_index.len(), 3);
    for (entries, space) in of_index.iter().zip([s1, s21, s22]) {
        let (start, end) = space.span();
        assert!(entries.is_index && start < entries.start && entries.end < end);
    }
}

/// The shape of a table or an index with a session in its database.
fn shaped(c: &Client, name: &str) -> (Session, Shape) {
    let (mut s, place) = found(c, name).expect(name);
    let mut all = shapes(&mut s, &place).expect("its shape");
    assert_eq!(all.len(), 1);
    (s, all.remove(0))
}

#[test]
fn a_bound_is_written_as_the_values_that_give_it() {
    let mut c = Client::new();
    run(
        &mut c,
        &[
            "create table t (a int, b text, c numeric(10, 2), d timestamp, primary key (a, b, c, d))",
            "create index i on t (b desc, c nulls first)",
            "create index e on t (lower(b))",
            "create table k (f float8, n interval, o bool, u uuid, primary key (f, n, o, u))",
        ],
    );
    for (name, given, shown) in [
        ("public.t", "(5)", "(5)"),
        ("public.t", "(-3, 'it''s')", "(-3, 'it''s')"),
        ("public.t", "('7', 'a', 1.50)", "(7, 'a', 1.5)"),
        (
            "public.t",
            "(2 + 3, 'a' || 'b', 'NaN', '2026-12-25')",
            "(5, 'ab', 'NaN', '2026-12-25 00:00:00')",
        ),
        ("public.t_pkey", "(5, 'x')", "(5, 'x')"),
        ("public.i", "('x', null)", "('x', NULL)"),
        ("public.e", "('x')", "('x')"),
        (
            "public.k",
            "(1.25, '40 days', true, '00000000-0000-0000-0000-0000000000ff')",
            "(1.25, '40 days', true, '00000000-0000-0000-0000-0000000000ff')",
        ),
    ] {
        let (mut s, shape) = shaped(&c, name);
        let key = key_of(&mut s, &shape, given).expect(given);
        assert!(shape.start < key && key < shape.end, "{given}");
        assert_eq!(bound(&mut s, &shape, &key).unwrap().as_deref(), Some(shown), "{given}");
        assert_eq!(key_of(&mut s, &shape, shown).unwrap(), key, "what it shows gives it back");
    }
    // Outside of the rows there is no value, and in the middle of one, those before it.
    let (mut s, shape) = shaped(&c, "public.t");
    for key in [&[][..], &shape.start, &shape.end, &[7]] {
        assert_eq!(bound(&mut s, &shape, key).unwrap(), None);
    }
    let key = key_of(&mut s, &shape, "(5, 'abc')").unwrap();
    assert_eq!(bound(&mut s, &shape, &key[..key.len() - 2]).unwrap().as_deref(), Some("(5)"));
}

#[test]
fn a_row_goes_to_the_side_of_the_split_that_its_values_say() {
    let mut c = Client::new();
    run(
        &mut c,
        &[
            "create table t (a int primary key, b text)",
            "insert into t select i, 'x' from generate_series(1, 10) i",
        ],
    );
    let (mut s, shape) = shaped(&c, "public.t");
    let at = key_of(&mut s, &shape, "(4)").unwrap();
    let view = teseladb_range::push::TxnView::default();
    let held = |start: &[u8], end: &[u8]| {
        use teseladb_rel_txn::port::Cluster as _;
        c.cluster.held((start, end), &view).expect("the rows").keys
    };
    assert_eq!((held(&shape.start, &at), held(&at, &shape.end)), (3, 7));
}

#[test]
fn what_is_not_a_row_of_the_key_splits_nothing() {
    let mut c = Client::new();
    run(
        &mut c,
        &[
            "create table t (a int primary key, b int)",
            "create index h on t using hash (b)",
            "create table free (a int)",
            "insert into free values (1)",
        ],
    );
    let product = teseladb_names::rel::PRODUCT_LOWER;
    for (name, given, said) in [
        ("public.t", "(1, 2)", format!("the key of {product}.public.t has 1 columns, not 2")),
        ("public.t", "(1), (2)", "not a row of values: (1), (2)".into()),
        ("public.t", "(1); drop table t", "not a row of values: (1); drop table t".into()),
        ("public.t", "(1) limit 1", "not a row of values: (1) limit 1".into()),
        ("public.t", "('x')", "invalid input syntax for type integer: \"x\"".into()),
        ("public.t", "(b)", "cannot use column reference in partition bound expression".into()),
        (
            "public.h",
            "(1)",
            format!(
                "{product}.public.h is not in the order of its values, so its ranges are not split by values"
            ),
        ),
        (
            "public.free",
            "(1)",
            format!(
                "{product}.public.free has no primary key, so its ranges are not split by values"
            ),
        ),
    ] {
        let (mut s, shape) = shaped(&c, name);
        let e = key_of(&mut s, &shape, given).expect_err(given);
        assert_eq!(*e.message, *said, "{given}");
    }
    assert!(!c.send("select * from t").contains("ERROR"));
    // The bound of a table without a key is the number of a row, and that of a hash, its bytes.
    let (mut s, shape) = shaped(&c, "public.free");
    let space = space(&mut c, "free");
    assert_eq!(shape.start, space.part(ROWS));
    let row = [&shape.start[..], &[1, 9]].concat();
    assert_eq!(bound(&mut s, &shape, &row).unwrap().as_deref(), Some("(row 9)"));
    let (mut s, shape) = shaped(&c, "public.h");
    let entry = [&shape.start[..], &[1, 0xab]].concat();
    assert_eq!(bound(&mut s, &shape, &entry).unwrap().as_deref(), Some("(\\x01ab)"));
}

#[test]
fn a_partitioned_table_has_the_shapes_of_its_partitions() {
    let mut c = Client::new();
    run(
        &mut c,
        &[
            "create table p (a int primary key) partition by range (a)",
            "create table p1 partition of p for values from (0) to (10)",
            "create table p2 partition of p for values from (10) to (20)",
        ],
    );
    let (mut s, p) = found(&c, "public.p").unwrap();
    let all = shapes(&mut s, &p).unwrap();
    let product = teseladb_names::rel::PRODUCT_LOWER;
    let names: Vec<_> = all.iter().map(|shape| shape.name.clone()).collect();
    assert_eq!(names, [format!("{product}.public.p1"), format!("{product}.public.p2")]);
    assert_eq!(all[0].start, space(&mut c, "p1").part(ROWS));
}
