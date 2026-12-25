//! The access methods that somebody made with the handler of another. The answers are those of the reference.

use crate::statements::Client;

/// A table with an index of each of the methods that the tests make.
fn made() -> Client {
    let mut c = Client::new();
    for text in [
        "create access method gist2 type index handler gisthandler",
        "create access method btree2 type index handler bthandler",
        "create access method hash2 type index handler hashhandler",
        "create access method spgist2 type index handler spghandler",
        "create table p (h point, n int, m int, q point)",
        "insert into p select point(i, i), i, i, point(i, i) from generate_series(1, 2000) i",
        "create operator class point_ops default for type point using gist2 as \
         operator 15 <-> (point, point) for order by float_ops, operator 28 <@ (point, box), \
         function 1 gist_point_consistent(internal, point, smallint, oid, internal), \
         function 2 gist_box_union(internal, internal), \
         function 3 gist_point_compress(internal), \
         function 5 gist_box_penalty(internal, internal, internal), \
         function 6 gist_box_picksplit(internal, internal), \
         function 7 gist_box_same(box, box, internal), \
         function 8 gist_point_distance(internal, point, smallint, oid, internal), \
         function 9 gist_point_fetch(internal), storage box",
        "create operator class int4_ops default for type int4 using btree2 as \
         operator 1 <, operator 2 <=, operator 3 =, operator 4 >=, operator 5 >, \
         function 1 btint4cmp(int4, int4)",
        "create operator class int4_ops default for type int4 using hash2 as \
         operator 1 =, function 1 hashint4(int4)",
        "create operator class quad_ops default for type point using spgist2 as \
         operator 15 <-> (point, point) for order by float_ops, operator 8 <@ (point, box), \
         function 1 spg_quad_config(internal, internal), \
         function 2 spg_quad_choose(internal, internal), \
         function 3 spg_quad_picksplit(internal, internal), \
         function 4 spg_quad_inner_consistent(internal, internal), \
         function 5 spg_quad_leaf_consistent(internal, internal)",
        "create index p_gist2 on p using gist2 (h)",
        "create index p_sp on p using spgist2 (q)",
        "create index p_bt on p using btree2 (n)",
        "create index p_hash on p using hash2 (m)",
        "vacuum analyze p",
        "set enable_seqscan = off",
        "set enable_bitmapscan = off",
    ] {
        let answer = c.send(text);
        assert!(!answer.contains("ERROR"), "{text}: {answer}");
    }
    c
}

