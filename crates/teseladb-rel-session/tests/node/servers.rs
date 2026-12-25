//! Tables of other servers of the same kind (038 T009), over connections in memory to other sessions of the same node. The
//! statements are those of the test of the wrapper of contrib/ of the reference (see NOTICE), and the answers are what a server
//! of the reference gave to them.

use std::cell::{Cell, RefCell};
use std::net::SocketAddr;
use std::rc::Rc;
use std::time::Duration;

use teseladb_names::rel::foreign_db as names;
use teseladb_rel_core::remote::{Network, Served};
use teseladb_rel_core::{Session, Severity, SqlError, SqlResult, states};
use teseladb_rel_session::dispatch::{self, Flow};
use teseladb_rel_session::remote::{Came, Client as Dialer, Stream, Target, Transport};
use teseladb_sqlwire::rel::client::{Files, Keepalive};
use teseladb_sqlwire::rel::frame::Frames;
use teseladb_sqlwire::rel::out::{self, AuthRequest};
use teseladb_sqlwire::rel::start::{Start, Step};
use teseladb_x509::Certificate;

use crate::statements::{Client, when_it_waits};

/// What is written in the files instead of the name of the wrapper.
const WRAPPER: &str = "@wrapper@";

/// The other side of a wire: a session that starts when the client says who it is.
struct Far {
    net: Loop,
    /// How many times the sessions were ended when this one began.
    began: u64,
    session: Option<Client>,
    frames: Frames,
    start: Start,
    came: Vec<u8>,
    ended: bool,
    /// Whether it has a statement that takes for ever.
    stuck: bool,
}

impl Far {
    /// Ends the session, as an administrator does, when the statement that asks for it was sent after it began.
    fn end_if_asked(&mut self) {
        if self.ended || self.began == self.net.ends.get() {
            return;
        }
        if let Some(mut client) = self.session.take() {
            client.send("rollback");
        }
        let message = "terminating connection due to administrator command";
        let mut e = SqlError::new(states::ADMIN_SHUTDOWN, message);
        e.severity = Severity::Fatal;
        out::error(&mut self.came, &e, &|text| text.as_bytes().to_vec());
        self.ended = true;
    }

    /// Ends the statement that takes for ever, once it was canceled.
    fn stop_if_asked(&mut self) {
        if !self.stuck || self.net.held.get() {
            return;
        }
        self.stuck = false;
        let message = "canceling statement due to user request";
        let e = SqlError::new(states::QUERY_CANCELED, message);
        out::error(&mut self.came, &e, &|text| text.as_bytes().to_vec());
        // The transaction it was in failed.
        self.came.extend_from_slice(b"Z\0\0\0\x05E");
        if let Some(client) = &mut self.session {
            client.send("select 1 / 0");
        }
    }

    fn hear(&mut self, bytes: &[u8]) {
        self.end_if_asked();
        if self.ended {
            return;
        }
        self.frames.push(bytes);
        let Some(client) = &mut self.session else {
            match self.start.receive(&mut self.frames, &mut self.came).expect("a start") {
                Step::Started(startup) => {
                    out::authentication(&mut self.came, &AuthRequest::Ok);
                    out::parameter_status(&mut self.came, "server_version", b"19.0");
                    self.came.extend_from_slice(b"K\0\0\0\x0c\0\0\0\x07abcdZ\0\0\0\x05I");
                    let mut client = self.net.client();
                    for (name, value) in startup.settings {
                        client.send(&format!("set {name} = '{}'", value.replace('\'', "''")));
                    }
                    self.session = Some(client);
                }
                Step::Cancel(_) => {
                    self.net.held.set(false);
                    self.ended = true;
                }
                Step::Tls | Step::Wait => {}
            }
            return;
        };
        while let Some(message) = self.frames.read().expect("a message") {
            if self.net.held.get() && message.tag == b'Q' && message.body.starts_with(b"FETCH") {
                self.stuck = true;
                return;
            }
            self.ended |= dispatch::handle(&mut client.session, &message) == Flow::End;
        }
        self.came.append(&mut client.sent());
    }
}

struct Wire(RefCell<Far>);

impl Stream for Wire {
    fn is_open(&self) -> Result<bool, String> {
        let mut far = self.0.borrow_mut();
        far.end_if_asked();
        Ok(!far.ended)
    }

    fn take(&mut self) -> Came {
        let far = self.0.get_mut();
        far.end_if_asked();
        far.stop_if_asked();
        match std::mem::take(&mut far.came) {
            came if !came.is_empty() => Came::Bytes(came),
            _ if far.ended => Came::End(None),
            _ => Came::Nothing,
        }
    }

    fn send(&mut self, bytes: Vec<u8>) {
        self.0.get_mut().hear(&bytes);
    }

