//! What a client sees of the storage of a node, from the text of its statements to the rows that come back.

mod crew;

use std::fmt::Write as _;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpStream};
use std::time::{Duration, Instant};

use teseladb_names::rel::PRODUCT_LOWER as NAME;

use crate::{open, serve_all};

/// A client of a node of its own.
struct Client(TcpStream);

impl Client {
    fn new() -> Client {
        let (socket, address) = open(0).unwrap();
        // It goes with the process of the tests.
        std::thread::spawn(move || serve_all(socket, || ()));
        Client::at(address.port())
    }

    /// Another client of the same node.
    fn beside(&self) -> Client {
        Client::at(self.0.peer_addr().unwrap().port())
    }

    fn at(port: u16) -> Client {
        let mut client = Client::entering(port, NAME);
        client.answer();
        client
    }

    /// A client that asks for a database and does not wait for the answer.
    fn entering(port: u16, database: &str) -> Client {
        let mut client = Client(TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap());
        let start = format!("\0\x03\0\0user\0{NAME}\0database\0{database}\0\0");
        client.put(&[], start.as_bytes());
        client
    }

    /// Reads until the node closes the connection.
    fn ends(mut self) {
        // One that is cut while it is written to is closed too.
        let _ = self.0.read_to_end(&mut Vec::new());
    }

    /// Asks until the answer is yes.
    fn waits_for(&mut self, question: &str) {
        let since = Instant::now();
        while self.send(question) != "t\n" {
            assert!(since.elapsed() < Duration::from_secs(120), "{question}");
        }
    }

    /// Changes what all the databases share, twice for each name: one that nobody lets go of stops the second change.
    fn changes_what_is_shared(&mut self, name: &str) {
        self.run("set statement_timeout = '20s'");
        for _ in 0..2 {
            self.run(&format!("create role {name}"));
            self.run(&format!("drop role {name}"));
        }
        self.run("reset statement_timeout");
    }

    fn put(&mut self, tag: &[u8], body: &[u8]) {
        let len = u32::try_from(body.len() + 4).unwrap().to_be_bytes();
        self.0.write_all(&[tag, &len, body].concat()).unwrap();
    }

    /// The next message: its tag and what it has.
    fn next(&mut self) -> (u8, Vec<u8>) {
        let mut head = [0; 5];
        self.0.read_exact(&mut head).unwrap();
        let len = u32::from_be_bytes([head[1], head[2], head[3], head[4]]);
        let mut body = vec![0; len as usize - 4];
        self.0.read_exact(&mut body).unwrap();
        (head[0], body)
    }

