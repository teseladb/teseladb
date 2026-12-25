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
