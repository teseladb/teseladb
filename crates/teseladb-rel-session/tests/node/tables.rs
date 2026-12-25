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

#[test]
fn a_transaction_that_has_to_do_with_a_temporary_schema_is_not_prepared() {
    let mut c = Client::new();
    let make = "create function pg_temp.f() returns int language sql as 'select 1'";
    let cannot = "ERROR: cannot PREPARE a transaction that has operated on temporary objects\n";
    let ways: [&[&str]; 4] = [
        &["set search_path to 'pg_temp'", "begin", "select current_schema()"],
        &["begin", make],
        &[make, "begin", "drop function pg_temp.f()"],
        &["begin", "create type pg_temp.c as (a int)"],
    ];
    for way in ways {
        for text in way {
            let said = c.send(text);
            assert!(!said.contains("ERROR"), "{text}: {said}");
        }
        assert_eq!(c.send("prepare transaction 'x'"), cannot, "{way:?}");
        c.send("rollback");
    }
}

#[test]
fn a_relation_is_locked_as_the_statement_that_renames_it_asks() {
    let mut c = Client::new();
    c.send("create table t (a int)");
    c.send("create index i on t (a)");
    let modes = "select mode from pg_locks where relation = 'j'::regclass";
    for (text, mode) in [
        ("alter index i rename to j", "ShareUpdateExclusiveLock"),
        ("alter table i rename to j", "AccessExclusiveLock"),
        ("alter index t rename to j", "AccessExclusiveLock"),
    ] {
        c.send("begin");
        let said = c.send(text);
        assert!(!said.contains("ERROR"), "{text}: {said}");
        assert_eq!(c.send(modes), format!("mode\n{mode}\n[SELECT 1]\n"), "{text}");
        c.send("rollback");
    }
}

#[track_caller]
fn run(c: &mut Client, texts: &[&str]) {
    for text in texts {
        let said = c.send(text);
        assert!(!said.contains("ERROR"), "{text}: {said}");
    }
}

#[test]
fn a_change_of_type_makes_a_check_again_without_the_rights_to_its_types() {
    let mut c = Client::new();
    run(
        &mut c,
        &[
            "create role other",
            "grant create on schema public to other",
            "create type secret as (a int, b text)",
            "revoke usage on type secret from public",
            "grant usage on type secret to other",
            "set role other",
            "create type pair as (a int, b int)",
            "create domain checked as pair check ((value).a > 0 and ('(0,1)'::secret).a >= 0)",
            "reset role",
            "revoke usage on type secret from other",
            "set role other",
            "alter type pair alter attribute a type bigint cascade",
        ],
    );
    let refused =
        "checked\nERROR: value for domain checked violates check constraint \"checked_check\"\n";
    assert_eq!(c.send("select '(0,1)'::checked"), refused);
    assert_eq!(
        c.send("alter domain checked add check (('(0,1)'::secret).a >= 0)"),
        "ERROR: permission denied for type secret\n",
    );
}

#[test]
fn who_reads_or_writes_all_the_data_does_it_with_large_objects_too() {
    let mut c = Client::new();
    run(
        &mut c,
        &[
            "create role reader",
            "grant pg_read_all_data to reader",
            "create role writer",
            "grant pg_write_all_data to writer",
            "select lo_from_bytea(1002, 'ab')",
            "set role reader",
            "select lo_get(1002)",
        ],
    );
    let ask = "select has_largeobject_privilege(1002, 'SELECT') as r, \
               has_largeobject_privilege(1002, 'UPDATE') as w";
    let refused = "ERROR: permission denied for large object 1002\n";
    assert_eq!(c.send(ask), "r|w\nt|f\n[SELECT 1]\n");
    assert_eq!(c.send("select lo_put(1002, 0, 'x')"), format!("lo_put\n{refused}"));
    run(&mut c, &["reset role", "set role writer"]);
    assert_eq!(c.send(ask), "r|w\nf|t\n[SELECT 1]\n");
    // One opened to write is opened to read too.
    assert_eq!(c.send("select lo_put(1002, 0, 'x')"), format!("lo_put\n{refused}"));
    let grant = "grant select on large object 1002 to writer";
    run(&mut c, &["reset role", grant, "set role writer", "select lo_put(1002, 0, 'x')"]);
}

