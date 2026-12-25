//! The rows of an `INSERT` with `ON CONFLICT` and of a `MERGE` that are written together, against what the reference answers when
//! each goes by itself.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::batched::{asked, client, first};
use crate::statements::{Client, when_it_waits};

const TABLE: &str = "create table t (a int primary key, n int, c text)";

#[test]
fn a_statement_with_conflicts_asks_the_ranges_a_few_times() {
    let mut c = client(&[
        TABLE,
        "insert into t select i, 0, 'x' from generate_series(1, 2000) i",
        "create table s (a int primary key, n int)",
        "insert into s select i, i from generate_series(1, 3000) i",
        "analyze t",
        "analyze s",
    ]);
    // Half of the rows of each statement are there.
    for (text, most) in [
        (
            "insert into t select a + 1000, n, 'y' from s where a between $ \
             on conflict (a) do update set n = excluded.n",
            24,
        ),
        // Whether the row that has the key stays is asked for each one that is there.
        (
            "insert into t select a + 1000, n, 'y' from s where a between $ on conflict do nothing",
            924,
        ),
        (
            "merge into t using (select * from s where a between $) s on t.a = s.a + 1000 \
             when matched and t.n < 0 then delete when matched then update set n = s.n \
             when not matched then insert values (s.a + 1000, s.n, 'z')",
            24,
        ),
    ] {
        let few = asked(&mut c, &text.replace('$', "996 and 1005"));
        let many = asked(&mut c, &text.replace('$', "551 and 1450"));
        assert!(many <= few + most, "{text}: {few} requests for 10 rows and {many} for 900");
        c.send("delete from t where a > 2000");
    }
}

#[test]
fn rows_that_are_there_change_and_the_others_are_added() {
    let mut c = client(&[TABLE, "insert into t values (1, 1, 'a'), (3, 3, 'c'), (5, 5, 'e')"]);
    let said = c.send(
        "insert into t select i, 10 * i, 'new' from generate_series(1, 6) i on conflict (a) \
         do update set n = t.n + excluded.n, c = t.c || excluded.c where t.a <> 5",
    );
    // The row that the condition leaves out is not counted.
    assert_eq!(said, "[INSERT 0 5]\n");
    let all = "select string_agg(a || ':' || n || ':' || c, ' ' order by a) from t";
    assert_eq!(first(&mut c, all), "1:11:anew 2:20:new 3:33:cnew 4:40:new 5:5:e 6:60:new");
    let said =
        c.send("insert into t select i, 0, '' from generate_series(1, 8) i on conflict do nothing");
    assert_eq!(said, "[INSERT 0 2]\n");
    assert_eq!(first(&mut c, "select count(*), min(n) from t where a > 6"), "2|0");
}

#[test]
fn a_key_repeated_in_the_statement_is_a_conflict_with_its_own_row() {
    let mut c = client(&[TABLE, "insert into t values (1, 1, 'a')"]);
    for text in ["(1, 2, 'b'), (1, 3, 'c')", "(7, 2, 'b'), (7, 3, 'c')"] {
        let said = c.send(&format!(
            "insert into t values {text} on conflict (a) do update set n = excluded.n"
        ));
        assert!(said.contains("cannot affect row a second time"), "{said}");
    }
    let said =
        c.send("insert into t values (7, 2, 'b'), (7, 3, 'c'), (1, 9, 'd') on conflict do nothing");
    assert_eq!(said, "[INSERT 0 1]\n");
    assert_eq!(first(&mut c, "select string_agg(n::text, ',' order by a) from t"), "1,2");
}

#[test]
fn a_conflict_with_an_index_that_is_not_the_one_said_is_an_error() {
    let mut c = client(&[
        "create table t (a int primary key, b int unique); insert into t values (1, 1), (2, 2)",
    ]);
    let said = c.send(
        "insert into t values (3, 3), (4, 2), (1, 9) on conflict (a) do update set b = excluded.b",
    );
    assert!(said.contains("t_b_key") && said.contains("(2)"), "{said}");
    // The new value of the row that is there breaks the other key.
    let said =
        c.send("insert into t values (3, 3), (1, 2) on conflict (a) do update set b = excluded.b");
    assert!(said.contains("t_b_key") && said.contains("(2)"), "{said}");
    let said = c.send("insert into t values (3, 3), (4, 2) on conflict do nothing");
    assert_eq!(said, "[INSERT 0 1]\n");
}

