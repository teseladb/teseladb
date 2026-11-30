//! What a client cannot make the connection do with hostile input (025 FR-069, security review): counts the
//! messages cannot carry, rows over the size of a message, results bigger than the memory the connection may hold at
//! once, statements before the user is admitted, and more prepared statements or portals than a connection keeps.
//! Each answer is an error and the connection goes on; none panics, since a panic aborts the node.

mod support;

use support::{FakeEngine, Harness, USER, int_column, read_all, sqlstate_of};
use teseladb_auth::scram::{ClientSession, Mechanism};
use teseladb_sqlwire::connection::{
    IDLE_TIMEOUT_MS, MAX_PORTALS, MAX_STATEMENT_BYTES, MAX_STATEMENTS, OUTPUT_HIGH_WATER,
    START_DEADLINE_MS, check_parameters,
};
use teseladb_sqlwire::engine::Column;
use teseladb_sqlwire::messages::{Backend, Frontend, MAX_COUNT, MAX_MESSAGE, Target, TxStatus};
use teseladb_sqlwire::types::{ColumnType, Value};

fn engine() -> FakeEngine {
    FakeEngine::with_user(USER, "admin")
}

#[test]
fn a_result_with_more_columns_than_a_message_counts_is_an_error_and_not_a_panic() {
    let mut engine = engine();
    let wide: Vec<Column> = (0..=MAX_COUNT).map(|i| int_column(&format!("c{i}"))).collect();
    engine.results.insert("SELECT wide".into(), (wide, Vec::new()));
    let mut h = Harness::ready(engine);
    let answer = h.send(&[Frontend::Query("SELECT wide".into())]);
    assert_eq!(sqlstate_of(&answer[0]), Some("54011"), "{:?}", answer.first());
    assert_eq!(answer.last(), Some(&Backend::ReadyForQuery(TxStatus::Idle)));
    assert!(!answer.iter().any(|m| matches!(m, Backend::RowDescription(_))));
}

#[test]
fn a_prepared_statement_with_more_parameters_than_a_message_counts_is_refused_at_its_parse() {
    let text = format!("SELECT {}", vec!["$1"; MAX_COUNT + 1].join(","));
    let mut engine = engine();
    engine.results.insert(text.clone(), (vec![int_column("x")], Vec::new()));
    let mut h = Harness::ready(engine);
    let answer = h.send(&[
        Frontend::Parse { name: "s".into(), query: text, param_types: Vec::new() },
        Frontend::Describe { target: Target::Statement, name: "s".into() },
        Frontend::Sync,
    ]);
    assert_eq!(sqlstate_of(&answer[0]), Some("54000"), "{:?}", answer.first());
    assert_eq!(answer[1..], [Backend::ReadyForQuery(TxStatus::Idle)]);
}

#[test]
fn the_parameter_count_of_a_client_text_is_checked_before_anything_of_its_size_is_made() {
    assert!(check_parameters(MAX_COUNT).is_ok());
    assert_eq!(check_parameters(MAX_COUNT + 1).unwrap_err().code, "54000");
    assert_eq!(check_parameters(usize::MAX).unwrap_err().code, "54000");
}

/// An engine with `SELECT many`, of [`MANY`] rows: several times [`OUTPUT_HIGH_WATER`] once written.
fn many() -> FakeEngine {
    let mut engine = engine();
    let rows = (0..MANY).map(|n| vec![Value::Int64(n)]).collect();
    engine.results.insert("SELECT many".into(), (vec![int_column("n")], rows));
    engine
}

const MANY: i64 = 200_000;

/// Sends `messages` and then goes on while the connection has more to send, as the server does once each piece
/// was written; every piece the connection gave.
fn pieces(h: &mut Harness, messages: &[Frontend]) -> Vec<Vec<u8>> {
    let mut bytes = Vec::new();
    for m in messages {
        m.write(&mut bytes);
    }
    let mut out = vec![h.raw(&bytes)];
    while h.conn.has_pending() {
        out.push(h.raw(&[]));
    }
    out
}

fn data_rows(answer: &[Backend]) -> usize {
    answer.iter().filter(|m| matches!(m, Backend::DataRow(_))).count()
}

