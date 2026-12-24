//! Notifications inside a session, against what the reference answers, and from one session to another.

use std::rc::Rc;

use teseladb_rel_core::functions::{
    F_PG_LISTENING_CHANNELS, F_PG_NOTIFICATION_QUEUE_USAGE, F_PG_NOTIFY,
};
use teseladb_rel_core::security::{SecurityContext, as_user};
use teseladb_rel_core::{Datum, FnCall, FnState, Oid, Row};
use teseladb_rel_nodes::pipeline::{Collect, Params};
use teseladb_rel_nodes::{CmdType, ListenStmt, PlannedStmt};

use super::*;
use crate::dispatch::{Flow, handle};
use crate::testing::conversation::{answers, check, message};
use crate::testing::{Client, TestBus, TestQueue, talker};

fn say(c: &mut Client, text: &str) -> Vec<String> {
    assert_eq!(handle(&mut c.kit.session, &message(&format!("Q {text}"))), Flow::Next);
    answers(c).into()
}

/// Two sessions of a database.
fn two() -> (Client, Client, Rc<TestBus>) {
    let queue = Rc::new(TestQueue::default());
    let (mut a, mut b) = (talker(), talker());
    attach(&mut a.kit.session, Rc::new(TestBus::new(queue.clone(), 7)));
    let bus = Rc::new(TestBus::new(queue, 8));
    attach(&mut b.kit.session, bus.clone());
    (a, b, bus)
}

fn call(c: &mut Client, f: Oid, args: &[Option<Datum>]) -> SqlResult<(Option<Datum>, Vec<Row>)> {
    let s = &mut c.kit.session;
    let info = s.function(f)?;
    let mut state = FnState::default();
    let mut call = FnCall { args, collation: Oid::INVALID, info: &info, state: &mut state };
    let value = s.invoke(&mut call)?;
    Ok((value, state.set.rows.unwrap_or_default()))
}

#[test]
fn a_session_is_told_of_its_own_as_by_the_reference() {
    check(&[include_str!("conversations.txt")], talker);
}

#[test]
fn a_session_is_told_of_another_when_it_is_in_no_transaction() {
    let (mut a, mut b, bus) = two();
    say(&mut a, "notify ch, 'before'");
    say(&mut b, "listen ch");
    say(&mut a, "notify ch, 'aa'; notify other");
    // The server says that something came while the client is silent.
    deliver_now(&mut b.kit.session).unwrap();
    assert_eq!(answers(&b), ["A ch aa"]);
    say(&mut b, "begin");
    say(&mut a, "notify ch, 'bb'");
    deliver_now(&mut b.kit.session).unwrap();
    assert!(answers(&b).is_empty());
    assert_eq!(say(&mut b, "commit"), ["C COMMIT", "A ch bb", "Z I"]);
    say(&mut b, "discard all");
    assert!(bus.channels.borrow().is_empty());
    say(&mut a, "notify ch");
    assert_eq!(say(&mut b, "rows 0"), ["T n:23", "C SELECT 0", "Z I"]);
}

#[test]
fn what_is_asked_for_in_a_transaction_that_is_undone_is_left() {
    let (_, mut b, bus) = two();
    let s = &mut b.kit.session;
    s.txn().begin(s, Default::default(), false, false).unwrap();
    listen(s, "a");
    publish(s).unwrap();
    assert_eq!(bus.channels.borrow().len(), 1);
    s.txn().rollback(s).unwrap();
    assert!(bus.channels.borrow().is_empty());
}

#[test]
fn a_transaction_with_notifications_is_not_prepared() {
    let (_, mut b, _) = two();
    let s = &mut b.kit.session;
    s.txn().begin(s, Default::default(), false, false).unwrap();
    before_end(s, true);
    notify(s, "a", "").unwrap();
    let e = s.txn().commit(s).unwrap_err();
    let expected = "cannot PREPARE a transaction that has executed LISTEN, UNLISTEN, or NOTIFY";
    assert_eq!(e.message, expected);
}

#[test]
fn the_functions_answer_as_in_the_reference() {
    let (mut a, _, _) = two();
    let s = &mut a.kit.session;
    s.txn().begin(s, Default::default(), false, false).unwrap();
    let text = |t: &str| Some(Datum::text(t));
    for (channel, payload, expected) in [
        (text("notify_async1"), text("sample message1"), None),
        (text("notify_async1"), None, None),
        (text(""), text("sample message1"), Some("channel name cannot be empty")),
        (None, text("sample message1"), Some("channel name cannot be empty")),
        (
            text("notify_async_channel_name_too_long______________________________"),
            text("sample_message1"),
            Some("channel name too long"),
        ),
        (text("a"), text(&"x".repeat(8000)), Some("payload string too long")),
        (text("a"), text(&"x".repeat(7999)), None),
    ] {
        let given = call(&mut a, F_PG_NOTIFY, &[channel, payload]).err().map(|e| e.message);
        assert_eq!(given.as_deref(), expected);
    }
    let s = &mut a.kit.session;
    s.txn().rollback(s).unwrap();
    say(&mut a, "listen notify_async2");
    let (_, rows) = call(&mut a, F_PG_LISTENING_CHANNELS, &[]).unwrap();
    assert_eq!(rows, [Row(vec![text("notify_async2")])]);
    let (usage, _) = call(&mut a, F_PG_NOTIFICATION_QUEUE_USAGE, &[]).unwrap();
    assert_eq!(usage, Some(Datum::Float8(0.0)));
}

#[test]
fn what_it_does_is_traced_and_forbidden_where_it_would_stay() {
    let (mut a, _, _) = two();
    a.port.backend.set(7);
    say(&mut a, "set client_min_messages to debug1");
    say(&mut a, "set trace_notify to on");
    let told = say(&mut a, "listen a; notify a, 'x'; unlisten *;");
    let debug: Vec<_> = told.iter().filter(|m| m.starts_with('N')).collect();
    let expected = [
        "Async_Listen(a,7)",
        "Async_Notify(a)",
        "Async_UnlistenAll(7)",
        "PreCommit_Notify",
        "BecomeRegisteredListener(7)",
        "AtCommit_Notify",
    ];
    assert_eq!(debug, expected.map(|m| format!("N DEBUG 00000 {m}")).iter().collect::<Vec<_>>());
    let s = &mut a.kit.session;
    let plan = PlannedStmt {
        command_type: CmdType::CmdUtility,
        utility_stmt: Some(ListenStmt { conditionname: Some("a".to_owned()) }.into()),
        ..Default::default()
    };
    let restricted = SecurityContext { restricted: true, ..SecurityContext::default() };
    let user = s.user;
    let e = as_user(s, user, restricted, |s| {
        let dest = &mut Collect::default();
        crate::dispatch::utility::process(s, &plan, "", Params::default(), dest)
    });
    let e = e.expect_err("it is forbidden");
    assert_eq!(e.message, "cannot execute LISTEN within security-restricted operation");
}