    fn unsent(&self) -> usize {
        0
    }

    fn close(mut self: Box<Self>, last: Vec<u8>) {
        self.send(last);
    }
}

/// A network where every server is the same node.
#[derive(Clone)]
struct Loop {
    node: Rc<Client>,
    /// How many times all the sessions that came by it were ended.
    ends: Rc<Cell<u64>>,
    /// Whether the rows that are asked for take for ever, until somebody cancels it.
    held: Rc<Cell<bool>>,
}

impl Loop {
    /// A session of the node that can open connections to it.
    fn client(&self) -> Client {
        let mut client = self.node.another();
        *client.session.slot::<Network>() = Network(Some(Rc::new(Dialer(Rc::new(self.clone())))));
        let pid = client.send("select pg_backend_pid()");
        let pid = pid.lines().nth(1).and_then(|pid| pid.parse().ok()).expect("a number");
        let user = client.send("select current_user").lines().nth(1).map(str::to_owned);
        *client.session.slot::<Served>() = Served { pid, started: 1, user, scram: None };
        client
    }
}

impl Transport for Loop {
    fn resolve(
        &self,
        _: &mut Session,
        _: &str,
        port: u16,
    ) -> SqlResult<Result<Vec<SocketAddr>, String>> {
        Ok(Ok(vec![SocketAddr::new([127, 0, 0, 1].into(), port)]))
    }

    fn open(&self, _: &Target, _: Keepalive) -> Box<dyn Stream> {
        Box::new(Wire(RefCell::new(Far {
            net: self.clone(),
            began: self.ends.get(),
            session: None,
            frames: Frames::default(),
            start: Start::new(false),
            came: Vec::new(),
            ended: false,
            stuck: false,
        })))
    }

    fn events(&self) -> u64 {
        0
    }

    fn wait(&self, s: &mut Session, _: u64, limit: Option<Duration>) -> SqlResult<()> {
        // Everything happens at once here: what is waited for does not come, unless somebody is made to wait.
        let limit = match limit {
            Some(limit) => limit,
            None => {
                assert!(self.held.get(), "something that never comes");
                Duration::from_millis(1)
            }
        };
        s.env().sleep(u64::try_from(limit.as_micros()).expect("a time"))
    }

    fn files(&self) -> &dyn Files {
        self
    }

    fn user(&self) -> String {
        "ana".into()
    }
}

impl Files for Loop {
    fn read(&self, _: &str) -> Option<Result<String, String>> {
        None
    }

    fn is_shared(&self, _: &str) -> bool {
        false
    }

    fn system_roots(&self) -> Result<Vec<Certificate>, String> {
        Ok(Vec::new())
    }
}

/// A client whose session can open connections to its own node, and the network they go by.
fn client() -> (Client, Loop) {
    let node = Client::new();
    let net = Loop { node: Rc::new(node), ends: Rc::default(), held: Rc::default() };
    (net.client(), net)
}

/// The statements of a file, each one after `> `, with what was answered to it below.
fn cases(text: &str) -> Vec<(String, String)> {
    let mut cases: Vec<(String, String)> = Vec::new();
    let mut in_answer = true;
    for line in text.replace(WRAPPER, names::NAME).lines() {
        if let Some(asked) = line.strip_prefix("> ") {
            if std::mem::take(&mut in_answer) {
                cases.push(Default::default());
            }
            let (statement, _) = cases.last_mut().expect("a statement");
            statement.push_str(asked);
            statement.push('\n');
        } else {
            in_answer = true;
            let (_, answer) = cases.last_mut().expect("a statement");
            answer.push_str(line);
            answer.push('\n');
        }
    }
    for (_, answer) in &mut cases {
        // The empty line between two of them.
        answer.pop();
    }
    cases
}

/// Whether an answer is the one of the reference. The rows of a statement that does not order them come here by their key.
fn is_same(statement: &str, answer: &str, expected: &str) -> bool {
    let statement = statement.to_lowercase();
    if answer == expected || statement.contains("order by") || statement.starts_with("explain") {
        return answer == expected;
    }
    // The rest of the text depends on what the system says of a socket, so the test of the reference does not look at it.
    const CUT: &str = "server closed the connection unexpectedly";
    if answer.contains(CUT) && expected.contains(CUT) {
        return true;
    }
    let sorted = |text: &str| {
        let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
        lines.sort_unstable();
        lines
    };
    sorted(answer) == sorted(expected)
}

