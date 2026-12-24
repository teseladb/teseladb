//! A connection of replication. The answers are those of the reference for the same commands.

use teseladb_rel_session::channel::Port;
use teseladb_rel_session::dispatch::{self, Flow};
use teseladb_sqlwire::rel::frame::Message;

use crate::core::Coming;
use crate::statements::Client;

fn sender(of: &Client) -> Client {
    let mut c = of.another();
    dispatch::replicate(&mut c.session);
    c
}

/// Sends each command and looks at its answer; what is written as `*` is not looked at.
pub fn check(c: &mut Client, cases: &[(&str, &str)]) {
    for (text, expected) in cases {
        let answer = c.send(text);
        let (mut left, mut is_first) = (answer.trim_end(), true);
        for part in expected.split('*') {
            let at = left.find(part).filter(|at| !is_first || *at == 0);
            let at = at.unwrap_or_else(|| panic!("{text}: {answer} is not {expected}"));
            (left, is_first) = (&left[at + part.len()..], false);
        }
        assert!(left.is_empty() || expected.ends_with('*'), "{text}: {answer} is not {expected}");
    }
}

const MADE: &str = "slot_name|consistent_point|snapshot_name|output_plugin\n";

#[test]
fn the_slots_are_made_read_changed_and_dropped() {
    let mut c = sender(&Client::new());
    let made = |row: &str| format!("{MADE}{row}\n[CREATE_REPLICATION_SLOT]");
    check(
        &mut c,
        &[
            ("IDENTIFY_SYSTEM", "systemid|timeline|xlogpos|dbname\n*|1|*/*|*\n[IDENTIFY_SYSTEM]"),
            ("SHOW work_mem", "work_mem\n4MB\n[SHOW]"),
            ("SHOW nothing", "ERROR: unrecognized configuration parameter \"nothing\""),
            (
                "READ_REPLICATION_SLOT none",
                "slot_type|restart_lsn|restart_tli\nnull|null|null\n[READ_REPLICATION_SLOT]",
            ),
            ("CREATE_REPLICATION_SLOT s LOGICAL pgoutput", &made("s|*/*|*-*|pgoutput")),
            (
                "CREATE_REPLICATION_SLOT s LOGICAL pgoutput",
                "ERROR: replication slot \"s\" already exists",
            ),
            (
                "READ_REPLICATION_SLOT s",
                "ERROR: cannot use READ_REPLICATION_SLOT with a logical replication slot",
            ),
            ("CREATE_REPLICATION_SLOT p PHYSICAL RESERVE_WAL", &made("p|0/00000000|null|null")),
            (
                "READ_REPLICATION_SLOT p",
                "slot_type|restart_lsn|restart_tli\nphysical|*/*|1\n[READ_REPLICATION_SLOT]",
            ),
            (
                "ALTER_REPLICATION_SLOT p (FAILOVER false)",
                "ERROR: cannot use ALTER_REPLICATION_SLOT with a physical replication slot",
            ),
            ("ALTER_REPLICATION_SLOT s (FAILOVER true)", "[ALTER_REPLICATION_SLOT]"),
            (
                "select failover from pg_get_replication_slots() where slot_name = 's'",
                "failover\nt\n[SELECT 1]",
            ),
            (
                "ALTER_REPLICATION_SLOT s (FAILOVER, FAILOVER)",
                "ERROR: conflicting or redundant options",
            ),
            ("ALTER_REPLICATION_SLOT s (OTHER)", "ERROR: unrecognized option: other"),
            (
                "CREATE_REPLICATION_SLOT t TEMPORARY LOGICAL pgoutput (SNAPSHOT 'nothing', TWO_PHASE false)",
                &made("t|*/*|null|pgoutput"),
            ),
            (
                "ALTER_REPLICATION_SLOT t (FAILOVER true)",
                "ERROR: cannot enable failover for a temporary replication slot",
            ),
            (
                "CREATE_REPLICATION_SLOT u LOGICAL pgoutput (SNAPSHOT 'x')",
                "ERROR: unrecognized value for CREATE_REPLICATION_SLOT option \"snapshot\": \"x\"",
            ),
            (
                "CREATE_REPLICATION_SLOT u LOGICAL pgoutput (RESERVE_WAL)",
                "ERROR: conflicting or redundant options",
            ),
            (
                "CREATE_REPLICATION_SLOT u LOGICAL none",
                "ERROR: library \"none\" may not be used as an output plugin",
            ),
            ("DROP_REPLICATION_SLOT none", "ERROR: replication slot \"none\" does not exist"),
            ("DROP_REPLICATION_SLOT s", "[DROP_REPLICATION_SLOT]"),
            ("DROP_REPLICATION_SLOT p WAIT", "[DROP_REPLICATION_SLOT]"),
            ("select count(*) from pg_get_replication_slots()", "count\n0\n[SELECT 1]"),
            (
                "TIMELINE_HISTORY 7",
                "ERROR: could not open file \"pg_wal/00000007.history\": No such file or directory",
            ),
            ("IDENTIFY_SYSTEM x", "ERROR: syntax error"),
            ("select 1 as one, 2 as two; select 3", "one|two\n1|2\n[SELECT 1]\n*3\n[SELECT 1]"),
        ],
    );
    // The cluster is always the same.
    let system = |c: &mut Client| c.send("IDENTIFY_SYSTEM").split('|').nth(3).map(str::to_owned);
    let one = system(&mut c);
    assert_eq!(system(&mut sender(&c)), one);
}

