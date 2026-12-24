use teseladb_rel_catalog::namespace::{Lookup, range_var_relid};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::services::Isolation;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{
    AlterDefaultPrivilegesStmt, CommentStmt, GrantStmt, Node, ObjectType, RangeVar,
};

use super::*;
use crate::double::shell::{Shell, compare};
use crate::tables::address;

#[test]
fn the_commands_of_event_triggers_answer_as_the_reference() {
    compare(include_str!("event.txt"));
}

/// A shell where each of these statements goes well.
fn after(statements: &[&str]) -> Shell {
    let mut shell = Shell::new();
    for text in statements {
        let said = shell.run(text);
        assert!(!said.iter().any(|l| l.contains("ERROR")), "{text}: {said:?}");
    }
    shell.kit.notices.borrow_mut().clear();
    shell
}

fn heard(shell: &Shell) -> Vec<String> {
    shell.kit.notices.borrow_mut().drain(..).map(|n| n.message).collect()
}

fn within(shell: &mut Shell, run: impl FnOnce(&mut Session) -> SqlResult<()>) -> SqlResult<()> {
    let s = &mut shell.kit.session;
    s.txn().begin(s, Isolation::ReadCommitted, false, false).unwrap();
    let done = run(s);
    s.txn().rollback(s).unwrap();
    done
}

fn table(s: &mut Session, name: &str) -> Oid {
    let var = RangeVar { relname: Some(name.into()), ..RangeVar::default() };
    range_var_relid(s, &var, Lookup::default(), None).unwrap()
}

const TELL: &str = "create function tell() returns event_trigger language plpgsql as ''";
const COMMANDS: &str =
    "create function tell_commands() returns event_trigger language plpgsql as ''";
const AT_END: &str = "create event trigger e on ddl_command_end execute function tell_commands()";

fn alter_table() -> Node {
    Node::AlterTableStmt(Box::default())
}

fn grant(kind: ObjectType) -> Node {
    Node::GrantStmt(Box::new(GrantStmt { objtype: kind, ..GrantStmt::default() }))
}

#[test]
fn the_start_of_a_session_runs_its_triggers() {
    let mut shell = after(&[TELL]);
    let marked = |shell: &mut Shell| {
        let s = &mut shell.kit.session;
        s.txn().begin(s, Isolation::ReadCommitted, false, false).unwrap();
        let row = define::database(s).unwrap();
        s.txn().commit(s).unwrap();
        row.dathasloginevt
    };
    login(&mut shell.kit.session).unwrap();
    assert!(!marked(&mut shell) && heard(&shell).is_empty());

    shell.run("create event trigger l on login execute function tell()");
    assert!(marked(&mut shell));
    login(&mut shell.kit.session).unwrap();
    assert_eq!(heard(&shell), ["login LOGIN"]);
    shell.kit.session.guc.set("event_triggers", "off");
    login(&mut shell.kit.session).unwrap();
    assert!(heard(&shell).is_empty());
    shell.kit.session.guc.set("event_triggers", "on");

    // One that does not fire in this role of the session is still there.
    shell.run("alter event trigger l enable replica");
    login(&mut shell.kit.session).unwrap();
    assert!(marked(&mut shell) && heard(&shell).is_empty());
    // The mark goes with the last one, and comes back with one that is enabled again.
    shell.run("alter event trigger l disable");
    login(&mut shell.kit.session).unwrap();
    assert!(!marked(&mut shell));
    shell.run("alter event trigger l enable");
    assert!(marked(&mut shell));
}

#[test]
fn a_trigger_can_refuse_the_start_of_a_session() {
    let mut shell = after(&[
        "create function refuse() returns event_trigger language plpgsql as ''",
        "create event trigger l on login execute function refuse()",
    ]);
    let refused = login(&mut shell.kit.session).unwrap_err();
    assert_eq!(refused.message, "LOGIN is not allowed");
}

