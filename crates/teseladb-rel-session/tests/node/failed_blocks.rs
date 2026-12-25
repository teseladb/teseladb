//! The ways a client ends a block that failed with the extended protocol. The answers are those of the reference, message by message.

use teseladb_rel_session::dispatch;
use teseladb_sqlwire::rel::frame::Message;

use crate::statements::Client;

type Sent = (u8, Vec<u8>);

const SYNC: Sent = (b'S', Vec::new());
const COMMANDS: [&str; 2] = ["rollback", "commit"];
const ONE: &str = "T D C:SELECT 1 Z:I";

fn parse(name: &str, text: &str) -> Sent {
    (b'P', format!("{name}\0{text}\0\0\0").into_bytes())
}

fn bind(portal: &str, name: &str) -> Sent {
    (b'B', format!("{portal}\0{name}\0\0\0\0\0\0\0").into_bytes())
}

fn describe(kind: char, name: &str) -> Sent {
    (b'D', format!("{kind}{name}\0").into_bytes())
}

fn execute(portal: &str, rows: i32) -> Sent {
    (b'E', [portal.as_bytes(), b"\0", &rows.to_be_bytes()].concat())
}

/// A statement sent whole.
fn whole(text: &str) -> [Sent; 4] {
    [parse("", text), bind("", ""), execute("", 0), SYNC]
}

/// The type of each message of the server, with the tag of the command, the state of the error, the number of parameters and
/// how the transaction is. The settings it reports are left out.
fn told(mut bytes: &[u8]) -> String {
    let mut out = Vec::new();
    while let [tag, a, b, c, d, rest @ ..] = bytes {
        let (body, rest) = rest.split_at(u32::from_be_bytes([*a, *b, *c, *d]) as usize - 4);
        bytes = rest;
        let text = String::from_utf8_lossy(body);
        let kind = char::from(*tag);
        out.push(match tag {
            b'S' => continue,
            b'C' => format!("C:{}", text.trim_end_matches('\0')),
            b'Z' => format!("Z:{text}"),
            b'E' | b'N' => {
                format!("{kind}:{}", text.split('\0').find_map(|f| f.strip_prefix('C')).unwrap())
            }
            b't' => format!("t:{}", u16::from_be_bytes([body[0], body[1]])),
            _ => kind.to_string(),
        });
    }
    out.join(" ")
}

/// What it is told once it has sent all of them.
fn ask(c: &mut Client, sent: &[Sent]) -> String {
    for (tag, body) in sent {
        dispatch::handle(&mut c.session, &Message { tag: *tag, body: body.clone() });
    }
    told(&c.sent())
}

fn query(c: &mut Client, text: &str) -> String {
    ask(c, &[(b'Q', format!("{text}\0").into_bytes())])
}

/// A client in a block that failed, which prepared some statements before.
fn failed(prepared: &[(&str, &str)]) -> Client {
    let mut c = Client::new();
    for (name, text) in prepared {
        assert_eq!(ask(&mut c, &[parse(name, text), SYNC]), "1 Z:I");
    }
    assert_eq!(query(&mut c, "begin"), "C:BEGIN Z:T");
    assert_eq!(query(&mut c, "select 1/0"), "E:22012 Z:E");
    c
}

/// Sends the messages of each step and compares what comes back; after them the session is as good as new.
fn check(mut c: Client, way: &str, steps: &[(&[Sent], &str)]) {
    for (sent, expected) in steps {
        assert_eq!(ask(&mut c, sent), *expected, "{way}");
    }
    assert_eq!(query(&mut c, "select 1"), ONE, "{way}");
}