#[test]
fn a_snapshot_is_given_with_a_slot() {
    let mut other = Client::new();
    let mut c = sender(&other);
    let make = "CREATE_REPLICATION_SLOT u TEMPORARY LOGICAL pgoutput USE_SNAPSHOT";
    let must =
        |what: &str| format!("ERROR: CREATE_REPLICATION_SLOT ... (SNAPSHOT 'use') must {what}");
    let read_only = "begin isolation level repeatable read read only";
    check(
        &mut c,
        &[
            (make, &must("be called inside a transaction")),
            ("begin", "[BEGIN]"),
            (
                "CREATE_REPLICATION_SLOT u LOGICAL pgoutput",
                "ERROR: CREATE_REPLICATION_SLOT ... (SNAPSHOT 'export') must not be called inside a transaction",
            ),
            ("rollback", "[ROLLBACK]"),
            ("begin", "[BEGIN]"),
            (make, &must("be called in REPEATABLE READ isolation mode transaction")),
            (
                make,
                "ERROR: current transaction is aborted, commands ignored until end of transaction block",
            ),
            ("rollback", "[ROLLBACK]"),
            ("begin isolation level repeatable read", "[BEGIN]"),
            (make, &must("be called in a read-only transaction")),
            ("rollback", "[ROLLBACK]"),
            (read_only, "[BEGIN]"),
            ("select 1 as one", "one\n1\n[SELECT 1]"),
            (make, &must("be called before any query")),
            ("rollback", "[ROLLBACK]"),
        ],
    );
    other.send("create table t (a int)");
    other.send("insert into t values (1)");
    check(&mut c, &[(read_only, "[BEGIN]"), (make, &format!("{MADE}u|*|null|pgoutput\n*"))]);
    let exported = sender(&other).send("CREATE_REPLICATION_SLOT e TEMPORARY LOGICAL pgoutput");
    assert!(exported.starts_with(&format!("{MADE}e|")), "{exported}");
    other.send("insert into t values (2)");
    check(
        &mut c,
        &[
            ("select a from t", "a\n1\n[SELECT 1]"),
            (
                "START_REPLICATION SLOT u LOGICAL 0/0",
                "ERROR: START_REPLICATION cannot run inside a transaction block",
            ),
            ("rollback", "[ROLLBACK]"),
        ],
    );
    // What was left for others lasts until the next command.
    let made = c.send("CREATE_REPLICATION_SLOT e2 LOGICAL pgoutput");
    let name = made.split('|').nth(5).unwrap().to_owned();
    other.send("insert into t values (3)");
    other.send("begin isolation level repeatable read");
    assert_eq!(other.send(&format!("set transaction snapshot '{name}'")), "[SET]\n");
    assert_eq!(other.send("select count(*) from t"), "count\n2\n[SELECT 1]\n");
    other.send("commit");
    c.send("IDENTIFY_SYSTEM");
    other.send("begin isolation level repeatable read");
    let gone = format!("ERROR: snapshot \"{name}\" does not exist\n");
    assert_eq!(other.send(&format!("set transaction snapshot '{name}'")), gone);
}

