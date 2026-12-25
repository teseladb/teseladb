//! The cursors that go back over an index: what the reference answers, with the rows of an index in the order of the store.

use crate::statements::Client;

fn check(c: &mut Client, text: &str, answer: &str) {
    assert_eq!(c.send(text), answer, "{text}");
}

fn by_index(c: &mut Client) {
    c.send("set enable_seqscan = off; set enable_bitmapscan = off");
}

/// A cursor that does not say how it moves goes back when its plan can, and a scan of a hash index can.
#[test]
fn a_cursor_over_a_hash_index_turns_at_any_row() {
    let c = &mut Client::new();
    c.send("create table h (k int, n int)");
    c.send("insert into h select i % 3, i from generate_series(1, 15) i");
    c.send("create index h_k on h using hash (k)");
    by_index(c);
    let query = "select n from h where k = 1";
    check(
        c,
        &format!("explain (costs off) {query}"),
        "QUERY PLAN\nIndex Scan using h_k on h\n  Index Cond: (k = 1)\n[EXPLAIN]\n",
    );
    c.send("begin");
    check(c, &format!("declare c cursor for {query}"), "[DECLARE CURSOR]\n");
    for (text, answer) in [
        ("fetch 4 from c", "n\n1\n4\n7\n10\n[FETCH 4]\n"),
        ("fetch backward 2 from c", "n\n7\n4\n[FETCH 2]\n"),
        ("fetch 2 from c", "n\n7\n10\n[FETCH 2]\n"),
        ("fetch backward all from c", "n\n7\n4\n1\n[FETCH 3]\n"),
        ("fetch next from c", "n\n1\n[FETCH 1]\n"),
        ("move forward all from c", "[MOVE 4]\n"),
        ("fetch backward 3 from c", "n\n13\n10\n7\n[FETCH 3]\n"),
        ("fetch forward 5 from c", "n\n10\n13\n[FETCH 2]\n"),
        ("move backward all from c", "[MOVE 5]\n"),
        ("fetch last from c", "n\n13\n[FETCH 1]\n"),
        ("fetch prior from c", "n\n10\n[FETCH 1]\n"),
        ("fetch absolute -2 from c", "n\n10\n[FETCH 1]\n"),
        ("fetch relative -3 from c", "n\n1\n[FETCH 1]\n"),
        ("fetch prior from c", "n\n[FETCH 0]\n"),
        ("fetch next from c", "n\n1\n[FETCH 1]\n"),
    ] {
        check(c, text, answer);
    }
}

/// A scan of the other methods does not go back: a cursor that has to keeps its rows, and the others only go forward.
#[test]
fn a_cursor_over_an_index_without_order_keeps_its_rows_to_go_back() {
    let c = &mut Client::new();
    c.send("create table g (p point, r int4range)");
    c.send("insert into g select point(i, i), int4range(i, i + 2) from generate_series(1, 5) i");
    c.send("create index g_p on g using gist (p); create index g_r on g using spgist (r)");
    by_index(c);
    let near = "select p from g order by p <-> point(0, 0)";
    for (query, plan) in [
        (near, "Index Only Scan using g_p on g\n        Order By: (p <-> '(0,0)'::point)"),
        (
            "select r from g where r && int4range(1, 4)",
            "Index Only Scan using g_r on g\n        Index Cond: (r && '[1,4)'::int4range)",
        ),
    ] {
        check(
            c,
            &format!("explain (costs off) declare c scroll cursor for {query}"),
            &format!("QUERY PLAN\nMaterialize\n  ->  {plan}\n[EXPLAIN]\n"),
        );
    }
    c.send("begin");
    check(c, &format!("declare c scroll cursor for {near}"), "[DECLARE CURSOR]\n");
    check(c, "fetch 3 from c", "p\n(1,1)\n(2,2)\n(3,3)\n[FETCH 3]\n");
    check(c, "fetch backward 2 from c", "p\n(2,2)\n(1,1)\n[FETCH 2]\n");
    check(c, &format!("declare d cursor for {near}"), "[DECLARE CURSOR]\n");
    check(c, "fetch 2 from d", "p\n(1,1)\n(2,2)\n[FETCH 2]\n");
    check(c, "fetch backward 1 from d", "ERROR: cursor can only scan forward\n");
}