#[test]
fn the_conflicts_of_each_partition_are_those_of_its_table() {
    let mut c = client(&[
        "create table t (a int primary key, n int) partition by range (a)",
        "create table low partition of t for values from (0) to (100)",
        "create table high partition of t for values from (100) to (200)",
        "insert into t select i, 0 from generate_series(90, 109) i",
    ]);
    let said = c.send(
        "insert into t select i, i from generate_series(81, 120) i \
         on conflict (a) do update set n = -excluded.n",
    );
    assert_eq!(said, "[INSERT 0 40]\n");
    let counts = "select count(*), count(*) filter (where n < 0) from";
    assert_eq!(first(&mut c, &format!("{counts} low")), "19|10");
    assert_eq!(first(&mut c, &format!("{counts} high")), "21|10");
}

#[test]
fn the_triggers_after_each_row_run_for_what_was_done_to_it() {
    let mut c = client(&[
        TABLE,
        "create table seen (what text)",
        "create function note() returns trigger language plpgsql as $$ begin \
         insert into seen values (tg_op || coalesce(new.a, old.a)); return null; end $$",
        "insert into t values (2, 0, ''), (3, 0, '')",
        "create trigger after_each after insert or update or delete on t \
         for each row execute function note()",
        "insert into t select i, i, '' from generate_series(1, 3) i \
         on conflict (a) do update set n = 9",
        "merge into t using generate_series(2, 5) i on a = i when matched and i = 2 then delete \
         when matched then update set n = 1 when not matched then insert values (i, i, '')",
    ]);
    assert_eq!(
        first(&mut c, "select string_agg(what, ' ' order by what) from seen"),
        "DELETE2 INSERT1 INSERT4 INSERT5 UPDATE2 UPDATE3 UPDATE3"
    );
}

#[test]
fn a_merge_does_what_it_says_to_each_row_once() {
    let mut c = client(&[
        TABLE,
        "insert into t select i, i, '' from generate_series(1, 100) i",
        "create table s (a int, n int)",
        "insert into s select i, -i from generate_series(51, 150) i",
    ]);
    let merge = "merge into t using s on t.a = s.a when matched and s.a % 10 = 0 then delete \
                 when matched then update set n = s.n when not matched and s.a = 101 then do nothing \
                 when not matched then insert values (s.a, s.n, 'new') \
                 when not matched by source and t.a = 1 then delete";
    assert_eq!(c.send(merge), "[MERGE 100]\n");
    assert_eq!(first(&mut c, "select count(*), sum(n) from t where a <= 50"), "49|1274");
    assert_eq!(
        first(&mut c, "select count(*), max(n) from t where a between 51 and 100"),
        "45|-51"
    );
    assert_eq!(first(&mut c, "select count(*), max(n) from t where a > 100"), "49|-102");
    // A row of the table is now of two of the source.
    c.send("insert into s values (61, 1)");
    let said = c.send(merge);
    assert!(said.contains("cannot affect row a second time"), "{said}");
}

#[test]
fn a_statement_that_fails_says_the_first_row_that_is_wrong() {
    let mut c = client(&[
        "create table t (a int primary key, n int check (n < 100))",
        "insert into t values (1, 1), (2, 2), (3, 3)",
    ]);
    let said = c.send(
        "insert into t values (1, 5), (2, 101), (4, 102) \
         on conflict (a) do update set n = excluded.n",
    );
    assert!(said.contains("(2, 101)"), "{said}");
    let said = c.send(
        "merge into t using (values (1, 5), (3, 103), (2, 102)) s (a, n) on t.a = s.a \
         when matched then update set n = s.n",
    );
    assert!(said.contains("violates check"), "{said}");
    assert_eq!(first(&mut c, "select sum(n) from t"), "6");
}

