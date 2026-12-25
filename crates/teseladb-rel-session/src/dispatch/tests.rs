//! The messages of a client, answered as by the reference.

use std::rc::Rc;

use teseladb_rel_core::{Session, SqlResult, SqlState, TupleDesc, states};
use teseladb_rel_nodes::PlannedStmt;
use teseladb_rel_nodes::hooks::StatementContext;
use teseladb_rel_nodes::pipeline::{Dest, Execution, Params, Pipeline, UtilityResult};
use teseladb_sqlwire::rel::frame::Message;

use super::{Flow, handle};
use crate::testing::conversation::{answers, check, message};
use crate::testing::talker;

#[test]
fn a_client_is_answered_as_by_the_reference() {
    check(
        &[include_str!("conversations.txt"), include_str!("../portal/conversations.txt")],
        talker,
    );
}

#[test]
fn a_message_of_no_kind_ends_the_connection() {
    let mut c = talker();
    let flow = handle(&mut c.kit.session, &Message { tag: b'!', body: Vec::new() });
    assert_eq!(flow, Flow::End);
    assert_eq!(answers(&c), ["E FATAL 08P01 invalid frontend message type 33"]);
    let flow = handle(&mut c.kit.session, &Message { tag: b'X', body: Vec::new() });
    assert_eq!(flow, Flow::End);
}

#[test]
fn a_message_cut_short_is_an_error_and_not_the_end() {
    let mut c = talker();
    let flow = handle(&mut c.kit.session, &Message { tag: b'Q', body: b"rows 1".to_vec() });
    assert_eq!(flow, Flow::Next);
    let told = answers(&c);
    assert!(told[0].starts_with("E ERROR 08P01"), "{told:?}");
    assert_eq!(told[1], "Z I");
}

/// The client can wait for it before it sends the end of its messages.
#[test]
fn an_error_goes_at_once_and_what_goes_well_waits_for_the_end() {
    let mut c = talker();
    let mut send = |line: &str| {
        assert_eq!(handle(&mut c.kit.session, &message(line)), Flow::Next);
        answers(&c)
    };
    assert!(send("P - rows 1").is_empty());
    assert_eq!(send("P - fail"), ["1", "E ERROR 42703 column \"x\" does not exist"]);
    assert!(send("H").is_empty());
    assert_eq!(send("S"), ["Z I"]);
}

/// Who follows the statements, put around the stages of the session once they are set.
#[derive(Default)]
struct Follower {
    stages: Pipeline,
    seen: Vec<String>,
}

fn saw(s: &mut Session, what: &str) {
    let text = s.slot::<StatementContext>().text.clone().unwrap_or_default();
    s.slot::<Follower>().seen.push(format!("{what}: {text}"));
}

struct Followed(Box<dyn Execution>);

impl Execution for Followed {
    fn desc(&self) -> Rc<TupleDesc> {
        self.0.desc()
    }

    fn run(
        &mut self,
        s: &mut Session,
        forward: bool,
        count: u64,
        dest: &mut dyn Dest,
    ) -> SqlResult<u64> {
        self.0.run(s, forward, count, dest)
    }

    fn finish(&mut self, s: &mut Session) -> SqlResult<()> {
        saw(s, "finish");
        self.0.finish(s)
    }
}

fn execute(
    s: &mut Session,
    plan: Rc<PlannedStmt>,
    params: Params,
) -> SqlResult<Box<dyn Execution>> {
    saw(s, "execute");
    let start = s.slot::<Follower>().stages.execute;
    Ok(Box::new(Followed(start(s, plan, params)?)))
}

fn utility(
    s: &mut Session,
    plan: &PlannedStmt,
    text: &str,
    params: Params,
    dest: &mut dyn Dest,
) -> SqlResult<UtilityResult> {
    let run = s.slot::<Follower>().stages.utility;
    let result = run(s, plan, text, params, dest)?;
    saw(s, &result.tag);
    Ok(result)
}

#[test]
fn who_follows_the_statements_sees_their_text_and_each_end_once() {
    let mut c = talker();
    let s = &mut c.kit.session;
    let stages = *s.slot::<Pipeline>();
    s.slot::<Follower>().stages = stages;
    *s.slot::<Pipeline>() = Pipeline { execute, utility, ..stages };
    let mut seen = |text: &str| {
        assert_eq!(handle(s, &message(&format!("Q {text}"))), Flow::Next);
        std::mem::take(&mut s.slot::<Follower>().seen)
    };
    seen("prepare p as rows 3");
    let (first, second) = ("execute: prepare p as rows 3", "finish: prepare p as rows 3");
    assert_eq!(seen("execute p"), [first, second, "SELECT 3: execute p"]);
    seen("begin");
    assert_eq!(
        seen("declare c cursor for rows 5"),
        ["execute: declare c cursor for rows 5", "DECLARE CURSOR: declare c cursor for rows 5"]
    );
    assert_eq!(seen("fetch 2 from c"), ["FETCH 2: fetch 2 from c"]);
    // The cursors that the end of a transaction closes end after the command.
    assert_eq!(seen("commit"), ["COMMIT: commit", "finish: declare c cursor for rows 5"]);
    seen("begin");
    seen("declare c cursor for rows 5");
    assert_eq!(seen("rollback"), ["ROLLBACK: rollback"]);
}

/// A statement is in the audit once, when it ended, with its error.
#[test]
fn a_statement_that_ended_is_in_the_audit() {
    let mut c = talker();
    c.port.audits.set(true);
    for line in ["Q rows 1", "Q fail", "P - rows 1", "B - -", "E - 0", "S", "P - fail", "S"] {
        assert_eq!(handle(&mut c.kit.session, &message(line)), Flow::Next, "{line}");
    }
    let audited: Vec<_> = c.port.audited.borrow().clone();
    let of = |text: &str, code: Option<SqlState>| (text.to_owned(), code);
    let wrong = Some(states::UNDEFINED_COLUMN);
    assert_eq!(
        audited,
        [of("rows 1", None), of("fail", wrong), of("rows 1", None), of("fail", wrong)]
    );
    assert_eq!(*c.port.statements.borrow(), ["fail", "fail"]);
}