#[test]
fn a_statement_sent_in_the_block_ends_it() {
    for end in COMMANDS {
        let new = || failed(&[]);
        let (p, b, e) = (parse("", end), bind("", ""), execute("", 0));
        check(new(), "at once", &[(&whole(end), "1 2 C:ROLLBACK Z:I")]);
        let sent = [p.clone(), describe('S', ""), b.clone(), describe('P', ""), e.clone(), SYNC];
        check(new(), "described", &[(&sent, "1 t:0 n 2 n C:ROLLBACK Z:I")]);
        let prepare = [parse("r", end), describe('S', "r"), SYNC];
        let run = [bind("", "r"), describe('P', ""), e.clone(), SYNC];
        let steps: [(&[Sent], _); 2] = [(&prepare, "1 t:0 n Z:E"), (&run, "2 n C:ROLLBACK Z:I")];
        check(new(), "described apart", &steps);
        let sent = [p.clone(), b, describe('P', ""), execute("", 1), SYNC];
        check(new(), "one row", &[(&sent, "1 2 n C:ROLLBACK Z:I")]);
        let sent = [p, bind("p", ""), execute("p", 1), SYNC];
        check(new(), "a portal with a name", &[(&sent, "1 2 C:ROLLBACK Z:I")]);
        let sent = [parse("r", end), bind("", "r"), e, (b'C', b"Sr\0".to_vec()), SYNC];
        check(new(), "closed", &[(&sent, "1 2 C:ROLLBACK 3 Z:I")]);
    }
}

#[test]
fn a_statement_prepared_before_the_block_ends_it() {
    for end in COMMANDS {
        let new = || failed(&[("r", end), ("q", "select 1")]);
        let run = [bind("", "r"), execute("", 0), SYNC];
        let ended = "2 C:ROLLBACK Z:I";
        check(new(), "prepared", &[(&run, ended)]);
        let first = [describe('S', "r"), SYNC];
        let then = [bind("", "r"), describe('P', ""), execute("", 1), SYNC];
        let steps: [(&[Sent], _); 2] = [(&first, "t:0 n Z:E"), (&then, "2 n C:ROLLBACK Z:I")];
        check(new(), "described", &steps);
        let again = format!("2 N:25P01 C:{} Z:I", end.to_uppercase());
        check(new(), "again", &[(&run, ended), (&run, &again)]);
        let other = [bind("", "q"), execute("", 0), SYNC];
        let shape = [describe('S', "q"), SYNC];
        let refused = "E:25P02 Z:E";
        let steps: [(&[Sent], _); 3] = [(&other, refused), (&shape, refused), (&run, ended)];
        check(new(), "after others", &steps);
    }
}

#[test]
fn what_comes_after_an_error_is_skipped_until_the_next_sync() {
    for end in COMMANDS {
        let (select, end) = (whole("select 1"), whole(end));
        let ended = "1 2 C:ROLLBACK Z:I";
        let refused = "E:25P02 Z:E";
        check(failed(&[]), "after others", &[(&select, refused), (&end, ended)]);
        let both = [&select[..3], &end].concat();
        check(failed(&[]), "skipped", &[(&both, refused), (&end, ended)]);
        let (begin, fails) = (whole("begin"), whole("select 1/0"));
        let steps: [(&[Sent], _); 3] =
            [(&begin, "1 2 C:BEGIN Z:T"), (&fails, "1 E:22012 Z:E"), (&end, ended)];
        check(Client::new(), "all extended", &steps);
        let all = [&begin[..3], &fails[..3], &end].concat();
        check(Client::new(), "one sync", &[(&all, "1 2 C:BEGIN 1 E:22012 Z:E"), (&end, ended)]);
    }
}

#[test]
fn a_block_that_failed_goes_back_to_a_savepoint() {
    for end in COMMANDS {
        let mut c = Client::new();
        assert_eq!(query(&mut c, "begin; savepoint a"), "C:BEGIN C:SAVEPOINT Z:T");
        assert_eq!(query(&mut c, "select 1/0"), "E:22012 Z:E");
        let back = [
            parse("", "rollback to a"),
            describe('S', ""),
            bind("", ""),
            describe('P', ""),
            execute("", 1),
            SYNC,
        ];
        let ended = format!("1 2 C:{} Z:I", end.to_uppercase());
        let steps: [(&[Sent], &str); 2] =
            [(&back, "1 t:0 n 2 n C:ROLLBACK Z:T"), (&whole(end), &ended)];
        check(c, "to a savepoint", &steps);
    }
}

