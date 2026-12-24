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
