//! What a client sees of the storage of a node, from the text of its statements to the rows that come back.

use std::fmt::Write as _;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::sync::mpsc;

use teseladb_names::rel::PRODUCT_LOWER as NAME;

use crate::serve_all;

/// A client of a node of its own.
struct Client(TcpStream);

impl Client {
    fn new() -> Client {
        let (tell, told) = mpsc::channel::<SocketAddr>();
        // It goes with the process of the tests.
        std::thread::spawn(move || serve_all(0, move |address| tell.send(address).unwrap()));
        Client::at(told.recv().unwrap().port())
    }

    /// Another client of the same node.
    fn beside(&self) -> Client {
        Client::at(self.0.peer_addr().unwrap().port())
    }

    fn at(port: u16) -> Client {
        let mut client = Client(TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap());
        let start = format!("\0\x03\0\0user\0{NAME}\0database\0{NAME}\0\0");
        client.put(&[], start.as_bytes());
        client.answer();
        client
    }

    fn put(&mut self, tag: &[u8], body: &[u8]) {
        let len = u32::try_from(body.len() + 4).unwrap().to_be_bytes();
        self.0.write_all(&[tag, &len, body].concat()).unwrap();
    }

    /// The rows and errors until the node is ready for more, a line for each.
    fn answer(&mut self) -> String {
        let mut out = String::new();
        loop {
            let mut head = [0; 5];
            self.0.read_exact(&mut head).unwrap();
            let len = u32::from_be_bytes([head[1], head[2], head[3], head[4]]);
            let mut body = vec![0; len as usize - 4];
            self.0.read_exact(&mut body).unwrap();
            match head[0] {
                b'D' => writeln!(out, "{}", row(&body)).unwrap(),
                b'E' => writeln!(out, "{}", message(&body)).unwrap(),
                b'Z' => return out,
                _ => {}
            }
        }
    }

    fn send(&mut self, text: &str) -> String {
        self.put(b"Q", &[text.as_bytes(), b"\0"].concat());
        self.answer()
    }

    /// Sends what has to give neither rows nor errors.
    fn run(&mut self, text: &str) {
        assert_eq!(self.send(text), "", "{text}");
    }
}

fn row(body: &[u8]) -> String {
    let (count, mut rest) = body.split_first_chunk::<2>().unwrap();
    let mut values = Vec::new();
    for _ in 0..u16::from_be_bytes(*count) {
        let (len, after) = rest.split_first_chunk::<4>().unwrap();
        rest = after;
        values.push(match usize::try_from(i32::from_be_bytes(*len)) {
            Ok(len) => {
                let (value, after) = rest.split_at(len);
                rest = after;
                String::from_utf8(value.to_vec()).unwrap()
            }
            Err(_) => "null".to_owned(),
        });
    }
    values.join("|")
}

/// The text of an error.
fn message(body: &[u8]) -> String {
    let mut fields = body.split(|b| *b == 0);
    let text = fields.find_map(|f| f.strip_prefix(b"M")).unwrap();
    format!("ERROR: {}", String::from_utf8_lossy(text))
}

#[test]
fn a_transaction_sees_what_it_has_just_written_to_a_table_of_the_session() {
    let mut c = Client::new();
    c.run("begin");
    c.run("create temp table a (id int primary key, n int)");
    c.run("insert into a values (0, 5), (1, 6)");
    assert_eq!(c.send("select * from a"), "0|5\n1|6\n");
    c.run("set enable_seqscan = off");
    assert_eq!(c.send("select n from a where id = 1"), "6\n");
    c.run("savepoint x");
    c.run("update a set n = n + 1");
    c.run("insert into a values (2, 0)");
    // A command does not see the rows it writes.
    c.run("insert into a select id + 10, n from a");
    assert_eq!(c.send("select count(*), sum(n) from a"), "6|26\n");
    c.run("rollback to x");
    assert_eq!(c.send("select * from a"), "0|5\n1|6\n");
    c.run("commit");
    assert_eq!(c.send("select * from a"), "0|5\n1|6\n");
    c.run("begin");
    c.run("delete from a where id = 0");
    assert_eq!(c.send("select id from a"), "1\n");
    c.run("rollback");
    assert_eq!(c.send("select id from a"), "0\n1\n");
}

