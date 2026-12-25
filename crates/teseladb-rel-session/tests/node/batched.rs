//! The new rows of a statement that are written together, against what the reference answers when each goes by itself.

use crate::statements::Client;

pub(crate) fn client(texts: &[&str]) -> Client {
    let mut c = Client::new();
    for text in texts {
        let answer = c.send(text);
        assert!(!answer.contains("ERROR"), "{text}: {answer}");
    }
    c
}

pub(crate) fn first(c: &mut Client, text: &str) -> String {
    let answer = c.send(text);
    answer.lines().nth(1).unwrap_or(&answer).to_owned()
}

#[test]
fn a_statement_does_not_see_its_own_rows() {
    let mut c = client(&["create table t (a int); insert into t select generate_series(1, 1500)"]);
    // It has more rows than wait at once: some are written while it reads the same table.
    assert_eq!(c.send("insert into t select a + 1500 from t"), "[INSERT 0 1500]\n");
    assert_eq!(
        first(&mut c, "select count(*), max(a), count(distinct a) from t"),
        "3000|3000|3000"
    );
}

#[test]
fn a_function_that_reads_the_table_sees_the_rows_before() {
    let mut c = client(&[
        "create table t (a int, n bigint)",
        "create function seen() returns bigint language sql volatile as 'select count(*) from t'",
        "insert into t select i, seen() from generate_series(1, 4) i",
    ]);
    assert_eq!(first(&mut c, "select string_agg(n::text, ',' order by a) from t"), "0,1,2,3");
}

#[test]
fn a_key_repeated_in_the_same_batch_is_an_error() {
    let mut c = client(&["create table t (a int primary key, b int unique)"]);
    let said = c.send("insert into t values (1, 1), (2, 2), (1, 3)");
    assert!(said.contains("duplicate key value") && said.contains("t_pkey"), "{said}");
    let said = c.send("insert into t values (1, 1), (2, 2), (3, 2)");
    assert!(said.contains("duplicate key value") && said.contains("t_b_key"), "{said}");
    assert_eq!(first(&mut c, "select count(*) from t"), "0");
}

#[test]
fn a_row_with_two_repeated_keys_says_the_index_made_first() {
    let mut c = client(&[
        "create table t (a int not null, b int unique, z int unique)",
        "alter table t add primary key (a); insert into t values (1, 1, 1), (2, 2, 2)",
        "create table u (z int, b int, a int primary key); create unique index u_z on u (z)",
        "create unique index u_b on u (b); insert into u values (1, 1, 1), (2, 2, 2)",
    ]);
    for (text, index) in [
        ("insert into t values (1, 1, 1)", "t_b_key"),
        ("insert into t values (3, 3, 3), (1, 5, 1)", "t_z_key"),
        ("update t set a = 1, b = 1, z = 1 where a = 2", "t_b_key"),
        ("update t set a = 1, z = 1 where a = 2", "t_z_key"),
        ("insert into u values (1, 1, 1)", "u_pkey"),
        ("insert into u values (1, 1, 5)", "u_z"),
        ("update u set a = 1, b = 1, z = 1 where a = 2", "u_pkey"),
        ("update u set b = 1, z = 1 where a = 2", "u_z"),
    ] {
        let said = c.send(text);
        assert!(said.contains(&format!("\"{index}\"")), "{text}: {said}");
    }
}

#[test]
fn a_savepoint_undoes_a_batch_that_failed_in_the_middle() {
    let mut c = client(&["create table t (a int primary key); insert into t values (1300)"]);
    c.send("begin");
    c.send("insert into t select generate_series(5001, 5003)");
    c.send("savepoint p");
    // The first thousand is written before the second one fails.
    let said = c.send("insert into t select generate_series(1, 2000)");
    assert!(said.contains("duplicate key value") && said.contains("(1300)"), "{said}");
    c.send("rollback to p");
    c.send("insert into t select generate_series(1, 1100)");
    c.send("commit");
    assert_eq!(first(&mut c, "select count(*), min(a), max(a) from t"), "1104|1|5003");
}

#[test]
fn the_rows_given_back_are_those_written() {
    let mut c =
        client(&["create table t (id int generated always as identity primary key, a int)"]);
    let said = c.send("insert into t (a) values (10), (20) returning id, a");
    assert_eq!(said, "id|a\n1|10\n2|20\n[INSERT 0 2]\n");
}

#[test]
fn a_foreign_key_is_checked_for_each_row() {
    let mut c = client(&[
        "create table p (a int primary key); insert into p values (1), (2)",
        "create table t (a int references p)",
    ]);
    let said = c.send("insert into t values (1), (2), (3)");
    assert!(said.contains("violates foreign key") && said.contains("(3)"), "{said}");
    assert_eq!(c.send("insert into t values (1), (2), (null)"), "[INSERT 0 3]\n");
}

#[test]
fn the_rows_of_each_partition_go_to_theirs() {
    let mut c = client(&[
        "create table t (a int primary key, b text) partition by range (a)",
        "create table low partition of t for values from (0) to (1000)",
        "create table high partition of t for values from (1000) to (5000)",
        "insert into t select i, 'r' || i from generate_series(1, 2500) i",
    ]);
    assert_eq!(first(&mut c, "select count(*) from low"), "999");
    assert_eq!(first(&mut c, "select count(*), max(b) from high where a >= 2000"), "501|r2500");
}

