//! The models of the node by the port of the SQL (038 FR-006, 026 FR-078): those of a provider are for a superuser, and what
//! is sent to it is in the audit without the text. Those of the cluster are for every role. A row of an index with a model
//! has its vector when it is written, or is not written. The provider is a local fake over TLS.
#![cfg(target_os = "linux")]

#[path = "common/admin.rs"]
mod admin;
#[path = "common/blocking_tls.rs"]
mod blocking_tls;
#[path = "common/mod.rs"]
mod common;
#[path = "common/embed.rs"]
mod embed;
#[path = "common/fake_provider.rs"]
mod fake_provider;
#[path = "common/rel_client.rs"]
mod rel_client;

use std::time::{Duration, Instant};

use admin::Admin;
use common::{DataDir, until};
use fake_provider::{
    DIMS, MODEL, Mode, NodeLog, RERANK, RERANK_MODEL, documents_asked, rerank_score, set_mode,
    setup_waiting, setup_with, start, start_shaped, test_key,
};
use rel_client::Client;
use teseladb_auth::audit::{Destination, Format};
use teseladb_names::rel::PRODUCT_LOWER;
use teseladb_server::audit_log::{AuditLog, AuditOpts};

/// A node reads the limits of its databases again after this long at most.
const LIMITS_ARE_READ: Duration = Duration::from_secs(31);

/// What the pets are asked for by their meaning.
const NEAREST: &str = "select id from pets where body @@@ tesela_semantic('cat', 10) order by tesela_score(pets) desc";