/// The leases last for a minute of the ranges, which these changes of the schema take between them.
#[test]
fn the_leases_are_renewed_though_the_schema_changes_all_the_time() {
    let mut client = Client::new();
    let start = client.send("select extract(epoch from clock_timestamp())::int8");
    let passed = format!("select extract(epoch from clock_timestamp())::int8 - {start} > 70");
    while client.send(&passed) == "f\n" {
        client.run("create table d1 (id int)");
        client.run("drop table d1");
    }
}

#[test]
fn a_session_is_seen_with_its_user_and_its_database() {
    let mut c = Client::new();
    let seen = c.send("select usename, datname from pg_stat_activity where pid = pg_backend_pid()");
    assert_eq!(seen, format!("{NAME}|{NAME}\n"));
}

#[test]
fn an_index_made_concurrently_waits_for_who_reads_at_an_older_snapshot() {
    let mut reader = Client::new();
    reader.run("create table t (a int)");
    reader.run("insert into t values (1)");
    let (mut waits, mut looks) = (reader.beside(), reader.beside());
    reader.run("begin isolation level repeatable read");
    assert_eq!(reader.send("select 1"), "1\n");
    waits.put(b"Q", b"create index concurrently i on t (a)\0");
    let state =
        "select indisvalid from pg_index join pg_class on oid = indexrelid where relname = 'i'";
    while looks.send(state).is_empty() {}
    for _ in 0..100 {
        assert_eq!(looks.send(state), "f\n");
    }
    reader.run("commit");
    assert_eq!(waits.answer(), "");
    assert_eq!(looks.send(state), "t\n");
}

#[test]
fn a_cancellation_that_comes_between_two_statements_stops_neither() {
    let mut idle = Client::new();
    let mut other = idle.beside();
    let pid = idle.send("select pg_backend_pid()");
    assert_eq!(other.send(&format!("select pg_cancel_backend({pid})")), "t\n");
    assert_eq!(idle.send("select 1"), "1\n");
}

#[test]
fn a_statement_whose_types_change_writes_its_rows_and_cannot_read_its_old_values() {
    let mut c = Client::new();
    c.run("create table part (a int, b text)");
    c.run("create table kept (r part)");
    c.run("create type pair as (b bytea)");
    c.run("create table said (s text)");
    // It stops with its rows made, until the other client lets it go.
    c.run(
        "create function stop() returns int language plpgsql as \
         $$ begin perform pg_advisory_xact_lock(1); return 1; end $$",
    );
    c.run(
        "create function say() returns text language plpgsql as \
         $$ declare v pair := row('\\x4649'::bytea); begin perform stop(); return v::text; end $$",
    );
    let writes = [
        (
            "insert into kept select r from (select row(1, 'x')::part as r offset 0) t where stop() = 1",
            "alter table part add column c int",
            "",
            "select r, (r).b, (r).c is null from kept",
            "(1,x,)|x|t\n",
        ),
        (
            "insert into said select say()",
            "alter type pair alter attribute b type text",
            "ERROR: row type of datum tuple was altered after the datum's creation\n",
            "select s from said",
            "",
        ),
    ];
    for (write, change, written, read, answer) in writes {
        assert_eq!(c.send("select pg_advisory_lock(1)"), "\n");
        let mut other = c.beside();
        let writer = std::thread::spawn(move || other.send(write));
        while c.send("select count(*) from pg_locks where not granted") == "0\n" {}
        c.run(change);
        assert_eq!(c.send("select pg_advisory_unlock(1)"), "t\n");
        assert_eq!(writer.join().unwrap(), written, "{write}");
        assert_eq!(c.send(read), answer);
        assert_eq!(c.beside().send(read), answer);
    }
}

