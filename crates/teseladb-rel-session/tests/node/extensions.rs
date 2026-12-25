//! What a new database has besides the first rows, and the extensions a client makes in it.

use teseladb_rel_catalog::bootstrap::initial;
use teseladb_rel_catalog::forms::{Form, PgClass, PgExtension, PgProc, PgRewrite, PgType};
use teseladb_rel_core::ids::pg_class;
use teseladb_rel_core::{Oid, Row};

use crate::cluster::TestCluster;
use crate::core::{Mute, core};
use crate::statements::Client;

fn check(c: &mut Client, text: &str, answer: &str) {
    assert_eq!(c.send(text), answer, "{text}");
}

#[test]
fn a_new_database_has_its_language() {
    let c = &mut Client::new();
    check(
        c,
        "create function more(a int) returns int language plpgsql as \
         $$ begin for i in 1..3 loop a := a + i; end loop; return a; end $$",
        "[CREATE FUNCTION]\n",
    );
    check(c, "select more(1)", "more\n7\n[SELECT 1]\n");
    check(c, "do $$ begin raise notice 'here'; end $$", "NOTICE: here\n[DO]\n");
    check(
        c,
        "select extname, extversion, extnamespace::regnamespace, obj_description(oid) \
         from pg_extension",
        "extname|extversion|extnamespace|obj_description\n\
         plpgsql|1.0|pg_catalog|PL/pgSQL procedural language\n[SELECT 1]\n",
    );
    check(c, "create extension plpgsql", "ERROR: extension \"plpgsql\" already exists\n");
    check(
        c,
        "select tablename from pg_tables where schemaname = 'information_schema' order by 1",
        "tablename\nsql_features\nsql_implementation_info\nsql_parts\nsql_sizing\n[SELECT 4]\n",
    );
}

#[test]
fn a_new_database_has_its_collations_and_its_text_search() {
    let c = &mut Client::new();
    let collation = "select 'b' < 'A' collate \"en-US-x-icu\" as less";
    check(c, collation, "less\nf\n[SELECT 1]\n");
    let words = "select to_tsvector('english', 'The cats') as words";
    check(c, words, "words\n'cat':2\n[SELECT 1]\n");
    check(c, "select count(*) as n from pg_ts_config", "n\n32\n[SELECT 1]\n");
    let locks = "select count(*) > 0 as some from pg_locks";
    check(c, locks, "some\nt\n[SELECT 1]\n");
    check(c, "select count(*) > 0 as some from pg_stat_activity", "some\nt\n[SELECT 1]\n");
}

#[test]
fn the_first_rows_are_always_the_same() {
    let (cluster, initial) = (TestCluster::new(), initial().expect("the catalogs"));
    let one = core(&cluster, &initial).seed(&initial, Mute::new()).expect("the rows");
    let two = core(&cluster, &initial).seed(&initial, Mute::numbered(9)).expect("the rows");
    assert_eq!(one.len(), two.len());
    let identified = [
        PgClass::CATALOG,
        PgProc::CATALOG,
        PgType::CATALOG,
        PgRewrite::CATALOG,
        PgExtension::CATALOG,
    ];
    for ((rel, rows), (_, others)) in one.iter().zip(&two) {
        assert!(rows == others, "the rows of {}", rel.name);
        if identified.contains(&rel.oid) {
            let last = rows.iter().map(|row| row.oid(1).expect("its oid")).max();
            assert!(last.expect("a row") < Oid::FIRST_NORMAL, "{}", rel.name);
        }
    }
    let of = |catalog| &one.iter().find(|(rel, _)| rel.oid == catalog).expect("a catalog").1;
    assert_eq!(of(PgExtension::CATALOG).len(), 1);
    let is_view = |row: &&Row| PgClass::of(row).expect("a class").relkind == pg_class::RELKIND_VIEW;
    assert!(of(PgClass::CATALOG).iter().filter(is_view).count() > 100);
}