#[test]
fn the_tables_of_a_new_schema_find_each_other_and_the_path_goes_back() {
    let mut c = Client::new();
    let make = "create schema s create table b (a int references a) \
                create table a (a int primary key, u int unique) create index on b (a)";
    assert_eq!(c.send(make), "[CREATE SCHEMA]\n");
    let path = "search_path\n\"$user\", public\n[SHOW]\n";
    assert_eq!(c.send("show search_path"), path);
    assert!(c.send("create schema t create table a (a int primary key, a int)").contains("ERROR"));
    assert_eq!(c.send("show search_path"), path);
    let there = "select count(*) from pg_class where relnamespace = 's'::regnamespace";
    assert_eq!(c.send(there), "count\n5\n[SELECT 1]\n");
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

/// What the reference leaves in `pg_class` after each index, in the transaction that wrote the rows and out of it.
#[test]
fn an_index_leaves_how_many_rows_its_table_has() {
    let mut c = Client::new();
    let made = [
        "begin",
        "create table n (a int primary key, b int, c int[])",
        "insert into n select i, i % 7, array[i, i + 1] from generate_series(1, 1000) i",
        "create index n_b on n (b)",
        "create index n_part on n (b) where a <= 100",
        "create index n_gin on n using gin (c)",
        "create index n_gist on n using gist (point(a, b)) where b = 1",
        "create index n_hash on n using hash (b)",
        "create table e (a int)",
        "create index e_a on e (a)",
        "create table born (a int primary key, b int unique, c text)",
        "create index born_c on born (c)",
        "create table late (a int not null, b int)",
        "alter table late add primary key (a)",
        "alter table late add unique (b)",
        "create table o (a int) with (autovacuum_enabled = off)",
        "insert into o select 1 from generate_series(1, 50)",
        "create index o_a on o (a)",
    ];
    for text in made {
        let said = c.send(text);
        assert!(!said.contains("ERROR"), "{text}: {said}");
    }
    let counts = [
        ("n", 1000),
        ("n_b", 1000),
        ("n_part", 100),
        ("n_gin", 2000),
        ("n_gist", 143),
        ("n_hash", 1000),
        ("n_pkey", 0),
        ("e", -1),
        ("e_a", 0),
        ("born", -1),
        ("born_pkey", 0),
        ("born_b_key", 0),
        ("born_c", 0),
        ("late", -1),
        ("late_pkey", 0),
        ("late_b_key", 0),
        ("o", -1),
        ("o_a", 50),
    ];
    let check = |c: &mut Client, (name, rows): (&str, i32)| {
        let said = c.send(&format!(
            "select 'has ' || reltuples || ' rows' from pg_class where relname = '{name}'"
        ));
        assert!(said.contains(&format!("has {rows} rows")), "{name} {rows}: {said}");
    };
    counts.iter().for_each(|of| check(&mut c, *of));
    // Nobody has counted it, so that it is planned as a table that is going to grow.
    let plan = c.send("explain select * from born");
    assert!(plan.contains("rows=1200 width=40"), "{plan}");
    c.send("commit");
    c.send("insert into n select i, 1, null from generate_series(1001, 1200) i");
    let said = c.send("create index concurrently n_c on n (b) where a > 700");
    assert!(!said.contains("ERROR"), "{said}");
    [("n", 1200), ("n_c", 500)].iter().for_each(|of| check(&mut c, *of));
}

/// A row that an index cannot take can be removed once its making has failed, and the index is left as the reference leaves
/// it when it fails while it is filled: `f` for ready and for valid.
#[test]
fn a_row_that_stops_an_index_can_be_removed() {
    let mut c = Client::new();
    let made = [
        "create extension if not exists plpgsql",
        "create table t (a int primary key, b int)",
        "insert into t select i, i from generate_series(1, 40) i",
        "create function f(int) returns int immutable language plpgsql as $$ begin
            if $1 = 13 then raise exception 'not that one'; end if; return $1; end $$",
    ];
    for text in made {
        let said = c.send(text);
        assert!(!said.contains("ERROR"), "{text}: {said}");
    }
    assert!(c.send("create index concurrently t_f on t (f(b))").contains("not that one"));
    let flags = "select concat_ws(' ', 'is', indislive, indisready, indisvalid) from pg_index where indexrelid = 't_f'::regclass";
    assert!(c.send(flags).contains("is t f f"), "{}", c.send(flags));
    assert!(!c.send("update t set b = 14 where a = 13").contains("ERROR"));
    assert!(!c.send("delete from t where a = 13").contains("ERROR"));
    assert!(!c.send("reindex index concurrently t_f").contains("ERROR"));
    assert!(c.send(flags).contains("is t t t"), "{}", c.send(flags));
}

/// Each index that is made leaves in `pg_class` what `ANALYZE` does, of its table and of itself, in the transaction that
/// wrote the rows and out of it.
#[test]
fn the_indexes_of_a_table_do_not_make_it_larger() {
    let mut c = Client::new();
    let mut run = |text: &str, wanted: &str| {
        let said = c.send(text);
        assert!(said.contains(wanted), "{text}: {said}");
    };
    run("create table counted (n int, name name, reltuples real, relpages int)", "CREATE");
    for (name, together) in [("t", false), ("u", true)] {
        if together {
            run("begin", "BEGIN");
        }
        run(&format!("create table {name} (a int primary key, b text, c int[])"), "CREATE");
        let rows = "select i, repeat('x', 200), array[i, i + 1] from generate_series(1, 5000) i";
        run(&format!("insert into {name} {rows}"), "INSERT");
        let counts = |n: i32| {
            let of = format!(
                "from pg_class where relname in ('{name}', '{name}_b', '{name}_ba', '{name}_c')"
            );
            format!("insert into counted select {n}, relname, reltuples, relpages {of}")
        };
        run(&format!("create index {name}_b on {name} (b)"), "CREATE INDEX");
        run(&counts(1), "INSERT 0 2");
        run(&format!("create index {name}_ba on {name} (b, a)"), "CREATE INDEX");
        run(&format!("create index {name}_c on {name} using gin (c)"), "CREATE INDEX");
        run(&counts(2), "INSERT 0 4");
        if together {
            run("commit", "COMMIT");
        }
        run(&format!("analyze {name}"), "ANALYZE");
        run(&counts(3), "INSERT 0 4");
    }
    run("select 'none ' || count(*) from counted where relpages <= 0", "none 0");
    let kinds = "select name from counted group by name having count(distinct relpages) > 1";
    run(&format!("select 'differ ' || count(*) from ({kinds}) d"), "differ 0");
    let rows = "select * from counted where name !~ '_c$' and reltuples <> 5000";
    run(&format!("select 'uncounted ' || count(*) from ({rows}) d"), "uncounted 0");
}
