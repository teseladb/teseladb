//! `COPY` with the expressions of a table, whose values are those that the reference gives.

use teseladb_sqlwire::rel::frame::Message;

use crate::core::Coming;
use crate::statements::Client;

/// Sends a `COPY FROM STDIN` with its lines and gives what comes back.
fn copy(c: &mut Client, text: &str, lines: &str) -> String {
    let data = Message { tag: b'd', body: lines.as_bytes().to_vec() };
    let done = Message { tag: b'c', body: Vec::new() };
    c.port.coming.borrow_mut().extend([data, done].map(|m| (0, Coming::Message(m))));
    let said = c.send(text);
    assert!(c.port.coming.borrow().is_empty(), "{text}: {said}");
    said
}

#[test]
fn the_calls_of_a_default_and_of_the_condition_have_all_their_arguments() {
    let mut c = Client::new();
    let made = [
        "create function p(a int, b int default 7, c int default 100) returns int language sql immutable as 'select a - b + c'",
        "create table t(a int, d int default p(1), e int default p(b => 1, a => 5, c => 0))",
    ];
    for text in made {
        assert!(!c.send(text).contains("ERROR"), "{text}");
    }
    let some = "copy t (a) from stdin where p(b => 1, a => a) > 101";
    assert_eq!(copy(&mut c, some, "1\n2\n3\n"), "[COPY 1]\n");
    assert_eq!(copy(&mut c, "copy t from stdin with (default 'D')", "9\tD\tD\n"), "[COPY 1]\n");
    assert_eq!(c.send("select * from t order by a"), "a|d|e\n3|94|4\n9|94|4\n[SELECT 2]\n");
}