#[test]
fn a_client_makes_an_extension() {
    let c = &mut Client::new();
    check(c, "create extension citext", "[CREATE EXTENSION]\n");
    check(c, "select 'ABC'::citext = 'abc'::citext as same", "same\nt\n[SELECT 1]\n");
    check(c, "create table words (word citext primary key)", "[CREATE TABLE]\n");
    check(c, "insert into words values ('One'), ('two')", "[INSERT 0 2]\n");
    check(c, "select word from words where word = 'ONE'", "word\nOne\n[SELECT 1]\n");
    check(
        c,
        "insert into words values ('TWO')",
        "ERROR: duplicate key value violates unique constraint \"words_pkey\" \
         (Key (word)=(TWO) already exists.)\n",
    );
    check(c, "drop table words", "[DROP TABLE]\n");
    check(c, "drop extension citext", "[DROP EXTENSION]\n");
    check(c, "select 'a'::citext", "ERROR: type \"citext\" does not exist\n");
}

#[test]
fn the_type_of_an_extension_has_subscripts() {
    let c = &mut Client::new();
    check(c, "create extension hstore", "[CREATE EXTENSION]\n");
    check(c, "create table kept (h hstore)", "[CREATE TABLE]\n");
    check(c, "insert into kept values ('a=>1, b=>2'), (null)", "[INSERT 0 2]\n");
    let read = "select h['a'] as a, h['x'] is null as x from kept";
    check(c, read, "a|x\n1|t\nnull|t\n[SELECT 2]\n");
    let two = "ERROR: hstore allows only one subscript\n";
    check(c, "select h['a']['b'] from kept", two);
    check(c, "update kept set h['a'] = h['b'], h['c'] = 'new'", "[UPDATE 2]\n");
    let all = "a|c\n2|new\nnull|new\n[SELECT 2]\n";
    check(c, "select h['a'] as a, h['c'] as c from kept", all);
    let none = "ERROR: hstore subscript in assignment must not be null\n";
    check(c, "update kept set h[null] = 'a'", none);
    let block = "do $$ declare h hstore; begin h['a'] := 'b'; raise notice '%', h; end $$";
    check(c, block, "NOTICE: \"a\"=>\"b\"\n[DO]\n");
}

/// The estimate of an operator of an extension is that of the operator of the server that it is like.
#[test]
fn the_operators_of_an_extension_borrow_an_estimate() {
    let c = &mut Client::new();
    check(c, "create extension intarray", "[CREATE EXTENSION]\n");
    let make =
        "create table sets as select array[i % 10, i % 7] as a from generate_series(1, 700) i";
    check(c, make, "[SELECT 700]\n");
    check(c, "analyze sets", "[ANALYZE]\n");
    for (condition, count) in [("a && '{8, 9}'", 140), ("a @> '{3, 5}'", 20), ("a <@ '{1, 2}'", 40)]
    {
        let text = format!("select count(*) as n from sets where {condition}");
        check(c, &text, &format!("n\n{count}\n[SELECT 1]\n"));
    }
}

#[test]
fn the_statements_of_every_session_are_counted_together() {
    let c = &mut Client::with(&[("shared_preload_libraries", "pg_stat_statements")]);
    check(c, "create extension pg_stat_statements", "[CREATE EXTENSION]\n");
    let reset = "select pg_stat_statements_reset() is not null as t";
    check(c, reset, "t\nt\n[SELECT 1]\n");
    let other = &mut c.another();
    check(c, "select 1 as n", "n\n1\n[SELECT 1]\n");
    check(other, "select 2 as n", "n\n2\n[SELECT 1]\n");
    check(other, "select 3 as n", "n\n3\n[SELECT 1]\n");
    let read = "select calls, rows, query from pg_stat_statements order by query collate \"C\"";
    // The one that reads is not there: it did not end yet.
    let all = format!("calls|rows|query\n3|3|select $1 as n\n1|1|{reset}\n[SELECT 2]\n");
    check(c, read, &all);
    check(c, reset, "t\nt\n[SELECT 1]\n");
    let left = "select count(*) as n from pg_stat_statements where query like '%as n'";
    check(c, left, "n\n0\n[SELECT 1]\n");
    let none = &mut Client::new();
    check(none, "create extension pg_stat_statements", "[CREATE EXTENSION]\n");
    // The row was described before the function ran.
    let message = "t\nERROR: pg_stat_statements must be loaded via \"shared_preload_libraries\"\n";
    check(none, reset, message);
}

