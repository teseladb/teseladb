//! The rows of a table and its indexes from the text of the statements, over the ranges in memory (032).

use crate::statements::Client;

#[track_caller]
fn check(c: &mut Client, cases: &[(&str, &str)]) {
    for (text, answer) in cases {
        assert_eq!(c.send(text), *answer, "{text}");
    }
}

#[test]
fn a_primary_key_is_not_added_over_repeated_values() {
    let mut c = Client::new();
    check(
        &mut c,
        &[
            ("create table t (a int, b int)", "[CREATE TABLE]\n"),
            ("insert into t values (1, 1), (1, 2), (2, 3)", "[INSERT 0 3]\n"),
            (
                "alter table t add primary key (a)",
                "ERROR: could not create unique index \"t_pkey\" (Key (a)=(1) is duplicated.)\n",
            ),
            ("select a, b from t order by b", "a|b\n1|1\n1|2\n2|3\n[SELECT 3]\n"),
            ("delete from t where b = 2", "[DELETE 1]\n"),
            ("alter table t add primary key (a)", "[ALTER TABLE]\n"),
            ("select a, b from t where a = 2", "a|b\n2|3\n[SELECT 1]\n"),
            (
                "insert into t values (1, 4)",
                "ERROR: duplicate key value violates unique constraint \"t_pkey\" (Key (a)=(1) already exists.)\n",
            ),
            ("update t set b = 5 where a = 1", "[UPDATE 1]\n"),
            ("select a, b from t", "a|b\n1|5\n2|3\n[SELECT 2]\n"),
        ],
    );
}

#[test]
fn an_index_of_a_catalog_gives_the_rows_without_a_condition_on_its_first_column() {
    let mut c = Client::new();
    let count = "select count(*) from pg_proc where pronamespace = 11";
    let whole = c.send(count);
    assert!(!whole.starts_with("count\n0\n"), "{whole}");
    c.send("set enable_seqscan = off");
    assert_eq!(c.send(count), whole);
    c.send("set enable_bitmapscan = off");
    let plan = c.send(&format!("explain (costs off) {count}"));
    assert!(plan.contains("pg_proc_proname_args_nsp_index"), "{plan}");
    assert_eq!(c.send(count), whole);
}

/// The rows of the table and where its three indexes are.
fn storage(c: &mut Client) -> (String, Vec<String>) {
    let rows = c.send("select count(*), sum(a), sum(b) from t");
    let files = c.send("select relfilenode from pg_class where relname in ('t_a', 't_b', 't_box') order by relname");
    (rows, files.lines().skip(1).take(3).map(str::to_owned).collect())
}

#[test]
fn an_index_made_again_has_a_new_storage() {
    for key in ["primary key (a)", "primary key (a) deferrable"] {
        let mut c = Client::new();
        c.send(&format!("create table t (a int, b int, c box, constraint t_a {key})"));
        c.send("insert into t select i, i % 7, box(point(i, i), point(i + 1, i + 1)) from generate_series(1, 300) i");
        c.send("create index t_b on t (b)");
        c.send("create index t_box on t using gist (c)");
        let (rows, mut before) = storage(&mut c);
        for text in ["reindex table t", "reindex table concurrently t", "reindex schema public"] {
            let said = c.send(text);
            assert_eq!(said, "[REINDEX]\n", "{key}: {text}");
            let (now, after) = storage(&mut c);
            assert_eq!(now, rows, "{key}: {text}");
            assert!(before.iter().zip(&after).all(|(a, b)| a != b), "{key}: {text}: {after:?}");
            before = after;
            c.send("set enable_seqscan = off");
            check(
                &mut c,
                &[
                    ("select a, b from t where a = 100", "a|b\n100|2\n[SELECT 1]\n"),
                    ("select count(*) from t where b = 3", "count\n43\n[SELECT 1]\n"),
                    (
                        "select count(*) from t where c && '(10,10),(12,12)'",
                        "count\n4\n[SELECT 1]\n",
                    ),
                ],
            );
            c.send("reset enable_seqscan");
        }
    }
}