#[test]
fn a_value_that_changes_each_time_is_worked_out_once_for_each_row() {
    let mut c = client(&[
        TABLE,
        "create sequence q; insert into t select i, 0, '' from generate_series(1, 5) i",
        "insert into t select i, 0, '' from generate_series(1, 5) i \
         on conflict (a) do update set n = nextval('q')",
        "merge into t using generate_series(1, 5) i on a = i \
         when matched then update set n = nextval('q')",
    ]);
    assert_eq!(first(&mut c, "select min(n), max(n), nextval('q') from t"), "6|10|11");
}

/// Whoever looks for the keys of its rows has not read them: a key that another one adds meanwhile is a concurrent change.
#[test]
fn a_key_that_another_one_adds_meanwhile_is_a_concurrent_change() {
    for level in ["repeatable read", "serializable"] {
        for does in ["do nothing", "(a) do update set n = excluded.n"] {
            let mut c = client(&[TABLE]);
            let mut other = c.another();
            for one in [&mut c, &mut other] {
                one.send(&format!("begin isolation level {level}"));
            }
            assert_eq!(other.send("insert into t values (1, 1, 'a')"), "[INSERT 0 1]\n");
            when_it_waits(&c.cluster, move || assert_eq!(other.send("commit"), "[COMMIT]\n"));
            let said = c
                .send(&format!("insert into t values (1, 2, 'b'), (1, 3, 'c') on conflict {does}"));
            assert!(said.contains("due to concurrent update"), "{level}, {does}: {said}");
        }
    }
}

/// What a statement answers to its key `1` while another transaction does something with it and then commits: whether it waited,
/// its error and what is left.
fn beside(c: &mut Client, does: &str, level: &str, text: &str) -> (bool, String, String) {
    c.send("truncate t; insert into t values (1, 10, ''), (2, 20, '')");
    let mut other = c.another();
    for one in [&mut *c, &mut other] {
        one.send(&format!("begin isolation level {level}"));
        // Its snapshot is of before what the other one does.
        one.send("select count(*) from t where a = 100");
    }
    let done = other.send(does);
    assert!(!done.contains("ERROR"), "{does}: {done}");
    let waited = Rc::new(Cell::new(false));
    let ended = Rc::new(RefCell::new(Some(other)));
    let (told, ends) = (waited.clone(), ended.clone());
    when_it_waits(&c.cluster, move || {
        if let Some(mut other) = ends.borrow_mut().take() {
            told.set(true);
            assert_eq!(other.send("commit"), "[COMMIT]\n");
        }
    });
    let said = c.send(text);
    if let Some(mut other) = ended.borrow_mut().take() {
        other.send("commit");
    }
    let error = said.lines().find(|line| line.contains("ERROR")).unwrap_or_default().to_owned();
    c.send("commit");
    let left = first(c, "select string_agg(a || ':' || n, ' ' order by a) from t where a < 9");
    (waited.get(), error, left)
}

/// A row waits for the same and sees the same alone and with others.
#[test]
fn a_row_with_others_waits_for_what_it_waits_for_alone() {
    let whole = [TABLE];
    let parts = [
        "create table t (a int primary key, n int, c text) partition by list (a)",
        "create table one partition of t for values in (1)",
        "create table rest partition of t default",
    ];
    let changes = [
        "update t set n = 11 where a = 1",
        "update t set a = 3 where a = 1",
        "delete from t where a = 1",
        "delete from t where a = 1; insert into t values (1, 12, '')",
    ];
    for tables in [&whole[..], &parts[..]] {
        let mut c = client(tables);
        for does in changes {
            for level in ["read committed", "repeatable read", "serializable"] {
                for action in ["do nothing", "(a) do update set n = t.n + excluded.n"] {
                    let insert = "insert into t values (1, 5, '')";
                    let alone = format!("{insert} on conflict {action}");
                    let among = format!("{insert}, (9, 9, '') on conflict {action}");
                    assert_eq!(
                        beside(&mut c, does, level, &among),
                        beside(&mut c, does, level, &alone),
                        "{} tables, {does}, {level}, {action}",
                        tables.len()
                    );
                }
            }
        }
    }
}