#[test]
fn a_statement_that_is_followed_says_what_it_did() {
    let c = &mut Client::with(&[("shared_preload_libraries", "pg_stat_statements")]);
    let made = [
        ("create table f (a int)", "[CREATE TABLE]\n"),
        ("insert into f select generate_series(1, 3)", "[INSERT 0 3]\n"),
        (
            "explain (analyze, costs off, summary off, timing off, buffers off) select 1",
            "QUERY PLAN\nResult (actual rows=1.00 loops=1)\n[EXPLAIN]\n",
        ),
        ("begin", "[BEGIN]\n"),
        ("declare c cursor for select * from f", "[DECLARE CURSOR]\n"),
        ("fetch 2 from c", "a\n1\n2\n[FETCH 2]\n"),
        ("delete from f where current of c", "[DELETE 1]\n"),
        ("commit", "[COMMIT]\n"),
        ("select * from f", "a\n1\n3\n[SELECT 2]\n"),
        ("create extension pg_stat_statements", "[CREATE EXTENSION]\n"),
        ("set pg_stat_statements.track = 'all'", "[SET]\n"),
        ("begin", "[BEGIN]\n"),
        ("declare c cursor for select * from f", "[DECLARE CURSOR]\n"),
        ("fetch 1 from c", "a\n1\n[FETCH 1]\n"),
        ("close c", "[CLOSE CURSOR]\n"),
        ("commit", "[COMMIT]\n"),
        // The query of a cursor has the text of the whole command.
        (
            "select calls, rows, query from pg_stat_statements where not toplevel",
            "calls|rows|query\n1|1|declare c cursor for select * from f\n[SELECT 1]\n",
        ),
    ];
    for (text, answer) in made {
        check(c, text, answer);
    }
}

#[test]
fn what_a_function_runs_is_counted_and_what_it_only_evaluates_is_not() {
    let c = &mut Client::with(&[("shared_preload_libraries", "pg_stat_statements")]);
    let shows = "SHOW pg_stat_statements.track; show pg_stat_statements.track; SHOW pg_stat_statements.track_utility";
    for (text, tag) in [
        ("create extension pg_stat_statements".to_owned(), "CREATE EXTENSION"),
        (format!("create procedure shows() language sql as $$ {shows}; $$"), "CREATE PROCEDURE"),
        (
            "create function next(a int) returns int language plpgsql as $$ \
             declare b int; begin b := a + 1; return b; end $$"
                .to_owned(),
            "CREATE FUNCTION",
        ),
        ("set pg_stat_statements.track = 'all'".to_owned(), "SET"),
    ] {
        check(c, &text, &format!("[{tag}]\n"));
    }
    let reset = "select pg_stat_statements_reset() is not null as t";
    let read = "select toplevel, calls, query from pg_stat_statements \
                where query not like '%pg_stat_statements_reset%' order by query collate \"C\"";
    check(c, reset, "t\nt\n[SELECT 1]\n");
    check(c, "call shows()", "[CALL]\n");
    let rows = "f|2|SHOW pg_stat_statements.track\n\
                f|1|SHOW pg_stat_statements.track_utility\nt|1|call shows()\n";
    check(c, read, &format!("toplevel|calls|query\n{rows}[SELECT 3]\n"));
    check(c, reset, "t\nt\n[SELECT 1]\n");
    check(c, "select next(1) as n", "n\n2\n[SELECT 1]\n");
    check(c, read, "toplevel|calls|query\nt|1|select next($1) as n\n[SELECT 1]\n");
}

/// A client that counts all the statements, also those inside others, and their plans.
fn counting() -> Client {
    let mut c = Client::with(&[("shared_preload_libraries", "pg_stat_statements")]);
    check(&mut c, "create extension pg_stat_statements", "[CREATE EXTENSION]\n");
    check(&mut c, "set pg_stat_statements.track = 'all'", "[SET]\n");
    check(&mut c, "set pg_stat_statements.track_planning = on", "[SET]\n");
    c
}