#[test]
fn a_big_result_is_sent_in_pieces_of_bounded_size_and_never_held_whole() {
    let mut h = Harness::ready(many());
    let sent = pieces(&mut h, &[Frontend::Query("SELECT many; SELECT n FROM t".into())]);
    assert!(sent.len() > 2, "{} pieces", sent.len());
    let biggest = sent.iter().map(Vec::len).max().unwrap_or(0);
    assert!(biggest < OUTPUT_HIGH_WATER + 64, "a piece of {biggest} bytes");
    let answer: Vec<Backend> = sent.iter().flat_map(|p| read_all(p)).collect();
    assert_eq!(data_rows(&answer), usize::try_from(MANY).unwrap() + 5);
    assert!(answer.contains(&Backend::CommandComplete(format!("SELECT {MANY}"))));
    assert_eq!(answer[answer.len() - 2], Backend::CommandComplete("SELECT 5".into()));
    let ready = answer.iter().filter(|m| matches!(m, Backend::ReadyForQuery(_))).count();
    assert_eq!(ready, 1, "the query ends once, after its last statement");
}

#[test]
fn a_message_after_a_paused_result_waits_for_it() {
    let mut h = Harness::ready(many());
    let mut bytes = Vec::new();
    Frontend::Query("SELECT many".into()).write(&mut bytes);
    Frontend::Query("SELECT n FROM t".into()).write(&mut bytes);
    h.raw(&bytes);
    assert!(h.conn.has_pending());
    let ran: Vec<&str> = h.engine.executed.iter().map(|(s, _)| s.as_str()).collect();
    assert_eq!(ran, ["SELECT many"], "the second query is read after the first ended");
    while h.conn.has_pending() {
        h.raw(&[]);
    }
    assert_eq!(h.engine.executed.len(), 2);
}

#[test]
fn an_execute_without_a_limit_is_sent_in_pieces_and_one_with_a_limit_stops_at_it() {
    let mut h = Harness::ready(many());
    let first = pieces(
        &mut h,
        &[
            Frontend::Parse { name: "s".into(), query: "SELECT many".into(), param_types: vec![] },
            Frontend::Bind {
                portal: "p".into(),
                statement: "s".into(),
                param_formats: vec![],
                params: vec![],
                result_formats: vec![],
            },
            Frontend::Execute { portal: "p".into(), max_rows: 150_000 },
            Frontend::Sync,
        ],
    );
    assert!(first.len() > 2);
    let answer: Vec<Backend> = first.iter().flat_map(|p| read_all(p)).collect();
    assert_eq!(data_rows(&answer), 150_000);
    assert_eq!(answer[answer.len() - 2], Backend::PortalSuspended);
    assert_eq!(answer.last(), Some(&Backend::ReadyForQuery(TxStatus::Idle)));
    let rest =
        pieces(&mut h, &[Frontend::Execute { portal: "p".into(), max_rows: 0 }, Frontend::Sync]);
    let answer: Vec<Backend> = rest.iter().flat_map(|p| read_all(p)).collect();
    assert_eq!(data_rows(&answer), 50_000);
    assert_eq!(answer[answer.len() - 2], Backend::CommandComplete(format!("SELECT {MANY}")));
    assert_eq!(answer.last(), Some(&Backend::ReadyForQuery(TxStatus::Idle)));
}

#[test]
fn a_row_over_the_size_of_a_message_is_an_error_and_not_a_panic() {
    let mut engine = engine();
    let column = Column { name: "s".into(), ty: ColumnType::Utf8 };
    let huge = Value::Utf8("x".repeat(MAX_MESSAGE));
    engine.results.insert("SELECT big".into(), (vec![column], vec![vec![huge]]));
    let mut h = Harness::ready(engine);
    let answer = h.send(&[Frontend::Query("SELECT big".into())]);
    assert!(matches!(answer[0], Backend::RowDescription(_)));
    assert_eq!(sqlstate_of(&answer[1]), Some("54000"), "{:?}", answer.get(1));
    assert_eq!(answer[2..], [Backend::ReadyForQuery(TxStatus::Idle)]);
}

#[test]
fn a_query_sent_with_the_last_proof_waits_until_the_server_admitted_the_user() {
    let mut h = Harness::new(engine());
    h.startup(&[("user", USER)]);
    let mech = Mechanism::ScramSha256;
    let prepared = mech.prepare_password("", support::PASSWORD, false).unwrap();
    let (mut client, first) = ClientSession::start(mech, "", &prepared, "clientnonce");
    let mut initial = b"SCRAM-SHA-256\0".to_vec();
    initial.extend_from_slice(&i32::try_from(first.len()).unwrap().to_be_bytes());
    initial.extend_from_slice(&first);
    let answer = h.send(&[Frontend::Password(initial)]);
    let Some(Backend::AuthenticationSaslContinue(server_first)) = answer.first() else {
        panic!("{answer:?}");
    };
    let last = client.respond(server_first).unwrap();
    // The proof and a query in one write, as a hostile client pipelines them.
    let mut bytes = Vec::new();
    Frontend::Password(last).write(&mut bytes);
    Frontend::Query("SELECT n FROM t".into()).write(&mut bytes);
    let answer = read_all(&h.raw(&bytes));
    assert_eq!(answer.last(), Some(&Backend::ReadyForQuery(TxStatus::Idle)));
    assert!(h.conn.is_ready());
    assert!(h.engine.executed.is_empty(), "no statement before the server admitted the user");
    assert!(h.conn.has_pending(), "the query is kept for the next call");
    // The server admitted the user: the next call, with no bytes, runs it.
    let answer = read_all(&h.raw(&[]));
    assert_eq!(h.engine.executed.len(), 1);
    assert_eq!(answer[answer.len() - 2], Backend::CommandComplete("SELECT 5".into()));
    assert!(!h.conn.has_pending());
}

