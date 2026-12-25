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

use crate::statements::Client;

/// What is written in the files instead of the name of the wrapper.
const WRAPPER: &str = "@wrapper@";
/// How much larger a small table is here than in the files of the reference. With 1,000 rows of three integers it is seven
/// times, and with 1,000 rows of the table most of these statements read, four. The planner is asked over sizes like those
/// that the answers were given with: the plans of both can only be compared so.
const LARGER: u64 = 6;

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
                Step::Cancel(_) => self.ended = true,
                Step::Tls | Step::Wait => {}
            }
            return;
        };
        while let Some(message) = self.frames.read().expect("a message") {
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
        })))
    }

    fn events(&self) -> u64 {
        0
    }

    fn wait(&self, s: &mut Session, _: u64, limit: Option<Duration>) -> SqlResult<()> {
        // Everything happens at once here: what is waited for does not come.
        let limit = limit.expect("something that never comes");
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
    node.cluster.tell_smaller(LARGER);
    let net = Loop { node: Rc::new(node), ends: Rc::default() };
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

#[test]
fn the_rows_of_another_server_are_read() {
    check(include_str!("servers/read.txt"));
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
fn connections_are_kept_and_closed() {
    check(include_str!("servers/links.txt"));
}

#[test]
fn samples_and_statistics_come_from_there() {
    check(include_str!("servers/rest.txt"));
}