#[test]
fn a_function_in_sql_is_planned_for_its_arguments_five_times() {
    let c = &mut counting();
    let body = "select (i + 1.0)::int as made limit 1";
    let text = format!("create function next(i int) returns int language sql as $$ {body} $$");
    check(c, &text, "[CREATE FUNCTION]\n");
    let read = "select plans, calls, generic_plan_calls as generic, custom_plan_calls as custom \
                from pg_stat_statements where query like '%as made%' and not toplevel";
    let head = "plans|calls|generic|custom\n";
    check(c, "select next(1), next(2)", "next|next\n2|3\n[SELECT 1]\n");
    check(c, read, &format!("{head}2|2|0|2\n[SELECT 1]\n"));
    let rest = "select next(3) + next(4) + next(5) + next(6) + next(7) as n";
    check(c, rest, "n\n30\n[SELECT 1]\n");
    check(c, read, &format!("{head}6|7|2|5\n[SELECT 1]\n"));
}

#[test]
fn the_query_that_fills_a_new_table_is_counted() {
    let c = &mut counting();
    check(c, "create temporary table made as select 1;", "[SELECT 1]\n");
    check(
        c,
        "create temporary table empty as select 'a'::text with no data",
        "[CREATE TABLE AS]\n",
    );
    let read = "select toplevel, plans, calls, rows, query from pg_stat_statements \
                where query like 'create temporary%' order by query collate \"C\", toplevel";
    // The one inside has the text of the whole message.
    let rows = "t|0|1|1|create temporary table made as select $1\n\
                f|1|1|1|create temporary table made as select $1;\n";
    let empty = "t|0|1|0|create temporary table empty as select $1::text with no data\n";
    let head = "toplevel|plans|calls|rows|query\n";
    check(c, read, &format!("{head}{empty}{rows}[SELECT 3]\n"));
}

#[test]
fn a_new_database_has_the_bodies_of_its_functions() {
    let c = &mut Client::new();
    let left = "select count(*) as n from pg_proc where prosrc like 'see %'";
    check(c, left, "n\n0\n[SELECT 1]\n");
    check(
        c,
        "select obj_description('pg_type'::regclass) as a, col_description('pg_type'::regclass, 1) as b",
        "a|b\nnull|null\n[SELECT 1]\n",
    );
}

#[test]
fn a_table_becomes_a_partition_of_another() {
    let c = &mut Client::new();
    let kinds = [
        ("range (a)", "from (0) to (10)", "from (5) to (20)", "a >= 0) AND (a < 10"),
        ("range (a)", "from (minvalue) to (10)", "from (9) to (maxvalue)", "a < 10"),
        ("list (a)", "in (1, 2)", "in (2, 3)", "a = ANY (ARRAY[1, 2])"),
        (
            "hash (a)",
            "with (modulus 1, remainder 0)",
            "with (modulus 2, remainder 1)",
            "satisfies_hash_partition",
        ),
    ];
    for (key, bound, taken, constraint) in kinds {
        check(
            c,
            &format!("create table whole (a int, b text) partition by {key}"),
            "[CREATE TABLE]\n",
        );
        for table in ["one", "two"] {
            check(c, &format!("create table {table} (a int, b text)"), "[CREATE TABLE]\n");
        }
        check(c, "insert into one values (1, 'x')", "[INSERT 0 1]\n");
        let attach = format!("alter table whole attach partition one for values {bound}");
        check(c, &attach, "[ALTER TABLE]\n");
        let written = c.send(
            "select pg_get_expr(relpartbound, oid) as b, pg_get_partition_constraintdef(oid) as c \
             from pg_class where relname = 'one'",
        );
        let written = written.lines().nth(1).unwrap().to_owned();
        let (kept, of_rows) = written.split_once('|').unwrap();
        assert_eq!(kept.to_lowercase(), format!("for values {bound}"));
        assert!(of_rows.contains(constraint), "{of_rows}");
        check(c, "insert into whole values (2, 'y')", "[INSERT 0 1]\n");
        check(c, "select * from one order by a", "a|b\n1|x\n2|y\n[SELECT 2]\n");
        check(
            c,
            &format!("alter table whole attach partition two for values {taken}"),
            "ERROR: partition \"two\" would overlap partition \"one\"\n",
        );
        check(c, "drop table whole, two", "[DROP TABLE]\n");
    }
}

