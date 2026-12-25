//! The triggers of the commands, from the statement that makes them to what they hear. The answers are those of the
//! reference for the same statements.

use crate::statements::Client;

const MADE: [&str; 8] = [
    "create extension if not exists plpgsql",
    "create table t (a int)",
    "create function heard() returns event_trigger language plpgsql as $$ begin raise notice '% %', tg_event, tg_tag; end $$",
    "create function did() returns event_trigger language plpgsql as $$ declare r record; begin
        for r in select * from pg_event_trigger_ddl_commands() loop
            raise notice '% % %', tg_event, r.command_tag, r.object_type; end loop; end $$",
    "create function rewrites() returns event_trigger language plpgsql as $$ begin raise notice '% % %', tg_tag,
        pg_event_trigger_table_rewrite_oid()::regclass, pg_event_trigger_table_rewrite_reason(); end $$",
    "create event trigger a on ddl_command_start execute function heard()",
    "create event trigger b on ddl_command_end execute function did()",
    "create event trigger c on table_rewrite execute function rewrites()",
];

#[test]
fn the_commands_are_heard_before_and_after() {
    let mut c = Client::new();
    for text in MADE {
        let told = c.send(text);
        assert!(told.ends_with("]\n") && told.contains("[CREATE "), "{text}: {told}");
    }
    let mut check = |text: &str, heard: &[&str], tag: &str| {
        let heard: String = heard.iter().map(|line| format!("NOTICE: {line}\n")).collect();
        assert_eq!(c.send(text), format!("{heard}[{tag}]\n"), "{text}");
    };
    // Its steps are not commands: each one is told of once.
    check(
        "create table u (a serial primary key)",
        &[
            "ddl_command_start CREATE TABLE",
            "ddl_command_end CREATE SEQUENCE sequence",
            "ddl_command_end CREATE TABLE table",
            "ddl_command_end CREATE INDEX index",
            "ddl_command_end ALTER SEQUENCE sequence",
        ],
        "CREATE TABLE",
    );
    check(
        "alter table t alter a type text",
        &["ddl_command_start ALTER TABLE", "ALTER TABLE t 4", "ddl_command_end ALTER TABLE table"],
        "ALTER TABLE",
    );
    check(
        "grant select on t to public",
        &["ddl_command_start GRANT", "ddl_command_end GRANT TABLE"],
        "GRANT",
    );
    check("prepare p as select 1", &[], "PREPARE");
    check("truncate t", &[], "TRUNCATE TABLE");
    check(
        "create table w as select 1 as one",
        &["ddl_command_start CREATE TABLE AS", "ddl_command_end CREATE TABLE AS table"],
        "SELECT 1",
    );
    check(
        "do $$ begin create table x (a int); end $$",
        &["ddl_command_start CREATE TABLE", "ddl_command_end CREATE TABLE table"],
        "DO",
    );
}

#[test]
fn what_a_command_drops_is_heard() {
    let mut c = Client::new();
    for text in [
        "create function gone() returns event_trigger language plpgsql as $$ declare r record; begin
            for r in select * from pg_event_trigger_dropped_objects() loop
                raise notice '% % % % % %', r.object_type, r.object_name, r.object_identity, r.original, r.normal,
                    r.is_temporary; end loop; end $$",
        "create table t (a serial primary key, b text default 'x' check (b <> ''))",
        "create view v as select b from t",
        "create event trigger d on sql_drop execute function gone()",
        "create schema s create table q (a int)",
        "create temp table tt (a int)",
        "create type c as (a int)",
    ] {
        let told = c.send(text);
        assert!(told.ends_with("]\n") && told.contains("[CREATE "), "{text}: {told}");
    }
    let mut check = |text: &str, heard: &[&str], tag: &str| {
        let heard: String = heard.iter().map(|line| format!("NOTICE: {line}\n")).collect();
        assert_eq!(c.send(text), format!("{heard}[{tag}]\n"), "{text}");
    };
    check(
        "alter table t drop column b cascade",
        &[
            "drop cascades to view v",
            "table column <NULL> public.t.b t f f",
            "default value <NULL> for public.t.b f f f",
            "table constraint <NULL> t_b_check on public.t f t f",
            "view v public.v f t f",
            "type v public.v f f f",
            "type _v public.v[] f f f",
            "rule <NULL> \"_RETURN\" on public.v f t f",
        ],
        "ALTER TABLE",
    );
    check(
        "drop table t",
        &[
            "table t public.t t f f",
            "sequence t_a_seq public.t_a_seq f f f",
            "type t public.t f f f",
            "type _t public.t[] f f f",
            "default value <NULL> for public.t.a f t f",
            "table constraint <NULL> t_a_not_null on public.t f f f",
            "table constraint <NULL> t_pkey on public.t f f f",
            "index t_pkey public.t_pkey f f f",
        ],
        "DROP TABLE",
    );
    check(
        "drop schema s cascade",
        &[
            "drop cascades to table s.q",
            "schema s s t f f",
            "table q s.q f t f",
            "type q s.q f f f",
            "type _q s.q[] f f f",
        ],
        "DROP SCHEMA",
    );
    check(
        "drop table tt",
        &["table tt pg_temp.tt t f t", "type tt pg_temp.tt f f t", "type _tt pg_temp.tt[] f f t"],
        "DROP TABLE",
    );
    check(
        "drop type c",
        &["type c public.c t f f", "composite type c public.c f f f", "type _c public.c[] f f f"],
        "DROP TYPE",
    );
}

#[test]
fn a_change_is_told_as_the_reference_does() {
    let mut c = Client::new();
    for text in MADE {
        let told = c.send(text);
        assert!(told.ends_with("]\n") && told.contains("[CREATE "), "{text}: {told}");
    }
    let mut check = |text: &str, heard: &[&str], tag: &str| {
        let heard: String = heard.iter().map(|line| format!("NOTICE: {line}\n")).collect();
        assert_eq!(c.send(text), format!("{heard}[{tag}]\n"), "{text}");
    };
    let view = ["ddl_command_start CREATE VIEW", "ddl_command_end CREATE VIEW view"];
    check("create view v as select 1 as a", &view, "CREATE VIEW");
    // The change of the options of the view is told of too.
    let changed = [view[0], view[1], view[1]];
    check("create or replace view v as select 1 as a, 2 as b", &changed, "CREATE VIEW");
    check(
        "create schema s create table q (a int)",
        &[
            "ddl_command_start CREATE SCHEMA",
            "ddl_command_end CREATE SCHEMA schema",
            "ddl_command_end CREATE TABLE table",
        ],
        "CREATE SCHEMA",
    );
    check(
        "create table ts (a timestamp)",
        &["ddl_command_start CREATE TABLE", "ddl_command_end CREATE TABLE table"],
        "CREATE TABLE",
    );
    let altered = ["ddl_command_start ALTER TABLE", "ddl_command_end ALTER TABLE table"];
    for (zone, of, is_rewritten) in [
        ("UTC", "timestamptz", false),
        ("GMT", "timestamp", false),
        ("Europe/Madrid", "timestamptz", true),
        ("+00", "timestamp", false),
    ] {
        check(&format!("set timezone = '{zone}'"), &[], "SET");
        let mut heard = altered.to_vec();
        if is_rewritten {
            heard.insert(1, "ALTER TABLE ts 4");
        }
        check(&format!("alter table ts alter a type {of}"), &heard, "ALTER TABLE");
    }
}