/// How many requests the ranges get for a statement.
pub(crate) fn asked(c: &mut Client, text: &str) -> usize {
    let before = c.cluster.asked();
    let answer = c.send(text);
    assert!(!answer.contains("ERROR"), "{text}: {answer}");
    c.cluster.asked() - before
}

#[test]
fn a_statement_with_many_rows_asks_the_ranges_a_few_times() {
    let mut c = client(&["create table t (a int primary key, b text)"]);
    asked(&mut c, "insert into t values (0, 'x')");
    let few = asked(&mut c, "insert into t select i, 'x' from generate_series(1, 10) i");
    let many = asked(&mut c, "insert into t select i, 'x' from generate_series(11, 910) i");
    // What does not depend on the rows is in both.
    assert!(many <= few + 10, "{few} requests for 10 rows and {many} for 900");
}

#[test]
fn the_rows_written_together_are_counted() {
    let mut c = client(&["create table t (a int primary key)"]);
    c.send("begin");
    c.send("insert into t select generate_series(1, 300)");
    let counted = "select n_tup_ins from pg_stat_xact_user_tables where relname = 't'";
    assert_eq!(first(&mut c, counted), "300");
}

#[test]
fn a_statement_that_changes_many_rows_asks_the_ranges_a_few_times() {
    let mut c = client(&[
        "create table t (a int primary key, b text, n int unique)",
        "insert into t select i, 'x', i from generate_series(1, 2000) i",
        "analyze t",
    ]);
    for text in
        ["update t set b = 'y' where a", "update t set n = -n where a", "delete from t where a"]
    {
        let few = asked(&mut c, &format!("{text} between 1 and 10"));
        let many = asked(&mut c, &format!("{text} between 11 and 910"));
        // They go in groups of 32, 128, 512 and 228, and each group is read twice and written once.
        assert!(many <= few + 20, "{text}: {few} requests for 10 rows and {many} for 900");
    }
    assert_eq!(first(&mut c, "select count(*), min(n) from t"), "1090|911");
}

#[test]
fn a_change_does_not_see_those_made_together_with_it() {
    let mut c = client(&[
        "create table t (a int primary key, n int)",
        "insert into t select i, i from generate_series(1, 200) i",
        "update t set n = n + (select max(n) from t)",
    ]);
    assert_eq!(first(&mut c, "select min(n), max(n) from t"), "201|400");
    c.send("update t set n = o.n from t o where o.a = t.a + 1");
    assert_eq!(first(&mut c, "select min(n), max(n), count(distinct n) from t"), "202|400|199");
}

#[test]
fn a_row_that_is_found_twice_changes_once() {
    let mut c = client(&[
        "create table t (a int primary key, n int); insert into t values (1, 0), (2, 0)",
        "create table u (a int, n int); insert into u values (1, 5), (1, 5), (2, 5)",
    ]);
    assert_eq!(c.send("update t set n = t.n + u.n from u where u.a = t.a"), "[UPDATE 2]\n");
    assert_eq!(first(&mut c, "select string_agg(n::text, ',') from t"), "5,5");
    assert_eq!(c.send("delete from t using u where u.a = t.a"), "[DELETE 2]\n");
}

#[test]
fn a_change_that_fails_says_the_first_row_that_is_wrong() {
    let mut c = client(&[
        "create table t (a int primary key, n int check (n < 100))",
        "insert into t values (1, 1), (2, 2), (3, 99), (4, 98)",
    ]);
    let said = c.send("update t set n = n + 2");
    assert!(said.contains("(3, 101)"), "{said}");
    // Each key is checked as its row changes.
    let said = c.send("update t set a = a + 1");
    assert!(said.contains("(a)=(2) already exists"), "{said}");
    assert_eq!(c.send("update t set a = -a"), "[UPDATE 4]\n");
    assert_eq!(first(&mut c, "select sum(a), sum(n) from t"), "-10|200");
}

#[test]
fn the_rows_that_change_partition_go_to_the_other_one() {
    let mut c = client(&[
        "create table t (a int primary key, n int) partition by range (a)",
        "create table low partition of t for values from (0) to (1000)",
        "create table high partition of t for values from (1000) to (5000)",
        "insert into t select i, i from generate_series(1, 100) i",
    ]);
    assert_eq!(
        c.send("update t set a = a + case when a % 10 = 0 then 1000 else 200 end"),
        "[UPDATE 100]\n"
    );
    assert_eq!(first(&mut c, "select count(*), sum(n) from high"), "10|550");
    assert_eq!(first(&mut c, "select count(*), sum(n), min(a) from low"), "90|4500|201");
}

#[test]
fn a_referenced_row_is_not_taken_away_with_others() {
    let mut c = client(&[
        "create table p (a int primary key); insert into p select generate_series(1, 50)",
        "create table t (a int references p on delete cascade)",
        "create table r (a int references p); insert into r values (40)",
        "insert into t select generate_series(1, 50)",
    ]);
    let said = c.send("delete from p");
    assert!(said.contains("violates") && said.contains("(40)"), "{said}");
    assert_eq!(c.send("delete from p where a <> 40"), "[DELETE 49]\n");
    assert_eq!(first(&mut c, "select count(*), min(a) from t"), "1|40");
}