#[test]
fn an_index_by_space_says_whether_it_gives_its_values_back() {
    let c = &mut Client::new();
    check(c, "create table places (at point, name text)", "[CREATE TABLE]\n");
    check(c, "create index by_at on places using spgist (at)", "[CREATE INDEX]\n");
    check(c, "create index by_name on places using spgist (name)", "[CREATE INDEX]\n");
    check(
        c,
        "select pg_index_column_has_property('by_at'::regclass, 1, 'returnable') as a, \
         pg_index_column_has_property('by_name'::regclass, 1, 'returnable') as b",
        "a|b\nt|t\n[SELECT 1]\n",
    );
}

#[test]
fn a_partition_leaves_while_others_read() {
    let c = &mut Client::new();
    let made = [
        ("create table m (a int, b text) partition by range (a)", "[CREATE TABLE]\n"),
        ("create table m1 partition of m for values from (0) to (10)", "[CREATE TABLE]\n"),
        ("create table m2 partition of m for values from (10) to (20)", "[CREATE TABLE]\n"),
        ("insert into m values (1, 'x'), (11, 'y')", "[INSERT 0 2]\n"),
        ("alter table m detach partition m1 concurrently", "[ALTER TABLE]\n"),
        ("select * from m", "a|b\n11|y\n[SELECT 1]\n"),
        ("select * from m1", "a|b\n1|x\n[SELECT 1]\n"),
        (
            "select relispartition, relpartbound is null as free from pg_class where relname = 'm1'",
            "relispartition|free\nf|t\n[SELECT 1]\n",
        ),
        (
            "alter table m detach partition m1 finalize",
            "ERROR: relation \"m1\" is not a partition of relation \"m\"\n",
        ),
        ("create table md partition of m default", "[CREATE TABLE]\n"),
        (
            "alter table m detach partition m2 concurrently",
            "ERROR: cannot detach partitions concurrently when a default partition exists\n",
        ),
    ];
    for (text, answer) in made {
        check(c, text, answer);
    }
}

#[test]
fn a_variable_that_nobody_wrote_is_read_as_it_starts() {
    let mut c = Client::new();
    // That of the language of the cluster is written when it is created.
    assert_eq!(c.send("select to_tsvector('the cats') as words"), "words\n'cat':2\n[SELECT 1]\n");
    let from = "select setting, source, boot_val, reset_val from pg_settings where name = 'default_text_search_config'";
    assert_eq!(
        c.send(from),
        "setting|source|boot_val|reset_val\npg_catalog.english|configuration file|pg_catalog.simple|pg_catalog.english\n[SELECT 1]\n"
    );
    // Each one is read as it is shown.
    let shown = [
        ("default_text_search_config", "pg_catalog.english"),
        ("default_table_access_method", "heap"),
        ("wal_level", "replica"),
        ("work_mem", "4096"),
        ("xmloption", "content"),
        ("search_path", "\"$user\", public"),
    ];
    for (name, value) in shown {
        assert_eq!(c.session.guc.get(name), Some(value), "{name}");
    }
    assert_eq!(
        c.send("set default_text_search_config = no_such_config"),
        "ERROR: invalid value for parameter \"default_text_search_config\": \"no_such_config\"\n"
    );
    c.send("set default_text_search_config = 'simple'");
    assert_eq!(
        c.send("show default_text_search_config"),
        "default_text_search_config\npg_catalog.simple\n[SHOW]\n"
    );
    assert_eq!(c.send("select to_tsvector('cats') as words"), "words\n'cats':1\n[SELECT 1]\n");
    c.send("reset default_text_search_config");
    assert_eq!(c.send("select to_tsvector('cats') as words"), "words\n'cat':1\n[SELECT 1]\n");
}