#[test]
fn the_privileges_are_told_by_the_kind_of_their_objects() {
    let mut shell = after(&[COMMANDS, AT_END]);
    within(&mut shell, |s| {
        around(s, &grant(ObjectType::ObjectTable), |s| {
            collect_grant(s, true, ObjectType::ObjectTable)?;
            collect_grant(s, false, ObjectType::ObjectForeignServer)?;
            let action = GrantStmt { objtype: ObjectType::ObjectTable, ..GrantStmt::default() };
            let action = Some(Box::new(action));
            let stmt = AlterDefaultPrivilegesStmt { action, ..Default::default() };
            collect_default_privileges(s, &stmt)
        })
    })
    .unwrap();
    let wanted = [
        "did GRANT|TABLE|<NULL>|<NULL>|f",
        "did REVOKE|FOREIGN SERVER|<NULL>|<NULL>|f",
        "did ALTER DEFAULT PRIVILEGES|TABLES|<NULL>|<NULL>|f",
    ];
    assert_eq!(heard(&shell), wanted);
    let wrong = within(&mut shell, |s| {
        around(s, &grant(ObjectType::ObjectTable), |s| {
            collect_grant(s, true, ObjectType::ObjectTrigger)
        })
    });
    assert!(wrong.unwrap_err().message.starts_with("unsupported object type: "));
}

#[test]
fn the_commands_over_the_whole_cluster_have_no_triggers() {
    let mut shell =
        after(&[TELL, "create event trigger b on ddl_command_start execute function tell()"]);
    let comment =
        |objtype| Node::CommentStmt(Box::new(CommentStmt { objtype, ..Default::default() }));
    within(&mut shell, |s| {
        around(s, &grant(ObjectType::ObjectDatabase), |_| Ok(()))?;
        around(s, &comment(ObjectType::ObjectRole), |_| Ok(()))?;
        around(s, &comment(ObjectType::ObjectTable), |_| Ok(()))
    })
    .unwrap();
    assert_eq!(heard(&shell).len(), 1);
}

#[test]
fn a_command_can_be_told_without_its_steps() {
    let mut shell = after(&["create table t (a int)", COMMANDS, AT_END]);
    within(&mut shell, |s| {
        let of = address(table(s, "t"));
        let none = ObjectAddress::default();
        around(s, &alter_table(), |s| {
            inhibited(s, |s| {
                alter_table_start(s, &alter_table());
                alter_table_change(s);
                alter_table_end(s);
                collect(s, of, none, &alter_table())
            })?;
            // An `ALTER TABLE` that does nothing, and an object that is none.
            alter_table_start(s, &alter_table());
            alter_table_relation(s, of.object);
            alter_table_end(s);
            collect(s, none, none, &alter_table())?;
            collect(s, of, none, &alter_table())
        })
    })
    .unwrap();
    assert_eq!(heard(&shell), ["did ALTER TABLE|table|public|public.t|f"]);
}

#[test]
fn a_table_written_again_is_told_before() {
    let mut shell = after(&[
        "create table t (a int)",
        TELL,
        "create event trigger r on table_rewrite when tag in ('alter table') execute function tell()",
    ]);
    let ask = |s: &mut Session, name: &str| {
        let function = function(s, name);
        s.call(function, Oid::INVALID, &[])
    };
    within(&mut shell, |s| {
        let of = table(s, "t");
        // Nobody asks when there is no command.
        rewrite(s, &alter_table(), of, 4)?;
        around(s, &alter_table(), |s| {
            rewrite(s, &alter_table(), of, 4)?;
            let outside = ask(s, "pg_event_trigger_table_rewrite_oid").unwrap_err();
            assert_eq!(outside.code, states::E_R_I_E_EVENT_TRIGGER_PROTOCOL_VIOLATED);
            state::current(s).unwrap().rewriting = Some((of, 4));
            assert_eq!(ask(s, "pg_event_trigger_table_rewrite_oid")?, Some(of.into()));
            assert_eq!(ask(s, "pg_event_trigger_table_rewrite_reason")?, Some(4.into()));
            Ok(())
        })
    })
    .unwrap();
    assert_eq!(heard(&shell), ["table_rewrite ALTER TABLE"]);
}

fn function(s: &mut Session, name: &str) -> Oid {
    crate::double::sql::function_named(s, name).unwrap()
}

#[test]
fn an_error_leaves_nothing_kept() {
    let mut shell = after(&[COMMANDS, AT_END]);
    let failed = within(&mut shell, |s| {
        around(s, &alter_table(), |s| -> SqlResult<()> {
            alter_table_start(s, &alter_table());
            Err(SqlError::internal("it fails"))
        })
    });
    assert_eq!(failed.unwrap_err().message, "it fails");
    assert!(state::current(&mut shell.kit.session).is_none());
    assert!(heard(&shell).is_empty());
}