/// The lines of the audit at `path` of the kind `atype`.
fn lines(path: &str, atype: &str) -> Vec<String> {
    let mark = format!(r#""atype" : "{atype}""#);
    let all = std::fs::read_to_string(path).unwrap_or_default();
    all.lines().filter(|l| l.contains(&mark)).map(str::to_owned).collect()
}

/// A table with an index of the provider's model.
fn pets(c: &mut Client) {
    c.values("create table pets (id int primary key, body text)");
    c.values(&format!("create index on pets using tesela_search (body) with (model = '{MODEL}')"));
}

#[test]
fn the_models_of_a_provider_are_for_a_superuser_and_leave_their_lines() {
    let _log = NodeLog;
    let dir = DataDir::new("rel-models");
    std::fs::create_dir_all(&dir.0).unwrap();
    let path = dir.0.join("audit.json").to_str().unwrap().to_owned();
    let opts = AuditOpts {
        destination: Some(Destination::File.name().to_owned()),
        format: Some(Format::Json.name().to_owned()),
        path: Some(path.clone()),
        ..AuditOpts::default()
    };
    let audit = AuditLog::open(&opts).unwrap();
    let (node, mut c, asked, _control) = setup_with(move || {
        start_shaped(move |mut cfg| {
            cfg.service.audit = audit;
            cfg
        })
    });
    let set = until("the line of the provider", || lines(&path, "setEmbeddingProvider").pop());
    assert!(set.contains(r#""name" : "remote""#), "{set}");

    let ask = format!("select cardinality(tesela_embed('{MODEL}', 'cat secretword', true))");
    assert_eq!(c.values(&ask), [DIMS.to_string()]);
    let used = until("the line of the use", || lines(&path, "embeddingModelUse").pop());
    let want =
        format!(r#""source" : "embed", "model" : "{MODEL}", "provider" : "remote", "texts" : 1"#);
    assert!(used.contains(&want), "{used}");

    // Its rerank model gives each row the score the provider answers.
    let texts = ["car car car", "cat and dog", "dog", "a cat in a car"];
    c.values("create table c (id int primary key, t text)");
    for (id, text) in texts.iter().enumerate() {
        c.values(&format!("insert into c values ({id}, '{text}')"));
    }
    let score = format!("select tesela_rerank('{RERANK_MODEL}', 'cat dog', t) from c");
    let scores = c.values(&format!("{score} order by id"));
    let scores: Vec<f64> = scores.iter().map(|s| s.parse().unwrap()).collect();
    assert_eq!(scores, texts.map(|t| rerank_score("cat dog", t)));
    let sent: usize =
        asked.lock().unwrap().iter().filter(|(m, _)| m == RERANK).map(|(_, t)| t.len()).sum();
    assert_eq!(sent, texts.len());
    let source = r#""source" : "rerank""#;
    until("the line of the scores", || {
        lines(&path, "embeddingModelUse").iter().any(|l| l.contains(source)).then_some(())
    });

    assert_eq!(c.failure("select tesela_embed('none', 'a')"), "42704");
    c.values("create role ana login");
    c.values("grant select on c to ana");
    let (mut ana, _) = Client::enter(node.rel_addrs()[0], "ana");
    for text in [&ask, &score] {
        assert_eq!(ana.failure(text), "42501", "{text}");
    }
    Admin::of(node.admin_addr()).load(embed::MODEL, &embed::static_file());
    let of_cluster = format!("select cardinality(tesela_embed('{}', 'gato negro'))", embed::MODEL);
    assert_eq!(ana.values(&of_cluster), ["4"]);

    // With a token a second, the text after one of several waits, and the time of the statement goes on.
    c.values(&format!(
        "alter database {PRODUCT_LOWER} set teseladb.embedding_tokens_per_second = 1"
    ));
    c.values(&format!("select pg_sleep({})", LIMITS_ARE_READ.as_secs()));
    ana.values(&of_cluster);
    ana.values("set statement_timeout = '200ms'");
    let another = of_cluster.replace("gato negro", "perro blanco");
    assert_eq!(ana.failure(&another), "57014");
    ana.values("reset statement_timeout");
    c.values(&another);
    let asked = Instant::now();
    assert_eq!(ana.values(&another), ["4"]);
    assert!(asked.elapsed() > Duration::from_millis(500), "{:?}", asked.elapsed());

    let all = std::fs::read_to_string(&path).unwrap();
    for secret in ["secretword", "a cat in a car", &test_key(1), &test_key(2)] {
        assert!(!all.contains(secret), "a text or a key in the audit");
    }
    node.stop();
}

#[test]
fn a_row_is_embedded_once_when_its_text_changes_and_never_when_it_goes() {
    let _log = NodeLog;
    let (node, mut c, asked, _control) = setup_with(start);
    pets(&mut c);
    c.values("insert into pets values (1, 'cat'), (2, 'dog dog'), (3, 'car')");
    let mut sent = documents_asked(&asked);
    sent.sort();
    assert_eq!(sent, ["car", "cat", "dog dog"]);
    assert_eq!(c.values(NEAREST)[0], "1");
    c.values("update pets set body = 'cat cat' where id = 2");
    c.values("delete from pets where id = 1");
    assert_eq!(documents_asked(&asked)[3..], ["cat cat"]);
    assert_eq!(c.values(NEAREST)[0], "2");
    // What a transaction leaves undone has no vector either.
    c.values("begin");
    c.values("insert into pets values (4, 'cat')");
    c.values("rollback");
    assert_eq!(c.values(NEAREST), ["2", "3"]);
    node.stop();
}

#[test]
fn a_provider_that_fails_makes_its_statement_fail_and_keeps_nothing_of_it() {
    let _log = NodeLog;
    let (node, mut c, _asked, control) = setup_with(start);
    pets(&mut c);
    c.values("insert into pets values (1, 'cat')");
    let down = Mode::Fail { status: 503, message: "overloaded".to_owned() };
    set_mode(&control, down);
    c.values("set statement_timeout = '20s'");
    let insert = "insert into pets values (2, 'dog'), (3, 'car')";
    let state = c.failure(insert);
    assert!(["08006", "57014"].contains(&state.as_str()), "{state}");
    // The rows written before are there, and are found: the provider still answers the queries.
    assert_eq!(c.values("select id from pets"), ["1"]);
    assert_eq!(c.values(NEAREST), ["1"]);
    set_mode(&control, Mode::Reject { word: "bad".to_owned() });
    c.failure("insert into pets values (4, 'bad dog')");
    c.values(insert);
    assert_eq!(c.values("select id from pets order by id"), ["1", "2", "3"]);
    set_mode(&control, Mode::Answer);
    c.values("insert into pets values (4, 'bad dog')");
    node.stop();
}

/// How long the provider of the cases of a slow one has to answer.
const PATIENT_MS: i32 = 60_000;
/// Whoever waits for a transaction undoes it once it says nothing for 5 seconds.
const SLOW: Duration = Duration::from_secs(8);

/// Waits until the provider holds a request of `c`, whose statement was sent.
fn is_held(looks: &mut Client, backend: &str) {
    let asks = format!("select state from pg_stat_activity where pid = {backend}");
    until("the statement runs", || (looks.values(&asks) == ["active"]).then_some(()));
    std::thread::sleep(Duration::from_millis(500));
}

#[test]
fn a_transaction_goes_on_while_a_slow_provider_answers() {
    let _log = NodeLog;
    let (node, mut c, _asked, control) = setup_waiting(start, PATIENT_MS);
    pets(&mut c);
    c.values("create table counts (id int primary key, n int)");
    c.values("insert into counts values (1, 0), (2, 0)");
    let scored =
        format!("update counts set n = tesela_rerank('{RERANK_MODEL}', 'cat', 'cat') where id = 2");
    for (statement, count) in
        [("insert into pets values (1, 'cat')", "11"), (scored.as_str(), "22")]
    {
        c.values("begin");
        c.values("update counts set n = n + 1 where id = 1");
        set_mode(&control, Mode::Hold);
        c.send(statement);
        // Another transaction waits for the row, and would undo the one that has it if it said nothing.
        let mut other = Client::new(node.rel_addrs()[0]);
        other.send("update counts set n = n + 10 where id = 1");
        std::thread::sleep(SLOW);
        set_mode(&control, Mode::Answer);
        let answer = c.answer();
        assert_eq!(rel_client::state(&answer), None, "{statement}: {answer:?}");
        c.values("commit");
        let answer = other.answer();
        assert_eq!(rel_client::state(&answer), None, "{statement}: {answer:?}");
        assert_eq!(c.values("select n from counts where id = 1"), [count]);
    }
    assert_eq!(c.values("select id from pets"), ["1"]);
    node.stop();
}

#[test]
fn a_statement_that_waits_for_a_provider_is_cancelled() {
    let _log = NodeLog;
    let (node, mut c, _asked, control) = setup_waiting(start, PATIENT_MS);
    pets(&mut c);
    let backend = c.one("select pg_backend_pid()");
    let mut other = Client::new(node.rel_addrs()[0]);
    set_mode(&control, Mode::Hold);
    let scored = format!("select tesela_rerank('{RERANK_MODEL}', 'cat', 'cat')");
    for statement in ["insert into pets values (1, 'cat')", &scored] {
        c.send(statement);
        is_held(&mut other, &backend);
        let asked = Instant::now();
        assert_eq!(other.one(&format!("select pg_cancel_backend({backend})")), "t");
        let answer = c.answer();
        assert_eq!(rel_client::state(&answer).as_deref(), Some("57014"), "{statement}: {answer:?}");
        assert!(asked.elapsed() < Duration::from_secs(5), "{:?}", asked.elapsed());
    }
    set_mode(&control, Mode::Answer);
    assert_eq!(c.values("select count(*) from pets"), ["0"]);
    node.stop();
}