/// The class of an index says which values it does not take when the row is written, and not when its trees are made.
#[test]
fn a_class_refuses_a_value_when_its_row_is_written() {
    let c = &mut Client::new();
    check(c, "create extension intarray", "[CREATE EXTENSION]\n");
    check(c, "create table t (id int, a int[])", "[CREATE TABLE]\n");
    check(c, "create index on t using gist (a gist__int_ops) where id > 0", "[CREATE INDEX]\n");
    let array = |n: i32| format!("array(select x from generate_series(1, {n}) x)");
    let refused = |c: &mut Client, text: &str, count: i32| {
        let answer = c.send(text);
        let error = format!(
            "ERROR: input array is too big (199 maximum allowed, {count} current), use gist__intbig_ops opclass instead"
        );
        assert!(answer.starts_with(&error), "{text}: {answer}");
    };
    refused(c, &format!("insert into t select 1, {}", array(1001)), 1001);
    check(c, "insert into t values (2, '{1,2}'), (3, null)", "[INSERT 0 2]\n");
    refused(c, &format!("update t set a = {}", array(300)), 300);
    check(c, "select id from t where a @> '{2}' and id > 0", "id\n2\n[SELECT 1]\n");
    // A row that is not in the index can have it, and it can be taken away.
    check(c, &format!("insert into t select -1, {}", array(1001)), "[INSERT 0 1]\n");
    refused(c, "update t set id = 1 where id = -1", 1001);
    check(c, "delete from t", "[DELETE 3]\n");
}

/// The sizes and the messages are those of the reference.
#[test]
fn a_tree_refuses_an_entry_larger_than_a_page() {
    let c = &mut Client::new();
    check(
        c,
        "create function noise(n int) returns text language sql immutable as $$select string_agg(chr(33 + \
         (get_byte(sha256(i::text::bytea), 0) % 90)), '' order by i) from generate_series(1, n) i$$",
        "[CREATE FUNCTION]\n",
    );
    check(
        c,
        "create type textrange as range (subtype = text, collation = \"C\")",
        "[CREATE TYPE]\n",
    );
    check(c, "create table r (r textrange, extra text)", "[CREATE TABLE]\n");
    let refused = |c: &mut Client, text: &str, message: &str| {
        let answer = c.send(text);
        assert!(answer.starts_with(&format!("ERROR: {message}")), "{text}: {answer}");
    };
    let one = |n: i32| format!("insert into r select textrange(noise({n}), null)");
    let of_header = "index row requires 8224 bytes, maximum size is 8191";
    check(c, "create index r_gist on r using gist (r)", "[CREATE INDEX]\n");
    check(c, &one(8100), "[INSERT 0 1]\n");
    refused(c, &one(8128), "index row size 8152 exceeds maximum 8152 for index \"r_gist\"");
    refused(c, &one(8160), "index row size 8184 exceeds maximum 8152 for index \"r_gist\"");
    refused(c, &one(8200), of_header);
    check(c, "drop index r_gist", "[DROP INDEX]\n");
    check(c, "create index r_two on r using gist (r) include (extra)", "[CREATE INDEX]\n");
    refused(
        c,
        "insert into r select textrange(noise(200), null), noise(8160)",
        "index row requires 8392 bytes, maximum size is 8191",
    );
    check(c, "drop index r_two", "[DROP INDEX]\n");
    check(c, "create index r_spg on r using spgist (r)", "[CREATE INDEX]\n");
    refused(c, &one(8128), "index row size 8160 exceeds maximum 8156 for index \"r_spg\"");
    let long = "insert into r select textrange(repeat('x', 100000), null)";
    refused(c, long, "index row size 100032 exceeds maximum 8156 for index \"r_spg\"");
    check(c, "drop index r_spg", "[DROP INDEX]\n");
    check(c, "create index r_inc on r using spgist (r) include (extra)", "[CREATE INDEX]\n");
    refused(
        c,
        "insert into r select null, noise(8200)",
        "index row size 8224 exceeds maximum 8156 for index \"r_inc\"",
    );
    check(c, "insert into r select null, noise(8130)", "[INSERT 0 1]\n");
    check(c, "drop index r_inc", "[DROP INDEX]\n");
    // Making the index refuses the same rows.
    check(c, &one(8200), "[INSERT 0 1]\n");
    refused(c, "create index r_gist on r using gist (r)", of_header);
    let size = "index row size 8232 exceeds maximum 8156 for index \"r_spg\"";
    refused(c, "create index r_spg on r using spgist (r)", size);
    // A text becomes shorter on its way down.
    check(c, "create table w (t text)", "[CREATE TABLE]\n");
    check(c, "create index on w using spgist (t)", "[CREATE INDEX]\n");
    check(c, "insert into w values (noise(9000)), (noise(20000))", "[INSERT 0 2]\n");
}
