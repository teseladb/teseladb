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

/// The details are those of the reference for the same commands. Whoever cannot read the key is not told it.
#[test]
fn an_index_that_cannot_be_made_says_the_keys_that_its_owner_can_read() {
    let mut c = Client::new();
    let made = [
        "create role o",
        "create table x (a int, c circle)",
        "insert into x values (1, '<(1,1),2>'), (1, '<(1,1),3>'), (2, null)",
        "grant all on schema public to o",
        "alter table x owner to o",
    ];
    for text in made {
        let said = c.send(text);
        assert!(!said.contains("ERROR"), "{text}: {said}");
    }
    let mut fails = |cases: &[(&str, &str)]| {
        for (text, detail) in cases {
            let said = c.send(text);
            assert!(said.contains(detail), "{text}: {said}");
        }
    };
    let expression = "alter table x add constraint x_e exclude using btree ((a + 1) with =)";
    let column = "alter table x add constraint x_a exclude using btree (a with =)";
    fails(&[
        (expression, "Key ((a + 1))=(2) conflicts with key ((a + 1))=(2)."),
        (
            "alter table x add constraint x_g exclude using gist ((c::box) with &&)",
            "Key ((c::box))=((2.414213562373095,2.414213562373095),(-0.4142135623730949,-0.4142135623730949)) conflicts \
             with key ((c::box))=((3.1213203435596424,3.1213203435596424),(-1.1213203435596424,-1.1213203435596424)).",
        ),
        ("create unique index x_u on x ((a + 1))", "Key ((a + 1))=(2) is duplicated."),
        ("revoke select on x from o", "REVOKE"),
        (expression, "Key conflicts exist."),
        (column, "Key conflicts exist."),
        ("create unique index x_u on x (a)", "Duplicate keys exist."),
        ("grant select (a) on x to o", "GRANT"),
        (column, "Key (a)=(1) conflicts with key (a)=(1)."),
        (expression, "Key conflicts exist."),
    ]);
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

/// A function that says it is immutable and is not fails for a row that has an entry already: the entry goes with its row,
/// and the index is right when it is read.
#[test]
fn the_entry_of_a_row_goes_with_it_when_it_cannot_be_worked_out() {
    let mut c = Client::new();
    let made = [
        "create extension if not exists plpgsql",
        "create table t (a int primary key, b int)",
        "insert into t select i, i from generate_series(1, 40) i",
        "create function f(int) returns int immutable language plpgsql as $$ begin
            if current_setting('my.fails', true) = 'yes' then raise exception 'not now'; end if; return $1; end $$",
        "create index t_f on t (f(b))",
        "set allow_system_table_mods = on",
        "update pg_index set indisvalid = false where indexrelid = 't_f'::regclass",
        "set my.fails = 'yes'",
        "delete from t where a = 13",
        "set my.fails = 'no'",
        "update pg_index set indisvalid = true where indexrelid = 't_f'::regclass",
        "insert into t values (13, 99)",
        "set enable_seqscan = off",
    ];
    for text in made {
        let said = c.send(text);
        assert!(!said.contains("ERROR"), "{text}: {said}");
    }
    let plan = c.send("explain (costs off) select a from t where f(b) between 12 and 14");
    assert!(plan.contains("t_f"), "{plan}");
    let said = c.send("select concat_ws(' ', 'has', count(*), min(a), max(a)) from t where f(b) between 12 and 14");
    assert!(said.contains("has 2 12 14"), "{said}");
}

/// Of two rows with the same value written in two ways, the error has that of the first, as the sort of the reference gives.
#[test]
fn the_error_of_a_repeated_value_has_the_first_of_them() {
    let mut c = Client::new();
    let mut run = |text: &str, wanted: &str| {
        let said = c.send(text);
        assert!(said.contains(wanted), "{text}: {said}");
    };
    run("create table n (id int, a numeric)", "CREATE TABLE");
    run("insert into n values (1, 1.0), (2, 2), (3, 1.00)", "INSERT");
    let made = [
        "create unique index on n (a)",
        "alter table n add primary key (a)",
        "alter table n add unique (a) deferrable",
        "create unique index concurrently n_c on n (a)",
    ];
    for text in made {
        run(text, "Key (a)=(1.0) is duplicated.");
    }
    // The first one was written long before the second.
    run("drop table n", "DROP");
    run("create table n (id int, a numeric)", "CREATE TABLE");
    run("insert into n select i, i from generate_series(1, 2000) i", "INSERT");
    run("insert into n values (2002, 700.00)", "INSERT");
    for text in made {
        run(text, "Key (a)=(700) is duplicated.");
    }
}

/// Each index that is made leaves in `pg_class` what `ANALYZE` does, of its table and of itself, in the transaction that
/// wrote the rows and out of it. All the rows are read here: `a_large_table_is_measured_apart_from_those_of_its_range` is of
/// what is worked out from some of them, which is not the same to the page.
#[test]
fn the_indexes_of_a_table_do_not_make_it_larger() {
    let mut c = Client::new();
    c.cluster.look_at(u64::MAX);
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
    let kinds = "select name || string_agg(' ' || relpages, '' order by n) as pages from counted \
                 group by name having count(distinct relpages) > 1";
    run(
        &format!("select 'differ: ' || coalesce(string_agg(pages, ', '), 'none') from ({kinds}) d"),
        "differ: none",
    );
    let rows = "select * from counted where name !~ '_c$' and reltuples <> 5000";
    run(&format!("select 'uncounted ' || count(*) from ({rows}) d"), "uncounted 0");
}

/// What a statement writes in a catalog counts from the next one on, in its transaction and in the other sessions.
#[test]
fn a_statement_that_changes_a_catalog_is_seen_by_the_next_one() {
    let mut c = Client::new();
    let mut run = |text: &str, wanted: &str| {
        let said = c.send(text);
        assert!(said.contains(wanted), "{text}: {said}");
    };
    run("create table t (a int, b int)", "CREATE TABLE");
    run("create index t_b on t (b)", "CREATE INDEX");
    run("set enable_seqscan = off", "SET");
    run("set allow_system_table_mods = on", "SET");
    let plan = "explain (costs off) select * from t where b = 1";
    run(plan, "t_b");
    for (valid, wanted) in [("false", "Seq Scan"), ("true", "t_b")] {
        for around in [["begin", "commit"], ["select 1", "select 1"]] {
            run(around[0], "");
            let change = "update pg_index set indisvalid = ";
            run(&format!("{change}{valid} where indexrelid = 't_b'::regclass"), "UPDATE 1");
            run(plan, wanted);
            run(around[1], "");
            run(plan, wanted);
        }
    }
}

/// The arguments of an expression go by their names and with those left out, in all that reads or writes an index and in the
/// statistics. The answers are those of the reference.
#[test]
fn the_expression_of_an_index_can_name_its_arguments() {
    let mut c = Client::new();
    let mut run = |text: &str, wanted: &str| {
        let said = c.send(text);
        assert!(said.contains(wanted), "{text}: {said}");
    };
    run("create table t (a int primary key, b int)", "CREATE");
    let body = "language sql as 'select a * 10 + b'";
    run(
        &format!("create function p(a int, b int default 5) returns int immutable {body}"),
        "CREATE",
    );
    run("insert into t select i, i from generate_series(1, 9) i", "INSERT");
    run("create index t_n on t (p(b => 1, a => a))", "CREATE INDEX");
    run("create index t_w on t (b) where p(a) > 50", "CREATE INDEX");
    run("create unique index concurrently t_u on t (p(a))", "CREATE INDEX");
    run("create statistics t_s on (p(b => 1, a => a)), (p(a)) from t", "CREATE");
    run("insert into t values (10, 10)", "INSERT");
    run("set enable_seqscan = off", "SET");
    let all =
        "select 'has ' || coalesce(string_agg(a::text, ' ' order by a), 'none') from t where ";
    for (condition, index, rows) in [
        ("p(b => 1, a => a) = 31", "t_n", "has 3"),
        ("p(b => 1, a => a) = 101", "t_n", "has 10"),
        ("p(a) > 50 and b > 0", "t_w", "has 5 6 7 8 9 10"),
        ("p(a) = 105", "t_u", "has 10"),
    ] {
        if index == "t_u" {
            // The smaller one is chosen while it is there.
            run("drop index t_w", "DROP INDEX");
        }
        run(&format!("explain {all}{condition}"), index);
        run(&format!("{all}{condition}"), rows);
    }
    run("delete from t where a = 3", "DELETE 1");
    run(&format!("{all}p(b => 1, a => a) = 31"), "has none");
    run(
        "alter table t add constraint t_e exclude using btree ((p(b => 1, a => a / 2)) with =)",
        "Key (public.p(b => 1, a => a / 2))=(21) conflicts with key (public.p(b => 1, a => a / 2))=(21).",
    );
    run("analyze t", "ANALYZE");
    let bounds =
        "select string_agg(histogram_bounds::text, ' ' order by expr) from pg_stats_ext_exprs";
    run(bounds, "{15,25,45,55,65,75,85,95,105} {11,21,41,51,61,71,81,91,101}");
}

/// What never changes of an expression or of a condition is worked out before the index is made and when it is filled, also
/// for a table without rows. An error at the second one leaves the index of `CONCURRENTLY`, where nobody writes. The answers
/// are those of the reference.
#[test]
fn the_constants_of_an_index_are_worked_out_without_rows() {
    let mut c = Client::new();
    let mut run = |text: &str, wanted: &str| {
        let said = c.send(text);
        assert!(said.contains(wanted), "{text}: {said}");
    };
    run("create extension if not exists plpgsql", "");
    let function = |name: &str, condition: &str| {
        let body = format!("if {condition} then raise exception 'called'; end if; return true;");
        format!(
            "create function {name}(int) returns bool immutable language plpgsql as $$ begin {body} end $$"
        )
    };
    let states = "select 'has' || coalesce(string_agg(' ' || relname || ' ' || indisvalid || ' ' || indisready, ''), ' none') \
                  from pg_index join pg_class c on c.oid = indexrelid where indrelid = 't'::regclass";
    run("create table t (a int)", "CREATE TABLE");
    run(&function("always", "true"), "CREATE FUNCTION");
    for text in [
        "create index t_a on t (a) where always(1)",
        "create index t_e on t ((always(1)))",
        "create index concurrently t_c on t (a) where always(1)",
        "create index concurrently t_c on t ((always(1)))",
    ] {
        run(text, "ERROR: called");
        run(states, "has none");
    }
    // It is well until the index is in the catalog.
    let later = "exists (select from pg_class where relname like 't\\_%')";
    run(&function("later", later), "CREATE FUNCTION");
    for index in ["t_c on t (a) where later(1)", "t_c on t ((later(1)))"] {
        run(&format!("create index concurrently {index}"), "ERROR: called");
        run(states, "has t_c false false");
        run("select 'rows ' || count(*) from t", "rows 0");
        run("insert into t values (1)", "ERROR: called");
        run("truncate t", "ERROR: called");
        run("drop index t_c", "DROP INDEX");
        run("insert into t values (1)", "INSERT 0 1");
        run("truncate t", "TRUNCATE TABLE");
    }
    // A table of the same transaction is emptied without its indexes being made again.
    for text in [
        "begin",
        "create table n (a int)",
        "create index n_a on n (a) where later(1)",
        "create table t_x (a int)",
    ] {
        run(text, "");
    }
    run("truncate n", "TRUNCATE TABLE");
    run("rollback", "ROLLBACK");
    run("drop table t", "DROP TABLE");
}

/// The size of a table that is too large to be read is worked out from some of its rows, and the tables of the same range do
/// not count: `CREATE INDEX`, `ANALYZE` and the planner have the same one.
#[test]
fn a_large_table_is_measured_apart_from_those_of_its_range() {
    /// How far from what it holds the size can be, in parts of a hundred.
    const MARGIN: i64 = 15;
    let mut c = Client::new();
    let pages = |c: &mut Client, name: &str| -> i64 {
        let said = c.send(&format!("select relpages from pg_class where relname = '{name}'"));
        said.lines().nth(1).and_then(|n| n.parse().ok()).unwrap_or_else(|| panic!("{said}"))
    };
    let run = |c: &mut Client, text: &str| {
        let said = c.send(text);
        assert!(!said.contains("ERROR"), "{text}: {said}");
        said
    };
    let near = |found: i64, wanted: i64, what: &str| {
        assert!((found - wanted).abs() * 100 <= wanted * MARGIN, "{what}: {found} for {wanted}");
    };
    for (name, rows) in [("small", 1_000), ("large", 12_000)] {
        run(&mut c, "begin");
        run(&mut c, &format!("create table {name} (a int primary key, b text, l int[])"));
        let values = format!(
            "select i, repeat('x', 100), array[i, i + 1] from generate_series(1, {rows}) i"
        );
        run(&mut c, &format!("insert into {name} {values}"));
        c.cluster.look_at(3_000);
        run(&mut c, &format!("create index {name}_b on {name} (b)"));
        run(&mut c, &format!("create index {name}_l on {name} using gin (l)"));
        let all = |c: &mut Client| ["", "_b", "_l"].map(|of| pages(c, &format!("{name}{of}")));
        let made = all(&mut c);
        run(&mut c, "commit");
        c.cluster.look_at(u64::MAX);
        run(&mut c, &format!("analyze {name}"));
        let whole = all(&mut c);
        assert!(whole[0] > rows / 100, "{whole:?}");
        near(made[0], whole[0], "a table with its first index");
        near(made[1], whole[1], "an index as it is made");
        near(made[2], whole[2], "an index with two entries for each row");
    }
    c.cluster.look_at(3_000);
    for (name, rows) in [("small", 1_000), ("large", 12_000)] {
        let exact = pages(&mut c, name);
        run(&mut c, &format!("analyze {name}"));
        let told = pages(&mut c, name);
        near(told, exact, "ANALYZE");
        // The planner multiplies the rows of a page by the pages there are now.
        let plan = run(&mut c, &format!("explain select * from {name}"));
        assert!(plan.contains(&format!("rows={rows} ")), "{plan}");
        run(&mut c, &format!("create index {name}_c on {name} (b, a)"));
        near(pages(&mut c, name), told, "a table with another index");
    }
}

/// A key `WITHOUT OVERLAPS` is not made over rows with an empty value, also those that a null keeps out of the key. The
/// answers are those of the reference.
#[test]
fn a_key_without_overlaps_is_not_made_over_an_empty_value() {
    let mut c = Client::new();
    let mut run = |text: &str, wanted: &str| {
        let said = c.send(text);
        assert!(said.contains(wanted), "{text}: {said}");
    };
    run("create table w (a int4range, r int4range, m int4multirange)", "CREATE TABLE");
    let rows = "(null, 'empty', '{}'), ('[1,2)', '[1,3)', '{[1,3)}'), ('[1,2)', null, null)";
    run(&format!("insert into w values {rows}"), "INSERT 0 3");
    for column in ["r", "m"] {
        let error =
            format!("empty WITHOUT OVERLAPS value found in column \"{column}\" in relation \"w\"");
        run(&format!("alter table w add unique (a, {column} without overlaps)"), &error);
    }
    run("update w set r = '[1,2)', m = '{[1,2)}' where a is null", "UPDATE 1");
    for column in ["r", "m"] {
        run(&format!("alter table w add unique (a, {column} without overlaps)"), "ALTER TABLE");
    }
}

/// As `reindex_catalog` of the reference: what is looked for by its name is found once the indexes are made again, also by
/// other sessions and by a node that starts with nothing in its memory.
#[test]
fn the_indexes_of_the_catalogs_are_made_again() {
    let mut c = Client::new();
    c.send("create schema s; create table s.t (a int); insert into s.t values (7)");
    c.send("create function s.f(int) returns int language sql as 'select $1 + 1'");
    c.send("create type s.e as enum ('x'); create role r");
    let by_name = c.send(
        "select distinct i.indexrelid::regclass from pg_index i \
         join pg_class r on r.oid = i.indrelid and r.relnamespace = 'pg_catalog'::regnamespace \
         join pg_attribute a on a.attrelid = i.indexrelid and a.atttypid = 'name'::regtype \
         or a.attrelid = r.oid and a.attnum = any (i.indkey) and a.atttypid = 'name'::regtype",
    );
    let indexes: Vec<&str> = by_name.lines().filter(|l| l.ends_with("_index")).collect();
    for known in ["pg_class_relname_nsp_index", "pg_authid_rolname_index", "pg_am_name_index"] {
        assert!(indexes.contains(&known), "{known}: {by_name}");
    }
    let used = "select f(a), 'x'::s.e, 'r'::regrole, 's'::regnamespace, count(*) from s.t \
                where a operator(pg_catalog.=) 7 group by a";
    let look = |c: &mut Client, after: &str| {
        c.send("set search_path = s");
        let found = c.send(used);
        assert!(found.contains("\n8|x|r|s|1\n"), "{after}: {found}");
    };
    for index in &indexes {
        assert_eq!(c.send(&format!("reindex index {index}")), "[REINDEX]\n", "{index}");
        look(&mut c.another(), index);
    }
    for table in ["pg_class", "pg_index", "pg_operator", "pg_database"] {
        assert_eq!(c.send(&format!("reindex table {table}")), "[REINDEX]\n", "{table}");
    }
    look(&mut c, "the same session");
    look(&mut c.another(), "another session");
    look(&mut c.elsewhere(), "a node that starts");
}

/// The counts are those of a server of the reference.
#[test]
fn a_table_emptied_at_commit_is_known_as_it_was_counted() {
    let mut c = Client::new();
    c.send("create temp table a (x int) on commit delete rows");
    c.send("create temp table b (x int) on commit delete rows; create index on b (x)");
    c.send("create temp table never (x int) on commit delete rows; create index on never (x)");
    c.send("begin; insert into a select generate_series(1, 5)");
    c.send("insert into b select generate_series(1, 5); analyze a; analyze b; commit");
    let counted = c.send(
        "select relname, reltuples from pg_class \
         where oid in ('a'::regclass, 'b'::regclass, 'b_x_idx'::regclass, 'never'::regclass) \
         order by relname",
    );
    let wanted = "relname|reltuples\na|5\nb|0\nb_x_idx|0\nnever|-1\n[SELECT 4]\n";
    assert_eq!(counted, wanted);
    assert_eq!(c.send("select count(*) from b"), "count\n0\n[SELECT 1]\n");
}

/// The commands and the errors are those of `tid` of the reference.
#[test]
fn a_table_without_rows_has_no_places() {
    let mut c = Client::new();
    let mut run = |text: &str, wanted: &str| {
        let said = c.send(text);
        assert!(said.contains(wanted), "{text}: {said}");
    };
    run("create table t (a int)", "CREATE TABLE");
    run("create view v as select ctid, a from t", "CREATE VIEW");
    run("create materialized view m as select a from t", "0");
    run("select currtid2('v'::text, '(0,1)'::tid)", "tid (0, 1) is not valid for relation \"t\"");
    run("select currtid2('m'::text, '(0,1)'::tid)", "tid (0, 1) is not valid for relation \"m\"");
    run("insert into t values (1)", "INSERT 0 1");
    run("refresh materialized view m", "REFRESH");
    for name in ["t", "v", "m"] {
        run(&format!("select currtid2('{name}'::text, '(0,1)'::tid)"), "\n(0,1)\n");
    }
    run("select currtid2('t'::text, '(0,0)'::tid)", "tid (0, 0) is not valid for relation \"t\"");
    run("create sequence q", "CREATE SEQUENCE");
    run("select currtid2('q'::text, '(0,1)'::tid)", "\n(0,1)\n");
}

/// As `vacuum-skip-locked` of the reference: the partitions of a table that is not skipped are waited for.
#[test]
fn the_rows_of_a_partitioned_table_are_read_once_nobody_has_its_partitions() {
    let mut c = Client::new();
    c.send("create table p (a int) partition by list (a)");
    c.send("create table p1 partition of p for values in (1)");
    c.send("create table p2 partition of p for values in (2)");
    let mut other = c.another();
    c.send("begin");
    c.send("lock p1 in access exclusive mode");
    other.send("set lock_timeout = 50");
    for text in ["analyze (skip_locked) p", "vacuum (analyze, skip_locked) p"] {
        let said = other.send(text);
        assert!(said.contains("canceling statement due to lock timeout"), "{text}: {said}");
    }
    c.send("commit");
    assert_eq!(other.send("analyze (skip_locked) p"), "[ANALYZE]\n");
}

/// A temporary table takes about what another one of the same rows does.
#[test]
fn a_temporary_table_is_not_measured_by_its_memory() {
    let mut c = Client::new();
    let mut size = |kind: &str| -> u64 {
        c.send(&format!("create {kind} table t (f1 int)"));
        c.send("insert into t select generate_series(1, 10000)");
        let said = c.send("select pg_relation_size('t')");
        c.send("drop table t");
        said.lines().nth(1).and_then(|n| n.parse().ok()).expect("a size")
    };
    let (own, shared) = (size("temp"), size(""));
    assert!(own.abs_diff(shared) * 10 <= shared, "{own} and {shared}");
}

const SIZES: &str = "select relname, relpages > 0 as p, reltuples from pg_class where relname like 'tt%' order by 1";

fn sizes(c: &mut Client) -> String {
    let answer = c.send(SIZES);
    answer.strip_prefix("relname|p|reltuples\n").unwrap_or(&answer).to_owned()
}

/// `TRUNCATE` counts the indexes of a table of the transaction again, and forgets the size of one that was there before it.
#[test]
fn what_is_known_of_the_size_of_an_emptied_table() {
    let mut c = Client::new();
    let fill = "insert into tt select g, g from generate_series(1, 100) g";
    let full = "tt|t|100\ntt_b|t|100\ntt_pkey|t|100\n[SELECT 3]\n";
    c.send("begin; create table tt (a int primary key, b int); create index tt_b on tt (b)");
    c.send(&format!("{fill}; analyze tt"));
    assert_eq!(sizes(&mut c), full);
    c.send("truncate tt");
    let counted = "tt|f|0\ntt_b|f|0\ntt_pkey|f|0\n[SELECT 3]\n";
    assert_eq!(sizes(&mut c), counted);
    c.send(&format!("{fill}; analyze tt; savepoint s; truncate tt"));
    let forgotten = "tt|f|-1\ntt_b|f|-1\ntt_pkey|f|-1\n[SELECT 3]\n";
    assert_eq!(sizes(&mut c), forgotten);
    c.send("rollback to s");
    assert_eq!(sizes(&mut c), full);
    c.send("release s; truncate tt");
    assert_eq!(sizes(&mut c), counted);
    c.send(&format!("{fill}; analyze tt; commit; truncate tt"));
    assert_eq!(sizes(&mut c), forgotten);
}

/// A table without indexes that is new in the transaction keeps what was known of it.
#[test]
fn a_new_table_without_indexes_keeps_its_count_when_it_is_emptied() {
    let mut c = Client::new();
    c.send(
        "begin; create table tt (a int); insert into tt values (1), (2); analyze tt; truncate tt",
    );
    assert_eq!(sizes(&mut c), "tt|t|2\n[SELECT 1]\n");
}