#[test]
fn who_waits_for_a_transaction_goes_on_when_it_ends() {
    let mut reader = Client::new();
    reader.run("create table whole (a int) partition by list (a)");
    reader.run("create table part partition of whole for values in (1)");
    reader.run("insert into whole values (1)");
    let (mut waits, mut looks) = (reader.beside(), reader.beside());
    reader.run("begin");
    assert_eq!(reader.send("select a from whole"), "1\n");
    waits.put(b"Q", b"alter table whole detach partition part concurrently\0");
    let waiting = "select mode from pg_locks where locktype = 'virtualxid' and not granted";
    while looks.send(waiting).is_empty() {}
    assert_eq!(looks.send(waiting), "ShareLock\n");
    reader.run("commit");
    assert_eq!(waits.answer(), "");
    assert_eq!(looks.send("select a from whole"), "");
}

/// The functions of the library that the regression tests load, with the values of their outputs.
#[test]
fn a_node_has_the_library_of_the_regression_tests() {
    let mut c = Client::new();
    let mut make = |what: &str| {
        c.run(&format!("create function {what} as '/lib/regress.so' language c strict"));
    };
    make("binary_coercible(oid, oid) returns bool");
    make("test_enc_setup() returns void");
    make("test_enc_conversion(bytea, name, name, bool, validlen out int, result out bytea)");
    make("test_bytea_to_text(bytea) returns text");
    make("test_mblen_func(text, text, text, int) returns int");
    make("test_valid_server_encoding(text) returns bool");
    make("test_pglz_compress(bytea) returns bytea");
    make("test_pglz_decompress(bytea, int, bool) returns bytea");
    make("test_pg_locale_apis(oid) returns void");
    make("test_translation() returns void");
    make("expanded_record_identity(anyelement) returns anyelement");
    make("expanded_record_info(anyelement) returns text");
    make("expanded_record_field_text(anyelement, int) returns text");
    make("make_tuple_unversioned(anyelement) returns anyelement");
    make("interpt_pp(path, path) returns point");
    make("reverse_name(name) returns name");
    make("test_relpath() returns void");
    assert_eq!(
        c.send(
            "select binary_coercible('varchar'::regtype, 'text'::regtype), binary_coercible(23, 25)"
        ),
        "t|f\n"
    );
    assert_eq!(
        c.send("select test_enc_setup(), test_translation(), test_pg_locale_apis(950)"),
        "||\n"
    );
    assert_eq!(
        c.send(r"select * from test_enc_conversion('\x66e8b1a1ff', 'utf8', 'utf8', true)"),
        "4|\\x66e8b1a1\n"
    );
    assert_eq!(
        c.send(r"select * from test_enc_conversion('\x66e8b1a1ff', 'utf8', 'utf8', false)"),
        "ERROR: invalid byte sequence for encoding \"UTF8\": 0xff\n"
    );
    assert_eq!(
        c.send(r"select * from test_enc_conversion('\x66c3bc', 'utf8', 'latin1', false)"),
        "3|\\x66fc\n"
    );
    let length = |how: &str| {
        format!(r"select test_mblen_func('{how}', 'UTF8', 'caf' || test_bytea_to_text('\xc3'), 3)")
    };
    assert_eq!(c.send(&length("pg_mblen_unbounded")), "2\n");
    assert_eq!(
        c.send(&length("pg_mblen_with_len")),
        "ERROR: invalid byte sequence for encoding \"UTF8\": 0xc3\n"
    );
    assert_eq!(
        c.send("select test_valid_server_encoding('utf8'), test_valid_server_encoding('sjis')"),
        "t|f\n"
    );
    let bytes = "decode(repeat('abcd', 100), 'escape')";
    let back = |size: i32, is_whole: bool| {
        format!(
            "select test_pglz_decompress(test_pglz_compress({bytes}), {size}, {is_whole}) = {bytes}"
        )
    };
    assert_eq!(c.send(&back(400, true)), "t\n");
    assert_eq!(c.send(&back(500, false)), "t\n");
    assert_eq!(c.send(&back(100, false)), "f\n");
    assert_eq!(c.send(&back(500, true)), "ERROR: pglz_decompress failed\n");
    assert_eq!(c.send(r"select length(test_pglz_decompress('\x01', 1024, false))"), "0\n");
    c.run("create type pair as (a int, b text)");
    assert_eq!(
        c.send(
            "select expanded_record_info(row(1, 'named')::pair), expanded_record_info(row(2, 'x'))"
        ),
        "type pair, typmod is default: yes, natts 2|type record, typmod is default: no, natts 2\n"
    );
    assert_eq!(
        c.send("select expanded_record_identity(row(3, 'x')::pair), expanded_record_field_text(row(5, 'field')::pair, 2)"),
        "(3,x)|field\n"
    );
    assert_eq!(
        c.send("select make_tuple_unversioned(row(3, 'x')::pair)"),
        "ERROR: row type of datum tuple was altered after the datum's creation\n"
    );
    assert_eq!(
        c.send("select interpt_pp('[(0,0),(2,2)]', '[(0,2),(2,0)]'), reverse_name('abc')"),
        "(1,1)|cba\n"
    );
    assert_eq!(
        c.send("select test_relpath()"),
        "ERROR: this server has nothing that test_relpath tries\n"
    );
}