/// A scan by a range of places goes back by itself, so nothing keeps its rows.
#[test]
fn a_cursor_over_a_range_of_places_reads_them_again() {
    let c = &mut Client::new();
    c.send("create table t (a int)");
    check(
        c,
        "explain (costs off) declare c scroll cursor for select * from t where ctid >= '(0,1)' and ctid < '(1,1)'",
        "QUERY PLAN\nTid Range Scan on t\n  TID Cond: ((ctid >= '(0,1)'::tid) AND (ctid < '(1,1)'::tid))\n[EXPLAIN]\n",
    );
}

// The cases of portals_inflight of the reference.
#[test]
fn the_plan_of_a_cursor_cannot_close_it() {
    let mut c = Client::new();
    for text in [
        "create table cl_p (a int) partition by range (a)",
        "create table cl_p1 partition of cl_p for values from (0) to (10)",
        "create table cl_p2 partition of cl_p for values from (10) to (20)",
        "insert into cl_p select generate_series(0, 19)",
        "create function cl_run(stmt text, late bool) returns int language plpgsql volatile as $$ begin
           if not late or exists (select 1 from pg_cursors where name in ('c', '')) then execute stmt; end if;
           return 1;
         end $$",
        "create function cl_stab(stmt text, late bool) returns int language sql stable as
         $$ select cl_run(stmt, late) $$",
        "create function cl_ro_open() returns int language plpgsql stable as $$
         declare r refcursor := 'c';
         begin open r for select * from cl_p for update; return 1; end $$",
    ] {
        let said = c.send(text);
        assert!(!said.starts_with("ERROR"), "{text}: {said}");
    }
    let opens = |closes: &str, late: bool, then: &str| {
        format!(
            "do $$ declare r refcursor := 'c'; x int; begin
               open r for select * from cl_p where a < cl_stab('{closes}', {late}) + 5; {then}
             end $$"
        )
    };
    for late in [true, false] {
        c.send("begin");
        let said = c.send(&opens("CLOSE c", late, ""));
        let refused = "ERROR: cannot drop portal \"c\" while it is being set up";
        assert!(said.starts_with(refused), "{late}: {said}");
        c.send("rollback");
        c.send("begin");
        let said =
            c.send(&opens("CLOSE ALL", late, "fetch r into x; raise notice 'fetched %', x;"));
        assert_eq!(said, "NOTICE: fetched 0\n[DO]\n", "{late}");
        c.send("rollback");
    }
    let count = "select count(*) from pg_cursors";
    let refused = "cl_ro_open\nERROR: SELECT FOR UPDATE is not allowed in a non-volatile function";
    c.send("begin");
    c.send("savepoint s");
    let said = c.send("select cl_ro_open()");
    assert!(said.starts_with(refused), "{said}");
    c.send("rollback to s");
    assert_eq!(c.send(count), "count\n0\n[SELECT 1]\n");
    c.send("commit");
}

/// The client hears of the parameters of a statement and then of what is not there any more.
#[test]
fn a_statement_that_reads_what_is_gone_has_no_columns() {
    let c = &mut Client::new();
    c.send("begin; declare c cursor for select 1 n; prepare p as select 2 m");
    for (text, message) in [
        ("fetch 1 from c", "cursor \"c\" does not exist"),
        ("execute p", "prepared statement \"p\" does not exist"),
    ] {
        c.send("savepoint a");
        assert_eq!(c.message(b'P', &[b"f\0", text.as_bytes(), b"\0\0\0"].concat()), "");
        assert!(!c.message(b'D', b"Sf\0").contains("ERROR"), "{text}");
        c.send(if text.starts_with("fetch") { "close c" } else { "deallocate p" });
        assert_eq!(c.message(b'D', b"Sf\0"), format!("ERROR: {message}\n"), "{text}");
        c.message(b'S', b"");
        c.send("rollback to a");
        c.message(b'C', b"Sf\0");
    }
}