/// Sends each statement and tells every one that is not answered as in the reference.
fn check(text: &str) {
    let (mut c, net) = client();
    let mut wrong = String::new();
    let cases = cases(text);
    let count = cases.len();
    let mut failed = 0;
    for (statement, expected) in cases {
        if statement.contains("pg_terminate_backend") {
            // There are no processes here: it is the network that ends them.
            net.ends.set(net.ends.get() + 1);
            continue;
        }
        let answer = c.send(&statement);
        if !is_same(&statement, &answer, &expected) {
            failed += 1;
            wrong.push_str(&format!("{statement}--- expected\n{expected}--- given\n{answer}\n"));
        }
    }
    assert!(failed == 0, "{wrong}\n{failed} of {count} are not as in the reference");
}

/// The row a statement locks was changed by another that ends while it waits: whether it is still one of its rows is asked
/// again with the ones that came from the other server.
#[test]
fn a_row_that_changed_is_looked_at_again_with_those_that_came_from_there() {
    let text = include_str!("servers/again.txt");
    let mut parts = text.split("== \n");
    let setup = parts.next().expect("the tables");
    for part in parts {
        let (mut c, net) = client();
        for (statement, expected) in cases(setup) {
            assert_eq!(c.send(&statement), expected, "{statement}");
        }
        let mut other = net.client();
        for s in [&mut c, &mut other] {
            assert_eq!(s.send("begin isolation level read committed"), "[BEGIN]\n");
        }
        let [(change, changed), (explain, plan), (lock, rows)] =
            cases(part).try_into().expect("three statements");
        assert_eq!(other.send(&change), changed);
        assert_eq!(c.send(&explain), plan, "{explain}");
        let ended = Rc::new(Cell::new(false));
        let end = ended.clone();
        when_it_waits(&c.cluster, move || {
            assert_eq!(other.send("commit"), "[COMMIT]\n");
            end.set(true);
        });
        assert_eq!(c.send(&lock), rows, "{lock}");
        assert!(ended.get(), "it waited for the other");
        assert_eq!(c.send("commit"), "[COMMIT]\n");
    }
}

/// A statement that ends because of its time stops the one that it had sent, and its connection goes on.
#[test]
fn a_statement_whose_time_ends_stops_the_one_there() {
    let (mut c, net) = client();
    let options = "host '127.0.0.1', dbname 'fdw029v', port '5519'";
    for statement in [
        format!("create extension {}", names::NAME),
        format!("create server loopback foreign data wrapper {} options ({options})", names::NAME),
        "create user mapping for current_user server loopback options (user 'ref')".into(),
        "create table t (a int)".into(),
        "insert into t select generate_series(1, 822)".into(),
        "create foreign table ft1 (a int) server loopback options (table_name 't')".into(),
    ] {
        let answer = c.send(&statement);
        assert!(!answer.contains("ERROR"), "{statement}: {answer}");
    }
    let product = "SELECT count(*) FROM ft1 a CROSS JOIN ft1 b CROSS JOIN ft1 c CROSS JOIN ft1 d";
    let plan = c.send(&format!("EXPLAIN (VERBOSE, COSTS OFF) {product}"));
    assert!(plan.contains("Remote SQL: SELECT count(*) FROM (((public.t"), "{plan}");
    c.send("begin");
    assert_eq!(c.send("SELECT count(*) FROM ft1 a"), "count\n822\n[SELECT 1]\n");
    c.send("set local statement_timeout = '10ms'");
    net.held.set(true);
    let ended = "count\nERROR: canceling statement due to statement timeout\n";
    assert_eq!(c.send(product), ended);
    assert!(!net.held.get(), "the other one was told");
    assert_eq!(c.send("commit"), "[ROLLBACK]\n");
    assert_eq!(c.send("SELECT count(*) FROM ft1 a"), "count\n822\n[SELECT 1]\n");
}

#[test]
fn the_rows_of_another_server_are_read() {
    check(include_str!("servers/read.txt"));
}

#[test]
fn groups_and_changes_are_done_there() {
    check(include_str!("servers/work.txt"));
}

#[test]
fn a_join_there_does_not_repeat_the_rows_of_an_in() {
    check(include_str!("servers/repeated.txt"));
}

#[test]
fn triggers_run_here_and_there() {
    check(include_str!("servers/triggers.txt"));
}

#[test]
fn rows_are_sent_to_the_partitions_that_are_there() {
    check(include_str!("servers/routing.txt"));
}

#[test]
fn schemas_are_imported_and_tables_are_left_empty() {
    check(include_str!("servers/import.txt"));
}

#[test]
fn partitions_are_joined_there() {
    check(include_str!("servers/partitions.txt"));
}

#[test]
fn connections_are_kept_and_closed() {
    check(include_str!("servers/links.txt"));
}

#[test]
fn scans_do_not_wait_for_each_other() {
    check(include_str!("servers/async.txt"));
}

#[test]
fn samples_and_statistics_come_from_there() {
    check(include_str!("servers/rest.txt"));
}