#[test]
fn the_types_of_the_library_of_the_regression_tests_are_read_and_written() {
    let mut c = Client::new();
    for (name, input, output, layout) in [
        ("widget", "widget_in", "widget_out", "internallength = 24, alignment = double"),
        ("city_budget", "int44in", "int44out", "internallength = 16, element = int4"),
    ] {
        c.run(&format!("create type {name}"));
        for (what, function) in [
            (format!("{input}(cstring) returns {name}"), input),
            (format!("{output}({name}) returns cstring"), output),
        ] {
            let language = "language c strict immutable";
            c.run(&format!("create function {what} as 'regress', '{function}' {language}"));
        }
        c.run(&format!("create type {name} (input = {input}, output = {output}, {layout})"));
    }
    assert_eq!(
        c.send("select '(1,2.5,3)'::widget, ' 12, 34'::city_budget"),
        "(1,2.5,3)|12,34,0,0\n"
    );
    assert_eq!(
        c.send("select '(1,2)'::widget"),
        "ERROR: invalid input syntax for type widget: \"(1,2)\"\n"
    );
}

#[test]
fn a_partition_that_is_being_detached_is_read_by_who_does_not_see_it_yet() {
    let mut c = Client::new();
    c.run("create table p (a int) partition by list (a)");
    c.run("create table p1 partition of p for values in (1)");
    c.run("create table p2 partition of p for values in (2)");
    c.run("insert into p values (1), (2)");
    c.run("begin isolation level repeatable read");
    assert_eq!(c.send("select * from p order by a"), "1\n2\n");
    let mut other = c.beside();
    let detach = "alter table p detach partition p2 concurrently";
    let writer = std::thread::spawn(move || other.send(detach));
    let mut third = c.beside();
    let pending = "select count(*) from pg_inherits where inhdetachpending";
    while third.send(pending) == "0\n" {
        assert!(!writer.is_finished(), "the command ended before the other transaction");
    }
    assert_eq!(c.send("select * from p order by a"), "1\n2\n");
    assert_eq!(third.send("select * from p order by a"), "1\n");
    c.run("commit");
    assert_eq!(writer.join().unwrap(), "");
    assert_eq!(c.send("select * from p order by a"), "1\n");
    assert_eq!(c.send("select * from p2"), "2\n");
}