#[test]
fn a_relation_takes_whole_pages() {
    let mut c = Client::new();
    c.send("create table t (a int)");
    assert_eq!(c.send("select pg_relation_size('t')"), "pg_relation_size\n0\n[SELECT 1]\n");
    c.send("insert into t values (1)");
    assert_eq!(c.send("select pg_relation_size('t')"), "pg_relation_size\n8192\n[SELECT 1]\n");
}

#[test]
fn an_exclusion_over_an_expression_tells_the_two_keys() {
    let mut c = Client::new();
    c.send("create table t (a circle, b text)");
    c.send("insert into t values ('<(0,0), 5>', '<(0,0), 5>'), ('<(0,0), 5>', '<(0,0), 4>')");
    let said = c
        .send("alter table t add constraint e exclude using gist (a with &&, (b::circle) with &&)");
    assert!(
        said.contains("Key (a, (b::circle))=(<(0,0),5>, <(0,0),5>) conflicts with key (a, (b::circle))=(<(0,0),5>, <(0,0),4>).")
            || said.contains("Key (a, (b::circle))=(<(0,0),5>, <(0,0),4>) conflicts with key (a, (b::circle))=(<(0,0),5>, <(0,0),5>)."),
        "{said}"
    );
}

#[test]
fn the_functions_of_an_index_run_as_the_owner_of_its_table() {
    let mut c = Client::new();
    let made = [
        "create extension if not exists plpgsql",
        "create role o",
        "grant all on schema public to o",
        "create function f(int) returns int immutable language plpgsql as $$ begin
            if current_user <> 'o' or current_setting('search_path') <> 'pg_catalog, pg_temp' then
                raise exception 'called by % with %', current_user, current_setting('search_path');
            end if;
            return $1; end $$",
        "create table t (a int primary key, b int)",
        "insert into t select i, i from generate_series(1, 300) i",
        "alter table t owner to o",
    ];
    for text in made {
        let said = c.send(text);
        assert!(!said.contains("ERROR"), "{text}: {said}");
    }
    let commands = [
        "create index t_f on t (f(b))",
        "create index concurrently t_c on t (f(b)) where f(a) > 0",
        "create index concurrently t_b on t using brin (f(b))",
        "create index concurrently t_g on t using gin ((array[f(b)]))",
        "reindex index t_f",
        "reindex index concurrently t_c",
        "reindex table concurrently t",
        "select brin_desummarize_range('t_b', 0)",
        "select brin_summarize_new_values('t_b')",
        "analyze t",
        "vacuum t",
        "vacuum full analyze t",
        "cluster t using t_pkey",
        "repack t",
    ];
    for text in commands {
        let said = c.send(text);
        assert!(!said.contains("ERROR"), "{text}: {said}");
    }
    let said = c.send("show search_path");
    assert!(said.contains("public"), "{said}");
}

#[test]
fn a_key_without_overlaps_refuses_as_an_exclusion_does() {
    let mut c = Client::new();
    c.send("create table r (id int4range, valid_at daterange, constraint r_pk primary key (id, valid_at without overlaps))");
    c.send("insert into r values ('[1,2)', daterange('2018-01-02', '2018-02-03')), ('[1,2)', daterange('2018-03-03', '2018-04-04'))");
    let refused = |said: &str, new: &str| {
        let text = "conflicting key value violates exclusion constraint \"r_pk\"";
        let detail = format!(
            "Key (id, valid_at)=([1,2), {new}) conflicts with existing key (id, valid_at)=([1,2), "
        );
        assert!(said.contains(text) && said.contains(&detail), "{said}");
    };
    let said = c.send("insert into r values ('[1,2)', daterange('2018-01-01', '2018-01-05'))");
    refused(&said, "[2018-01-01,2018-01-05)");
    let said = c.send("update r set valid_at = daterange('2018-03-05', '2018-05-05') where valid_at @> date '2018-01-03'");
    refused(&said, "[2018-03-05,2018-05-05)");
    let said = c.send("insert into r values ('[1,2)', daterange('2018-01-01', '2018-01-05')) on conflict do nothing");
    assert!(!said.contains("ERROR"), "{said}");
}