/// The messages of the server, each with its letter.
fn messages(mut sent: &[u8]) -> Vec<(char, Vec<u8>)> {
    let mut out = Vec::new();
    while let [tag, a, b, c, d, ..] = sent {
        let end = 1 + u32::from_be_bytes([*a, *b, *c, *d]) as usize;
        out.push((char::from(*tag), sent[5..end].to_vec()));
        sent = &sent[end..];
    }
    out
}

/// What a stream gave: the changes with their positions, and the letters of all that is not a change.
struct Given {
    changes: Vec<(char, u64)>,
    rest: String,
}

/// Reads a slot while the client says some things.
fn stream(c: &mut Client, coming: Vec<(i64, Coming)>) -> Given {
    let now = c.port.now();
    let coming = coming.into_iter().map(|(after, what)| (now + after, what));
    c.port.coming.borrow_mut().extend(coming);
    let text = "START_REPLICATION SLOT s LOGICAL 0/0 (proto_version '1', publication_names 'p')\0";
    let flow = dispatch::handle(&mut c.session, &Message { tag: b'Q', body: text.into() });
    assert_eq!(flow, Flow::Next);
    let mut given = Given { changes: Vec::new(), rest: String::new() };
    for (tag, body) in messages(&c.sent()) {
        match (tag, body.first()) {
            ('d', Some(b'w')) => {
                let at = u64::from_be_bytes(body[1..9].try_into().unwrap());
                given.changes.push((char::from(body[25]), at));
            }
            ('d', Some(kind)) => given.rest.push(char::from(*kind)),
            ('C', _) => given
                .rest
                .push_str(&format!("[{}]", String::from_utf8_lossy(&body[..body.len() - 1]))),
            _ => given.rest.push(tag),
        }
    }
    given
}

fn says(tag: u8, body: Vec<u8>) -> Coming {
    Coming::Message(Message { tag, body })
}

/// How far the client is.
fn reply(at: u64, asks: bool) -> Coming {
    let at = at.to_be_bytes();
    says(b'd', [b"r", &at[..], &at, &at, &7i64.to_be_bytes(), &[u8::from(asks)]].concat())
}

const SECOND: i64 = 1_000_000;

#[test]
fn a_stream_gives_what_is_committed_until_the_client_ends_it() {
    let mut other = Client::new();
    for text in ["create table t (a int primary key)", "create publication p for table t"] {
        assert!(!other.send(text).contains("ERROR"), "{text}");
    }
    let mut c = sender(&other);
    c.send("CREATE_REPLICATION_SLOT s LOGICAL pgoutput");
    other.send("insert into t values (1), (2)");
    let mut late = other.another();
    let mut watcher = other.another();
    let done = || says(b'c', Vec::new());
    let first = stream(
        &mut c,
        vec![
            (SECOND, Coming::Run(Box::new(move || drop(late.send("insert into t values (3)"))))),
            (
                2 * SECOND,
                Coming::Run(Box::new(move || {
                    let text = "select state, sent_lsn > '0/0', flush_lsn, sync_state from pg_stat_get_wal_senders()";
                    let shown =
                        "state|?column?|flush_lsn|sync_state\nstreaming|t|null|async\n[SELECT 1]\n";
                    assert_eq!(watcher.send(text), shown);
                })),
            ),
            (4 * SECOND, done()),
        ],
    );
    let tags: String = first.changes.iter().map(|(tag, _)| tag).collect();
    assert_eq!(tags, "BRIICBIC");
    // What tells how a table is has no position.
    assert_eq!(first.changes[1].1, 0);
    assert!(first.changes[0].1 < first.changes[5].1);
    assert!(first.rest.starts_with("Wk"), "{}", first.rest);
    assert!(first.rest.ends_with("kc[COPY 0][START_REPLICATION]Z"), "{}", first.rest);

    // The client did not say that it had them. It says so of the first one, and then of all.
    let middle = first.changes[4].1;
    let again = stream(&mut c, vec![(SECOND, reply(middle, true)), (SECOND, done())]);
    assert_eq!(again.changes.len(), 8);
    let third = stream(&mut c, vec![(0, says(b'd', b"p".to_vec())), (SECOND, done())]);
    let tags: String = third.changes.iter().map(|(tag, _)| tag).collect();
    assert_eq!(tags, "BRIC");
    assert!(third.rest.contains('s'), "{}", third.rest);
    let last = third.changes[3].1;
    stream(&mut c, vec![(SECOND, reply(last, false)), (2 * SECOND, done())]);
    assert_eq!(stream(&mut c, vec![(SECOND, done())]).changes, []);
}

