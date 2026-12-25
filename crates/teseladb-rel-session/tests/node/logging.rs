//! The log of the statements. What it says is what the reference says to a client with `client_min_messages = log`.

use teseladb_rel_session::dispatch::{self, Flow};
use teseladb_sqlwire::rel::frame::Message;

use crate::statements::Client;

/// Its lines, with the times taken out.
fn logged(c: &Client) -> Vec<String> {
    let timeless = |line: String| match line.strip_prefix("duration: ") {
        Some(rest) => format!("duration:{}", rest.split_once(" ms").expect("a time").1),
        None => line,
    };
    c.port.logged.take().into_iter().map(timeless).collect()
}

/// Sends a statement and gives what was logged.
fn send(c: &mut Client, text: &str) -> Vec<String> {
    let said = c.send(text);
    assert!(!said.contains("ERROR"), "{text}: {said}");
    logged(c)
}

fn give(c: &mut Client, tag: u8, body: &[&[u8]]) {
    let flow = dispatch::handle(&mut c.session, &Message { tag, body: body.concat() });
    assert_eq!(flow, Flow::Next);
}

/// Runs a prepared statement with a value.
fn run(c: &mut Client, name: &str, value: &str) -> Vec<String> {
    let length = u32::try_from(value.len()).expect("a short value").to_be_bytes();
    let rest: [&[u8]; 4] = [b"\0\0\0\0\x01", &length, value.as_bytes(), b"\0\0"];
    give(c, b'B', &[b"\0", name.as_bytes(), &rest.concat()]);
    give(c, b'E', &[b"\0\0\0\0\0"]);
    give(c, b'S', &[]);
    logged(c)
}

const NONE: [&str; 0] = [];

#[test]
fn a_statement_goes_to_the_log_by_its_level() {
    let mut c = Client::new();
    send(&mut c, "set log_statement = 'ddl'");
    let insert = "insert into u values (1)";
    for text in ["create temp table u (a int)", "select 1 into temp w"] {
        assert_eq!(send(&mut c, text), [format!("statement: {text}")]);
    }
    for text in [insert, "prepare i as insert into u values ($1);", "execute i(1)"] {
        assert_eq!(send(&mut c, text), NONE, "{text}");
    }
    send(&mut c, "set log_statement = 'mod'");
    let analyzed = format!("explain (analyze, costs off) {insert}");
    let prepared = "prepare j as insert into u values ($1);";
    for text in [insert, "execute i(1)", prepared, &analyzed, "truncate u"] {
        assert_eq!(send(&mut c, text), [format!("statement: {text}")]);
    }
    for text in [&*format!("explain (costs off) {insert}"), "copy u to stdout", "select 1"] {
        assert_eq!(send(&mut c, text), NONE, "{text}");
    }
    // Of what a client is told, the detail too.
    c.send("set client_min_messages = log");
    assert_eq!(
        c.send("execute i(1)"),
        "LOG: statement: execute i(1) (prepare: prepare i as insert into u values ($1);)\n[INSERT 0 1]\n"
    );
}

#[test]
fn a_message_goes_to_the_log_with_its_parameters_and_its_time() {
    let mut c = Client::new();
    give(&mut c, b'P', &[b"q\0select $1::text as n\0\0\0"]);
    give(&mut c, b'S', &[]);
    let of = |what: &str| format!("{what} q: select $1::text as n");
    send(&mut c, "set log_statement = 'all'");
    assert_eq!(send(&mut c, "select 1; select 2"), ["statement: select 1; select 2"]);
    c.sent();
    assert_eq!(run(&mut c, "q", "it's"), [of("execute")]);
    let details = [("-1", "Parameters: $1 = 'it''s'"), ("3", "Parameters: $1 = 'it''...'")];
    c.send("set client_min_messages = log");
    for (limit, detail) in details {
        c.send(&format!("set log_parameter_max_length = {limit}"));
        c.sent();
        run(&mut c, "q", if limit == "3" { "it's long" } else { "it's" });
        let sent = String::from_utf8_lossy(&c.sent()).into_owned();
        assert!(sent.contains(detail), "{sent}");
    }
    c.send("reset client_min_messages; set log_min_duration_statement = 0");
    logged(&c);
    assert_eq!(send(&mut c, "select 1"), ["statement: select 1", "duration:"]);
    assert_eq!(
        run(&mut c, "q", "a"),
        [format!("duration:  {}", of("bind")), of("execute"), "duration:".to_owned()]
    );
    send(&mut c, "set log_statement = 'none'");
    assert_eq!(send(&mut c, "select 1"), ["duration:  statement: select 1"]);
    assert_eq!(run(&mut c, "q", "a"), ["bind", "execute"].map(|w| format!("duration:  {}", of(w))));
    send(&mut c, "set log_min_duration_statement = -1");
    send(&mut c, "set log_duration = on");
    assert_eq!(send(&mut c, "select 1"), ["duration:"]);
    assert_eq!(run(&mut c, "q", "a"), ["duration:", "duration:"]);
    send(&mut c, "set log_duration = off");
    send(&mut c, "set log_transaction_sample_rate = 1");
    assert_eq!(send(&mut c, "select 1"), ["duration:  statement: select 1"]);
}

/// The lines are cut and moved as in the reference; the trees are written as this server keeps them.
#[test]
fn the_trees_of_a_statement_go_to_the_log() {
    let mut c = Client::new();
    c.send("set client_min_messages = log; set debug_print_raw_parse = on");
    let raw = "LOG: raw parse tree: ((\n   {RAWSTMT \n   :stmt \n      {VARIABLESHOWSTMT \n      :name \"work_mem\"\n      }\n   \
               :stmt_location 0 \n   :stmt_len 13\n   }\n)\n)\n";
    let answer = c.send("show work_mem;");
    assert!(answer.starts_with(raw), "{answer}");
    c.send("set debug_pretty_print = off");
    let answer = c.send("select 1 as n;");
    assert!(answer.starts_with("LOG: raw parse tree: (({RAWSTMT :stmt {SELECTSTMT "), "{answer}");
    let lines: Vec<&str> = answer.lines().collect();
    let cut = lines.iter().position(|l| l.ends_with(":stmt_location 0 :stmt_len"));
    let end = cut.and_then(|at| lines.get(at + 1..at + 3));
    assert_eq!(end, Some(&["13})", ")"][..]), "{answer}");
    assert!(lines.iter().skip(1).all(|line| line.len() < 80), "{answer}");
    c.send("set debug_print_raw_parse = off");
    c.send("set debug_print_parse = on; set debug_print_rewritten = on; set debug_print_plan = on");
    let titles = |answer: &str| {
        let of = |line: &str| Some(line.strip_prefix("LOG: ")?.split_once(": (")?.0.to_owned());
        answer.lines().filter_map(of).collect::<Vec<_>>()
    };
    let (analyzed, rewritten) = ("parse tree", "rewritten parse tree");
    assert_eq!(titles(&c.send("select 1")), [analyzed, rewritten, "plan"]);
    assert_eq!(titles(&c.send("show work_mem")), [analyzed, rewritten]);
    let block = c.send("do $$ begin perform count(*) from pg_am; end $$");
    assert_eq!(titles(&block), [analyzed, rewritten, analyzed, rewritten, "plan"]);
}