    /// The rows and errors until the node is ready for more, a line for each.
    fn answer(&mut self) -> String {
        let mut out = String::new();
        loop {
            match self.next() {
                (b'D', body) => writeln!(out, "{}", row(&body)).unwrap(),
                (b'E', body) => writeln!(out, "{}", message(&body)).unwrap(),
                (b'Z', _) => return out,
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

/// The text of an error, with its context when it has one.
fn message(body: &[u8]) -> String {
    let field = |tag: &[u8]| {
        let text = body.split(|b| *b == 0).find_map(|f| f.strip_prefix(tag));
        text.map(String::from_utf8_lossy)
    };
    let context = field(b"W").map_or_else(String::new, |w| format!(" CONTEXT: {w}"));
    format!("ERROR: {}{context}", field(b"M").unwrap())
}

#[test]
fn a_port_that_another_has_is_an_error_before_anything_starts() {
    let (_socket, address) = open(0).unwrap();
    let taken = open(address.port()).unwrap_err();
    assert_eq!(taken.kind(), std::io::ErrorKind::AddrInUse);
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

/// Whoever changes the schema waits for the statements that work at an older version of it, not for a session that is gone.
#[test]
fn a_session_that_ends_in_any_way_holds_back_no_change_of_the_schema() {
    let mut c = Client::new();
    let port = c.0.peer_addr().unwrap().port();
    Client::entering(port, "nowhere").ends();
    c.changes_what_is_shared("after_an_error");

    let mut other = c.beside();
    let pid = other.send("select pg_backend_pid()");
    other.put(b"Q", b"select count(*), pg_sleep(60) from pg_authid\0");
    let locks = "select count(*) > 0 from pg_locks where relation = 'pg_authid'::regclass";
    c.waits_for(&format!("{locks} and pid = {pid}"));
    assert_eq!(c.send(&format!("select pg_terminate_backend({pid})")), "t\n");
    other.ends();
    c.changes_what_is_shared("after_an_order");

    let mut other = c.beside();
    other.run("begin");
    other.put(b"Q", b"select count(*), pg_sleep(1) from pg_authid\0");
    drop(other);
    c.changes_what_is_shared("after_a_cut");
}

/// A database is made and dropped by several clients that leave without waiting for it.
#[test]
fn a_database_is_made_though_those_that_were_making_it_left() {
    let mut c = Client::new();
    let port = c.0.peer_addr().unwrap().port();
    for _ in 0..4 {
        let mut gone: Vec<Client> = (0..3).map(|_| c.beside()).collect();
        for other in &mut gone {
            other.put(b"Q", b"drop database if exists d with (force)\0");
            other.put(b"Q", b"create database d\0");
        }
        drop(gone);
        drop(Client::entering(port, "d"));
    }
    // Those that are gone still end what they had asked for.
    let others = "select count(*) = 0 from pg_stat_activity where pid <> pg_backend_pid()";
    c.waits_for(others);
    c.run("set statement_timeout = '20s'");
    c.run("drop database if exists d");
    c.run("create database d");
    c.run("drop database d");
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
            "ERROR: row type of datum tuple was altered after the datum's creation \
             CONTEXT: PL/pgSQL function say() line 1 at RETURN\n",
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

/// Each command waits for who has the table before it ends, and whoever asks sees for whom. One that is in a transaction
/// without having touched the table holds nobody back.
#[test]
fn the_commands_with_concurrently_wait_for_who_has_the_table() {
    let mut reader = Client::new();
    reader.run("create table t (a int primary key, b int)");
    reader.run("create index i on t (b)");
    let (mut waits, mut looks, mut idle) = (reader.beside(), reader.beside(), reader.beside());
    let (pid, by) = (waits.send("select pg_backend_pid()"), reader.send("select pg_backend_pid()"));
    idle.run("begin");
    assert_eq!(idle.send("select 1"), "1\n");
    for (held, command) in [
        ("select b from t", "reindex table concurrently t"),
        ("select b from t", "reindex index concurrently t_pkey"),
        ("insert into t values (1, 2)", "create index concurrently j on t (b)"),
        ("select b from t where a = 7", "drop index concurrently i"),
    ] {
        reader.run("begin");
        assert!(!reader.send(held).contains("ERROR"), "{held}");
        waits.put(b"Q", &[command.as_bytes(), b"\0"].concat());
        let blocked = format!("select unnest(pg_blocking_pids({}))", pid.trim_end());
        while looks.send(&blocked) != by {}
        reader.run("commit");
        assert_eq!(waits.answer(), "", "{command}");
    }
    idle.run("commit");
}

/// It waits again for those who took the table while it waited, also when the rows of the table are the entries of the index.
#[test]
fn an_index_made_again_waits_for_who_comes_while_it_waits() {
    let mut first = Client::new();
    first.run("create table t (a int primary key, b int)");
    let (mut waits, mut looks, mut second) = (first.beside(), first.beside(), first.beside());
    let pid = waits.send("select pg_backend_pid()");
    let blocked = format!("select unnest(pg_blocking_pids({}))", pid.trim_end());
    let first_pid = first.send("select pg_backend_pid()");
    let second_pid = second.send("select pg_backend_pid()");
    first.run("begin");
    assert_eq!(first.send("select b from t"), "");
    waits.put(b"Q", b"reindex table concurrently t\0");
    while looks.send(&blocked) != first_pid {}
    second.run("begin");
    second.run("insert into t values (1, 2)");
    first.run("commit");
    while looks.send(&blocked) != second_pid {}
    second.run("commit");
    assert_eq!(waits.answer(), "");
}

/// Whoever reads after the `COMMIT` of a procedure holds its snapshot as any other.
#[test]
fn a_transaction_that_begins_within_a_statement_says_that_it_reads() {
    let mut reader = Client::new();
    reader.run("create table t (a int)");
    reader.run("create table u (a int)");
    let body = "begin commit; perform 1; lock table u; end";
    reader.run(&format!("create procedure p() language plpgsql as '{body}'"));
    let (mut holds, mut waits, mut looks) = (reader.beside(), reader.beside(), reader.beside());
    holds.run("begin");
    holds.run("lock table u");
    reader.put(b"Q", b"call p()\0");
    let locked = "select 1 from pg_locks where relation = 'u'::regclass and not granted";
    while looks.send(locked).is_empty() {}
    waits.put(b"Q", b"create index concurrently i on t (a)\0");
    let waiting = "select mode from pg_locks where locktype = 'virtualxid' and not granted";
    while looks.send(waiting).is_empty() {}
    holds.run("commit");
    assert_eq!(reader.answer(), "");
    assert_eq!(waits.answer(), "");
}

#[test]
fn a_node_says_the_memory_that_a_plan_takes() {
    let mut c = Client::new();
    let plan = c.send("explain (memory, costs off) select 1");
    let memory = plan.strip_prefix("Result\nPlanning:\n  Memory: used=");
    let memory = memory.unwrap_or_else(|| panic!("{plan}"));
    assert!(memory.contains("kB  allocated=") && memory.ends_with("kB\n"), "{plan}");
}

/// The columns of a function are asked for again when its type changes, though they are of the same types.
#[test]
fn a_function_gives_the_rows_of_the_type_of_now() {
    let mut c = Client::new();
    c.run("create table t (a int, b int)");
    c.run("create function f() returns t language sql as 'select 1, 2'");
    c.run("create function g() returns t language plpgsql as 'declare r t; begin r.b := 2; return r; end'");
    for change in ["select", "alter table t alter column b type int"] {
        c.send(change);
        for call in ["select (f()).b", "select (g()).b", "select (f()).b", "select (g()).b"] {
            assert_eq!(c.send(call), "2\n", "{change}: {call}");
        }
    }
}

/// A record of a domain is not one of its type: the columns are those of now. The answers are those of the reference.
#[test]
fn a_record_of_a_domain_gives_its_row_to_one_of_the_type() {
    let other = "assigned value is incompatible with the variable's type";
    let (whole, fields) = ("select * into r1 from src;", "r1.b := '\\x46'::bytea;");
    let cases = [
        ("td", "tt", whole, "", other),
        ("td", "record", whole, "", other),
        ("td", "tt", whole, "r2 := r1;", "bytea"),
        ("td", "td", whole, "", "bytea"),
        ("tt", "td", whole, "", "bytea"),
        ("tt", "td", fields, "", "text"),
        ("td", "td", fields, "", "bytea"),
        ("td", "tt", fields, "", "text"),
        ("td", "record", fields, "", "text"),
        ("td", "tt", fields, "r2 := r1;", "text"),
    ];
    let mut c = Client::new();
    for (one, two, first, before, expected) in cases {
        c.run("begin");
        c.run("create type tt as (b bytea)");
        c.run("create domain td as tt");
        c.run("create table src (b bytea)");
        c.send("insert into src values ('\\x4649')");
        c.run(&format!(
            "create function f() returns text language plpgsql as $$ declare r1 {one}; r2 {two}; begin {first} {before}
             alter type tt alter attribute b type text; r2 := r1; return pg_typeof(r2.b); end $$"
        ));
        let given = c.send("select f()");
        assert!(given.contains(expected), "{one} {two} {first} {before}: {given}");
        c.run("rollback");
    }
}

/// It is whoever stores the row of a trigger that finds that its type is another now. The answers are those of the
/// reference.
#[test]
fn a_trigger_gives_a_row_of_before_its_type_changed() {
    let altered = "row type of datum tuple was altered after the datum's creation";
    let value = "v := row(1, '\\x46'::bytea)::ty;";
    let change = "alter type ty alter attribute b type text;";
    let drop_first = "alter table tab drop column b, add column b bytea";
    let cases = [
        ("ty", "select * into v from src;", change, "", Ok("1|\\x46\n")),
        ("ty", "v.a := 1; v.b := '\\x46';", change, "", Err(altered)),
        ("ty", value, change, "", Err(altered)),
        ("dy", value, change, "", Err(altered)),
        ("record", value, change, "", Err(altered)),
        ("ty", value, change, drop_first, Ok("1|\\x46\n")),
        ("ty", value, "alter type ty add attribute c int;", "", Ok("1|\\x46\n")),
    ];
    let mut c = Client::new();
    for (var, first, change, table, expected) in cases {
        c.run("begin");
        c.run("create table tab (a int, b bytea)");
        c.run("create type ty as (a int, b bytea)");
        c.run("create domain dy as ty");
        c.run("create table src (a int, b bytea)");
        c.send("insert into src values (1, '\\x46')");
        if !table.is_empty() {
            c.run(table);
        }
        c.run(&format!(
            "create function f() returns trigger language plpgsql as
             $$ declare v {var}; begin {first} {change} return v; end $$"
        ));
        c.run("create trigger f before insert on tab for each row execute function f()");
        let stored = c.send("insert into tab values (0)");
        match expected {
            Ok(row) => {
                assert_eq!(c.send("select a, b from tab"), row, "{var} {first} {change}: {stored}")
            }
            Err(message) => {
                assert!(stored.contains(message), "{var} {first} {change}: {stored}");
                assert!(!stored.contains("PL/pgSQL"), "{var} {first} {change}: {stored}");
            }
        }
        c.run("rollback");
    }
}

/// The context names a function by the path there was when it was defined, not by that of who calls it.
#[test]
fn a_function_has_the_name_of_when_it_was_defined() {
    let mut c = Client::new();
    c.run("create function f(a int) returns int language plpgsql as 'begin return 1 / a; end'");
    c.run("set search_path to pg_catalog");
    let wrong = "ERROR: division by zero CONTEXT: PL/pgSQL";
    let given = c.send("select public.f(0)");
    assert!(given.starts_with(&format!("{wrong} function f(integer) line 1")), "{given}");
    let mut other = c.beside();
    other.run("set search_path to pg_catalog");
    let given = other.send("select public.f(0)");
    assert!(given.starts_with(&format!("{wrong} function public.f(integer) line 1")), "{given}");
}

#[test]
fn a_procedure_in_sql_runs_after_its_caller_ends_the_transaction() {
    let mut c = Client::new();
    c.run("create table t (a int)");
    c.run("create procedure p() language sql as 'insert into t values (42)'");
    c.run("do 'begin rollback; call p(); end'");
    c.run("do 'begin commit; call p(); end'");
    assert_eq!(c.send("select count(*) from t"), "2\n");
}

#[test]
fn a_refresh_leaves_the_variables_as_they_were() {
    let mut c = Client::new();
    let body = "begin set search_path = pg_catalog; set work_mem = ''1MB''; return 1; end";
    c.run(&format!("create function f() returns int language plpgsql as '{body}'"));
    c.run("create materialized view v as select f() as a with no data");
    c.run("refresh materialized view v");
    assert_eq!(c.send("show search_path"), "\"$user\", public\n");
    assert_eq!(c.send("show work_mem"), "4MB\n");
    assert_eq!(c.send("select a from v"), "1\n");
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

/// The check of a key looks at the partitions of now, though its transaction reads at an older snapshot.
#[test]
fn a_key_of_a_partition_that_is_being_detached_is_not_there_for_who_refers_to_it() {
    let mut c = Client::new();
    c.run("create table p (a int primary key) partition by list (a)");
    c.run("create table p1 partition of p for values in (1)");
    c.run("create table p2 partition of p for values in (2)");
    c.run("insert into p values (1), (2)");
    c.run("create table f (a int references p)");
    c.run("begin isolation level repeatable read");
    assert_eq!(c.send("select a from p order by a"), "1\n2\n");
    let (mut waits, mut looks) = (c.beside(), c.beside());
    waits.put(b"Q", b"alter table p detach partition p1 concurrently\0");
    let pending = "select count(*) from pg_inherits where inhdetachpending";
    while looks.send(pending) == "0\n" {}
    let given = c.send("insert into f values (1)");
    let wrong =
        "ERROR: insert or update on table \"f\" violates foreign key constraint \"f_a_fkey\"";
    assert!(given.starts_with(wrong), "{given}");
    c.run("rollback");
    assert_eq!(waits.answer(), "");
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

/// The expressions and the condition of an index, wherever they are worked out.
#[test]
fn what_an_index_calls_has_the_arguments_it_leaves_out() {
    let mut c = Client::new();
    c.run("create table t (b text)");
    c.run("create index on t ((parse_ident(b)))");
    c.run("create index on t (b) where parse_ident(b) = '{x}'");
    c.run("insert into t values ('x'), ('y')");
    c.run("set enable_seqscan = off");
    assert_eq!(c.send("select b from t where parse_ident(b) = '{y}'"), "y\n");
    assert_eq!(c.send("select b from t where parse_ident(b) = '{x}' and b >= 'x'"), "x\n");
    c.run("create statistics st on (parse_ident(b)), (length(b)) from t");
    c.run("analyze t");
    c.run("create table e (b text, exclude using btree ((parse_ident(b)) with =))");
    c.run("insert into e values ('x')");
    c.run("insert into e values ('x') on conflict do nothing");
    c.run("create table u (b text, n int)");
    c.run("create unique index on u ((parse_ident(b)))");
    c.run("insert into u values ('x', 1)");
    c.run(
        "insert into u values ('x', 2) on conflict ((parse_ident(b))) do update set n = excluded.n",
    );
    assert_eq!(c.send("select n from u"), "2\n");
}

/// The condition of an index is worked out before it is filled, though the table is empty.
#[test]
fn the_condition_of_an_index_is_worked_out_though_the_table_is_empty() {
    let mut c = Client::new();
    c.run("create table t (a int)");
    c.run(
        "create function f(int) returns bool immutable language plpgsql \
         as 'begin raise exception ''called''; end'",
    );
    for how in ["", "concurrently"] {
        let given = c.send(&format!("create index {how} on t (a) where f(1)"));
        assert!(given.starts_with("ERROR: called"), "{given}");
    }
}

/// The error of a key that is repeated says the values of the expressions of the index.
#[test]
fn the_error_of_a_repeated_key_says_what_the_index_calls() {
    let mut c = Client::new();
    c.run("create table e (b text, exclude using btree ((parse_ident(b)) with =))");
    c.run("create table u (b text)");
    c.run("create unique index on u ((parse_ident(b)))");
    for (table, wrong) in [
        ("e", "ERROR: conflicting key value violates exclusion constraint \"e_parse_ident_excl\""),
        ("u", "ERROR: duplicate key value violates unique constraint \"u_parse_ident_idx\""),
    ] {
        c.run(&format!("insert into {table} values ('x')"));
        let given = c.send(&format!("insert into {table} values ('x')"));
        assert!(given.starts_with(wrong), "{given}");
    }
}

/// Two sessions that wait each for something of the other: one to change the schema, the other for a lock of the first one.
/// The one that waits for the lock is in the way of no change, so both end.
#[test]
fn a_change_of_the_schema_and_a_lock_make_no_deadlock() {
    let mut one = Client::new();
    one.run("create table t (a int primary key, b int)");
    one.run("insert into t values (1, 1)");
    let (mut two, mut looks) = (one.beside(), one.beside());
    let pid = two.send("select pg_backend_pid()");
    let waits = format!("select cardinality(pg_blocking_pids({})) = 1", pid.trim_end());
    let advisory = "select from pg_authid where pg_advisory_xact_lock(7) is null";
    for (takes, wants) in [
        ("update t set b = 2", "update t set b = 3"),
        ("lock table t", "select a from t where a = 2"),
        ("select from t where pg_advisory_xact_lock(7) is null", advisory),
    ] {
        one.run("begin");
        one.run("set local statement_timeout = '20s'");
        one.run(takes);
        two.put(b"Q", &[wants.as_bytes(), b"\0"].concat());
        looks.waits_for(&waits);
        for text in ["create table more (a int)", "drop table more"] {
            looks.run(text);
        }
        one.run("create table made (a int)");
        one.run("commit");
        assert_eq!(two.answer(), "", "{wants}");
        one.run("drop table made");
    }
}

/// Whoever waits for a statement that works at an older version of the schema says for whom.
#[test]
fn a_change_of_the_schema_says_for_whom_it_waits() {
    let mut works = Client::new();
    let (mut one, mut two, mut looks) = (works.beside(), works.beside(), works.beside());
    let by = works.send("select pg_backend_pid()");
    let pid = one.send("select pg_backend_pid()");
    let long = "select count(*) from pg_am, generate_series(1, 2000000000) g where g % 7 = 8";
    works.put(b"Q", &[long.as_bytes(), b"\0"].concat());
    let runs = "select count(*) > 0 from pg_locks where relation = 'pg_am'::regclass and pid = ";
    looks.waits_for(&format!("{runs}{by}"));
    two.run("create table first (a int)");
    one.put(b"Q", b"create table second (a int)\0");
    let blocked = format!("select unnest(pg_blocking_pids({}))", pid.trim_end());
    let since = Instant::now();
    while looks.send(&blocked) != by {
        assert!(since.elapsed() < Duration::from_secs(60), "nobody");
    }
    let event = "select wait_event_type from pg_stat_activity where pid = ";
    assert_eq!(looks.send(&format!("{event}{pid}")), "Lock\n");
    assert_eq!(looks.send(&format!("select pg_cancel_backend({by})")), "t\n");
    assert_eq!(works.answer(), "ERROR: canceling statement due to user request\n");
    assert_eq!(one.answer(), "");
    assert_eq!(looks.send(&blocked), "");
}