/// The state of the error of a client that says nothing more, and what it is told then.
fn silent(c: &mut Client) -> Option<(String, bool, String)> {
    let (left, e) = dispatch::idle_limit(&mut c.session)?;
    assert!((0..=60_000_000).contains(&left), "{left}");
    let goes_on = matches!(dispatch::waited(&mut c.session, &e), dispatch::Flow::Next);
    Some((String::from_utf8_lossy(&e.code.0).into_owned(), goes_on, told(&c.sent())))
}

#[test]
fn the_time_of_a_statement_is_over_while_its_client_says_nothing() {
    let over = |shown: &str| Some(("57014".to_owned(), true, format!("{shown}E:57014")));
    for (block, ready) in [(false, "Z:I"), (true, "Z:E")] {
        let mut c = Client::new();
        assert_eq!(query(&mut c, "set statement_timeout = '1min'"), "C:SET Z:I");
        if block {
            assert_eq!(query(&mut c, "begin"), "C:BEGIN Z:T");
        }
        assert_eq!(ask(&mut c, &[parse("t", "select 1")]), "");
        assert_eq!(silent(&mut c), over("1 "), "{block}");
        // It is told once, and what it sends up to the end of its messages is skipped.
        assert_eq!(silent(&mut c), None, "{block}");
        assert_eq!(ask(&mut c, &[describe('S', "t"), SYNC]), ready, "{block}");
    }
    // A statement that ran has no limit.
    let mut c = Client::new();
    assert_eq!(query(&mut c, "set statement_timeout = '1min'"), "C:SET Z:I");
    let sent = [parse("", "select 1"), bind("", ""), execute("", 0)];
    assert_eq!(ask(&mut c, &sent), "");
    assert_eq!(silent(&mut c), None);
    assert_eq!(ask(&mut c, &[SYNC]), "1 2 D C:SELECT 1 Z:I");
}

#[test]
fn a_client_is_idle_only_after_the_end_of_its_messages() {
    let ended = |code: &str| Some((code.to_owned(), false, format!("E:{code}")));
    for (name, block, code) in [
        ("idle_in_transaction_session_timeout", true, "25P03"),
        ("idle_session_timeout", false, "57P05"),
    ] {
        let mut c = Client::new();
        assert_eq!(query(&mut c, &format!("set {name} = '1min'")), "C:SET Z:I");
        if block {
            assert_eq!(query(&mut c, "begin"), "C:BEGIN Z:T");
        }
        assert_eq!(ask(&mut c, &[parse("", "select 1")]), "");
        assert_eq!(silent(&mut c), None, "{name}");
        assert_eq!(ask(&mut c, &[SYNC]), if block { "1 Z:T" } else { "1 Z:I" });
        assert_eq!(silent(&mut c), ended(code));
    }
}

#[test]
fn the_time_of_a_transaction_is_over_while_its_client_says_nothing() {
    let new = || {
        let mut c = Client::new();
        assert_eq!(query(&mut c, "set transaction_timeout = '1min'"), "C:SET Z:I");
        c
    };
    let mut c = new();
    assert_eq!(silent(&mut c), None);
    assert_eq!(query(&mut c, "begin"), "C:BEGIN Z:T");
    assert_eq!(silent(&mut c), Some(("25P04".to_owned(), false, "E:25P04".to_owned())));
    // One of a statement that its client did not end, and one that failed.
    let mut c = new();
    assert_eq!(ask(&mut c, &[parse("", "select 1")]), "");
    assert_eq!(silent(&mut c), Some(("25P04".to_owned(), false, "1 E:25P04".to_owned())));
    let mut c = new();
    assert_eq!(query(&mut c, "begin"), "C:BEGIN Z:T");
    assert_eq!(query(&mut c, "select 1/0"), "E:22012 Z:E");
    assert_eq!(silent(&mut c), None);
}