#[test]
fn a_client_that_says_nothing_or_something_else_is_left() {
    let mut other = Client::new();
    other.send("create publication p");
    let mut c = sender(&other);
    let start = "START_REPLICATION SLOT s LOGICAL 0/0";
    check(
        &mut c,
        &[
            (start, "ERROR: replication slot \"s\" does not exist"),
            ("CREATE_REPLICATION_SLOT p PHYSICAL", "*"),
            (
                "START_REPLICATION SLOT p LOGICAL 0/0",
                "ERROR: cannot use physical replication slot for logical decoding",
            ),
            ("CREATE_REPLICATION_SLOT s LOGICAL pgoutput NOEXPORT_SNAPSHOT", "*"),
            (start, "ERROR: option \"proto_version\" missing"),
            (
                &format!("{start} (proto_version '9', publication_names 'p')"),
                "ERROR: client sent proto_version=9 but server only supports protocol 4 or lower",
            ),
        ],
    );
    let run = |c: &mut Client, coming: Vec<(i64, Coming)>| {
        let now = c.port.now();
        let coming = coming.into_iter().map(|(after, what)| (now + after, what));
        c.port.coming.borrow_mut().extend(coming);
        let text = format!("{start} (proto_version '1', publication_names 'p')\0");
        dispatch::handle(&mut c.session, &Message { tag: b'Q', body: text.into() })
    };
    let before = c.session.env().now();
    assert_eq!(run(&mut c, Vec::new()), Flow::End);
    assert!(c.session.env().now() - before >= 60 * SECOND);
    assert_eq!(run(&mut sender(&other), vec![(0, says(b'X', Vec::new()))]), Flow::End);
    let wrong = [
        (says(b'd', b"z".to_vec()), "unexpected message type \"z\""),
        (says(b'Q', b"\0".to_vec()), "invalid standby message type \"Q\""),
    ];
    for (message, error) in wrong {
        let mut c = sender(&other);
        assert_eq!(run(&mut c, vec![(0, message)]), Flow::End);
        let sent = String::from_utf8_lossy(&c.sent()).into_owned();
        assert!(sent.contains("FATAL") && sent.contains(error), "{sent}");
    }
}

#[test]
fn a_connection_of_replication_takes_only_plain_statements() {
    let mut c = sender(&Client::new());
    for (tag, what) in [(b'P', "extended query protocol"), (b'F', "fastpath function calls")] {
        assert_eq!(
            dispatch::handle(&mut c.session, &Message { tag, body: Vec::new() }),
            Flow::Next
        );
        let sent = String::from_utf8_lossy(&c.sent()).into_owned();
        let text = format!("{what} not supported in a replication connection");
        assert!(sent.contains(&text) && sent.contains("08P01"), "{sent}");
        dispatch::handle(&mut c.session, &Message { tag: b'S', body: Vec::new() });
        c.sent();
    }
    // Without a database there are only commands.
    c.session.database = teseladb_rel_core::Oid::INVALID;
    check(
        &mut c,
        &[
            (
                "select 1",
                "ERROR: cannot execute SQL commands in WAL sender for physical replication",
            ),
            (
                "CREATE_REPLICATION_SLOT s LOGICAL pgoutput",
                "ERROR: logical decoding requires a database connection",
            ),
        ],
    );
    let system = c.send("IDENTIFY_SYSTEM");
    assert!(system.contains("|null\n"), "{system}");
}