fn parse(name: &str, query: &str) -> Frontend {
    Frontend::Parse { name: name.into(), query: query.into(), param_types: Vec::new() }
}

fn bind(portal: &str) -> Frontend {
    Frontend::Bind {
        portal: portal.into(),
        statement: "s".into(),
        param_formats: Vec::new(),
        params: Vec::new(),
        result_formats: Vec::new(),
    }
}

#[test]
fn a_connection_that_never_closes_its_prepared_statements_is_refused_more_past_the_limit() {
    let mut h = Harness::ready(engine());
    let mut messages: Vec<Frontend> =
        (1..MAX_STATEMENTS).map(|i| parse(&format!("s{i}"), "SELECT n FROM t")).collect();
    messages.push(parse("", "SELECT n FROM t"));
    messages.push(Frontend::Sync);
    let answer = h.send(&messages);
    assert_eq!(answer.iter().filter(|m| **m == Backend::ParseComplete).count(), MAX_STATEMENTS);
    let answer = h.send(&[parse("one_more", "SELECT n FROM t"), Frontend::Sync]);
    assert_eq!(sqlstate_of(&answer[0]), Some("54000"), "{:?}", answer.first());
    // The unnamed statement takes the place of the one before it, so it is not one more.
    let answer = h.send(&[parse("", "SELECT n FROM t"), Frontend::Sync]);
    assert_eq!(answer[0], Backend::ParseComplete);
}

#[test]
fn prepared_statements_hold_a_bounded_amount_of_text() {
    let mut h = Harness::ready(engine());
    let big = format!("SET x = '{}'", "a".repeat(8 << 20));
    let fits = MAX_STATEMENT_BYTES / big.len();
    for i in 0..fits {
        let answer = h.send(&[parse(&format!("s{i}"), &big), Frontend::Sync]);
        assert_eq!(answer[0], Backend::ParseComplete, "statement {i}");
    }
    let answer = h.send(&[parse("past", &big), Frontend::Sync]);
    assert_eq!(sqlstate_of(&answer[0]), Some("54000"), "{:?}", answer.first());
}

#[test]
fn a_connection_that_never_closes_its_portals_is_refused_more_past_the_limit() {
    let mut h = Harness::ready(engine());
    let mut messages = vec![parse("s", "SELECT n FROM t")];
    messages.extend((0..MAX_PORTALS).map(|i| bind(&format!("p{i}"))));
    messages.push(Frontend::Sync);
    let answer = h.send(&messages);
    assert_eq!(answer.iter().filter(|m| **m == Backend::BindComplete).count(), MAX_PORTALS);
    let answer = h.send(&[bind("one_more"), Frontend::Sync]);
    assert_eq!(sqlstate_of(&answer[0]), Some("54000"), "{:?}", answer.first());
    // A portal bound again keeps its place.
    let answer = h.send(&[bind("p0"), Frontend::Sync]);
    assert_eq!(answer[0], Backend::BindComplete);
}

#[test]
fn the_deadline_is_the_start_until_the_user_is_in_and_then_the_idle_limit_from_the_last_bytes() {
    let starting = Harness::new(engine());
    assert_eq!(starting.conn.deadline_ms(), START_DEADLINE_MS);
    let mut h = Harness::ready(engine());
    assert_eq!(h.conn.deadline_ms(), IDLE_TIMEOUT_MS);
    h.now = 300_000;
    h.send(&[Frontend::Query("SELECT n FROM t".into())]);
    assert_eq!(h.conn.deadline_ms(), 300_000 + IDLE_TIMEOUT_MS, "each message moves it");
}

#[test]
fn a_proof_with_nothing_after_it_leaves_nothing_pending() {
    let h = Harness::ready(engine());
    assert!(!h.conn.has_pending());
}
