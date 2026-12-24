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
