//! Orders by operators that somebody made. The answers are those of the reference.

use crate::statements::Client;

#[test]
fn an_operator_without_a_function_to_compare_fails_when_the_rows_are_sorted() {
    let mut c = Client::new();
    let made = [
        "create table o (a int)",
        "insert into o values (2), (1)",
        "create function lower_than(int, int) returns bool strict immutable language internal \
         as 'int4lt'",
        "create operator <<< (procedure = lower_than, leftarg = int, rightarg = int)",
        "create operator family only_less using btree",
        "alter operator family only_less using btree add operator 1 <<< (int, int), \
         operator 3 = (int, int)",
    ];
    for text in made {
        let answer = c.send(text);
        assert!(!answer.contains("ERROR"), "{text}: {answer}");
    }
    let plan = c.send("explain (costs off) select a from o order by a using <<<");
    let lines = ["Sort", "  Sort Key: a USING <<<", "  ->  Seq Scan on o"];
    assert_eq!(plan, format!("QUERY PLAN\n{}\n[EXPLAIN]\n", lines.join("\n")));
    let plan = c.send("explain (costs off) select array_agg(a order by a using <<<) from o");
    assert!(plan.contains("Sort Key: a USING <<<"), "{plan}");
    for text in [
        "select a from o order by a using <<<",
        "select a from o where a > 5 order by a using <<<",
        "select array_agg(a order by a using <<<) from o",
    ] {
        let answer = c.send(text);
        let error = "ERROR: missing support function 1(23,23) in opfamily ";
        assert!(answer.contains(error), "{text}: {answer}");
    }
}

/// A distance to a null is the same for every row, and the other orders still say which one is first. The answers are those of
/// the reference.
#[test]
fn an_order_by_a_distance_to_a_null_keeps_the_others() {
    let mut c = Client::new();
    for (table, method) in [("g", "gist"), ("q", "spgist")] {
        for text in [
            format!("create table {table} (p point)"),
            format!("insert into {table} select point(i, i % 97) from generate_series(1, 2000) i"),
            format!("create index on {table} using {method} (p)"),
            format!("analyze {table}"),
        ] {
            let answer = c.send(&text);
            assert!(!answer.contains("ERROR"), "{text}: {answer}");
        }
    }
    c.send("set enable_seqscan = off");
    c.send("set enable_sort = off");
    let within = "where p <@ box '(400,0),(300,96)'";
    for table in ["g", "q"] {
        for (rows, order, points, found) in [
            ("", "p <-> pt, p <-> '0,0'", "(null::point), ('50,2'), (null)", "(1,1) (26,26) (1,1)"),
            ("", "p <-> '1500,3', p <-> pt", "(null::point), ('50,2')", "(1479,24) (1479,24)"),
            (within, "p <-> pt, p <-> '0,0'", "(null::point), ('390,2')", "(300,9) (390,2)"),
        ] {
            let nearest = format!("select p from {table} {rows} order by {order} limit 1");
            let plan = c.send(&format!(
                "explain (costs off) select ({nearest}) from (values {points}) v(pt)"
            ));
            assert!(plan.contains("Order By"), "{plan}");
            let answer = c.send(&format!("select ({nearest}) as p from (values {points}) v(pt)"));
            let count = found.split(' ').count();
            let wanted = format!("p\n{}\n[SELECT {count}]\n", found.replace(' ', "\n"));
            assert_eq!(answer, wanted, "{table}: {order}");
        }
        // A condition with a null finds nothing, and an order by one only leaves out no row.
        let inside = format!("select p from {table} where p <@ b order by p <-> '1,1'");
        let text = format!(
            "select (select count(*) from ({inside}) x) as n \
             from (values (null::box), ('(9,9),(0,0)')) v(b)"
        );
        assert_eq!(c.send(&text), "n\n0\n9\n[SELECT 2]\n");
        let near = format!("select p from {table} order by p <-> pt limit 5");
        let text = format!(
            "select (select count(*) from ({near}) x) as n \
             from (values (null::point), ('390,2')) v(pt)"
        );
        assert_eq!(c.send(&text), "n\n5\n5\n[SELECT 2]\n");
    }
}