#[test]
fn a_method_with_the_handler_of_another_is_read_like_it() {
    let mut c = made();
    let near = "select h from p order by h <-> point '(500.2,500.2)' limit 3";
    let cases: [(&str, &[&str], &str); 7] = [
        (
            near,
            &[
                "Limit",
                "  ->  Index Only Scan using p_gist2 on p",
                "        Order By: (h <-> '(500.2,500.2)'::point)",
            ],
            "h\n(500,500)\n(501,501)\n(499,499)\n[SELECT 3]\n",
        ),
        (
            "select count(*) from p where h <@ box '(5,5),(20,20)'",
            &[
                "Aggregate",
                "  ->  Index Only Scan using p_gist2 on p",
                "        Index Cond: (h <@ '(20,20),(5,5)'::box)",
            ],
            "count\n16\n[SELECT 1]\n",
        ),
        (
            "select n from p where n < 4 order by n desc",
            &["Index Only Scan Backward using p_bt on p", "  Index Cond: (n < 4)"],
            "n\n3\n2\n1\n[SELECT 3]\n",
        ),
        (
            "select max(n) from p",
            &[
                "Result",
                "  Replaces: MinMaxAggregate",
                "  InitPlan minmax_1",
                "    ->  Limit",
                "          ->  Index Only Scan Backward using p_bt on p",
                "                Index Cond: (n IS NOT NULL)",
            ],
            "max\n2000\n[SELECT 1]\n",
        ),
        (
            "select m from p where m = 7",
            &["Index Scan using p_hash on p", "  Index Cond: (m = 7)"],
            "m\n7\n[SELECT 1]\n",
        ),
        (
            "select n from p where n in (7, 3, 5) order by n",
            &["Index Only Scan using p_bt on p", "  Index Cond: (n = ANY ('{7,3,5}'::integer[]))"],
            "n\n3\n5\n7\n[SELECT 3]\n",
        ),
        (
            "select q from p order by q <-> point '(5.2,5.2)' limit 2",
            &[
                "Limit",
                "  ->  Index Only Scan using p_sp on p",
                "        Order By: (q <-> '(5.2,5.2)'::point)",
            ],
            "q\n(5,5)\n(6,6)\n[SELECT 2]\n",
        ),
    ];
    let mut wrong = Vec::new();
    for (text, plan, answer) in cases {
        let plan = format!("QUERY PLAN\n{}\n[EXPLAIN]\n", plan.join("\n"));
        for (text, want) in [(format!("explain (costs off) {text}"), &*plan), (text.into(), answer)]
        {
            let got = c.send(&text);
            if got != want {
                wrong.push(format!("{text}\n{got}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn a_method_with_the_handler_of_another_keeps_its_name() {
    let mut c = made();
    let names = "select c.relname, a.amname from pg_class c join pg_am a on a.oid = c.relam \
                 where c.relname like 'p\\_%' order by 1";
    let of = "relname|amname\np_bt|btree2\np_gist2|gist2\np_hash|hash2\np_sp|spgist2\n[SELECT 4]\n";
    assert_eq!(c.send(names), of);
    let written = "CREATE INDEX p_gist2 ON public.p USING gist2 (h)";
    let answer = c.send("select pg_get_indexdef('p_gist2'::regclass) as d");
    assert_eq!(answer, format!("d\n{written}\n[SELECT 1]\n"));
    for (text, error) in [
        (
            "create unique index on p using gist2 (h)",
            "access method \"gist2\" does not support unique indexes",
        ),
        (
            "create index on p using gist2 (h desc)",
            "access method \"gist2\" does not support ASC/DESC options",
        ),
        (
            "drop access method gist2",
            "cannot drop access method gist2 because other objects depend on it (index p_gist2 \
             depends on operator class point_ops for access method gist2)",
        ),
    ] {
        let answer = c.send(text);
        assert!(answer.contains(&format!("ERROR: {error}")), "{text}: {answer}");
    }
}

#[test]
fn a_method_with_the_handler_of_another_can_do_what_it_does() {
    let mut c = made();
    let text = "select i, pg_index_column_has_property(i::regclass, 1, 'returnable') as r, \
                pg_index_column_has_property(i::regclass, 1, 'distance_orderable') as d, \
                pg_index_column_has_property(i::regclass, 1, 'orderable') as o \
                from unnest(array['p_bt','p_gist2','p_sp']) i";
    let rows = "p_bt|t|f|t\np_gist2|t|t|f\np_sp|t|t|f\n";
    assert_eq!(c.send(text), format!("i|r|d|o\n{rows}[SELECT 3]\n"));
}

#[test]
fn a_tree_of_another_name_takes_a_list_in_one_search() {
    let mut c = made();
    c.send("set enable_bitmapscan = on");
    c.send("set enable_indexscan = off");
    c.send("set enable_indexonlyscan = off");
    let plan = c.send(
        "explain (analyze, costs off, timing off, summary off, buffers off) \
         select n from p where n in (7, 3, 5)",
    );
    assert!(plan.contains("->  Bitmap Index Scan on p_bt (actual rows=3.00 loops=1)\n"), "{plan}");
    assert!(plan.contains("Index Searches: 1\n"), "{plan}");
}

/// The operator is of no family but one of the method that the test makes.
#[test]
fn an_operator_of_a_family_of_a_tree_of_another_name_orders() {
    let mut c = Client::new();
    for text in [
        "create access method btree3 type index handler bthandler",
        "create table o (a int)",
        "insert into o values (2), (1), (3), (2)",
        "create function lower_than(int, int) returns bool strict immutable language internal \
         as 'int4lt'",
        "create operator <<< (procedure = lower_than, leftarg = int, rightarg = int)",
        "create operator family only_there using btree3",
        "alter operator family only_there using btree3 add operator 1 <<< (int, int), \
         operator 3 = (int, int), function 1 btint4cmp(int, int)",
    ] {
        let answer = c.send(text);
        assert!(!answer.contains("ERROR"), "{text}: {answer}");
    }
    for (text, want) in [
        ("select a from o order by a using <<<", "a\n1\n2\n2\n3\n[SELECT 4]\n"),
        ("select distinct on (a) a from o order by a using <<<", "a\n1\n2\n3\n[SELECT 3]\n"),
        (
            "select a, rank() over (order by a using <<<) from o",
            "a|rank\n1|1\n2|2\n2|2\n3|4\n[SELECT 4]\n",
        ),
    ] {
        assert_eq!(c.send(text), want, "{text}");
    }
}
