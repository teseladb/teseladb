//! `redactClientLogData` end to end (013 T038, FR-027): a node started with `--redactClientLogData` writes the statements
//! that its settings ask for, and the errors, without the values of its clients: neither those of the rows, nor the texts
//! and the vectors of a search (026 FR-108, T108). Without the option it writes them as they came.
#![cfg(target_os = "linux")]

mod started;

use std::path::Path;
use std::time::{Duration, Instant};

use started::rel_client::Client;
use started::{READY_WAIT, dir, start_with};

/// A value of the rows that the log must not hold.
const SECRET: &str = "secret-value-of-a-client";
/// The text of a search, neither.
const QUERY_TEXT: &str = "secret-query-text-of-a-client";
/// A component of a vector, neither.
const COMPONENT: &str = "0.3141592653";
/// The last statement: once the log has it, it has the ones before.
const LAST: &str = "select count(*) from the_last_one";

/// What the log of a node started with `extra` holds once some statements with values were written to it.
fn written(name: &str, extra: &[&str]) -> String {
    let d = dir(name);
    let log = d.0.join("node.log");
    let node = start_with(&d.0.join("data"), &log, &[&["--insecure"], extra].concat());
    let mut c = Client::new(node.sql);
    c.run("create table c (id int primary key, a text unique, v vector(3))");
    c.run("create table the_last_one ()");
    c.run("set log_statement = 'all'");
    c.run("set log_min_duration_statement = 0");
    c.run(&format!("insert into c values (1, '{SECRET}', '[{COMPONENT},0.27,0.14]')"));
    // An error whose detail has the value of the row.
    let twice = c.attempt(&format!("insert into c values (2, '{SECRET}', null)"));
    assert!(twice.unwrap_err().starts_with("23505"));
    c.run(&format!("select id from c order by v <-> '[{COMPONENT},0.27,0.14]' limit 1"));
    c.run(&format!(
        "select id from c where to_tsvector('simple', a) @@ plainto_tsquery('{QUERY_TEXT}')"
    ));
    c.run(LAST);
    let text = has(&log, LAST);
    drop(c);
    drop(node);
    text
}

/// The log, once it has `line`.
fn has(log: &Path, line: &str) -> String {
    let until = Instant::now() + READY_WAIT;
    loop {
        let text = std::fs::read_to_string(log).unwrap();
        if text.contains(line) {
            return text;
        }
        assert!(Instant::now() < until, "no {line} in {text}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_redacting_node_logs_no_value_of_its_clients() {
    let text = written("redacted", &["--redactClientLogData"]);
    assert!(text.contains("insert into c values"), "{text}");
    assert!(text.contains("order by v <->"), "{text}");
    assert!(text.contains("duplicate key"), "{text}");
    for value in [SECRET, QUERY_TEXT, COMPONENT] {
        assert!(!text.contains(value), "{value} is in the log: {text}");
    }
}

#[test]
fn a_node_that_was_not_told_to_hide_them_logs_the_values() {
    let text = written("shown", &[]);
    for value in [SECRET, QUERY_TEXT, COMPONENT] {
        assert!(text.contains(value), "no {value} in the log: {text}");
    }
}
