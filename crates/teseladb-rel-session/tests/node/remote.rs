//! A session that is the client of others (036 T015): the other side is a session too, at the end of a wire in memory.

use std::cell::{Cell, RefCell};
use std::net::SocketAddr;
use std::rc::Rc;
use std::time::Duration;

use teseladb_rel_core::remote::{Answer, Block, Dial, Remote, Request};
use teseladb_rel_core::services::SchemaInUse;
use teseladb_rel_core::{Session, SqlResult};
use teseladb_rel_session::channel::Port as _;
use teseladb_rel_session::dispatch::{self, Flow};
use teseladb_rel_session::remote::{Came, Client as Dialer, Stream, Target, Transport};
use teseladb_sqlwire::rel::client::{Files, Keepalive};
use teseladb_sqlwire::rel::frame::{Frames, Message};
use teseladb_sqlwire::rel::out::{self, AuthRequest};
use teseladb_sqlwire::rel::start::{Replication, Start, Step};
use teseladb_x509::Certificate;

use crate::core::Coming;
use crate::statements::Client;

/// Nobody listens at this port, and at the next one nobody answers.
const CLOSED: u16 = 1;
const SILENT: u16 = 2;
/// How long a stream of changes lasts, in microseconds.
const STREAM: i64 = 2_000_000;

/// The other side of a wire.
struct Far {
    session: Option<Client>,
    /// A session of the server that is there, when it is not a new one.
    there: Option<Client>,
    frames: Frames,
    start: Start,
    came: Vec<u8>,
    ended: bool,
    port: u16,
}

/// What the servers were asked, apart from the orders.
#[derive(Default)]
pub struct Told {
    cancelled: Cell<i32>,
    goodbyes: Cell<i32>,
    /// Whether the servers went away without a word.
    gone: Cell<bool>,
    /// What the connections of replication were sent.
    pub orders: RefCell<Vec<String>>,
}

struct Wire(Rc<RefCell<Far>>, Rc<Told>);

impl Far {
    /// Takes what the client sent.
    fn hear(&mut self, bytes: &[u8], told: &Told) {
        self.frames.push(bytes);
        let Some(client) = &mut self.session else {
            match self.start.receive(&mut self.frames, &mut self.came).expect("a start") {
                Step::Started(startup) => {
                    assert_eq!(startup.user, "ana");
                    out::authentication(&mut self.came, &AuthRequest::Ok);
                    out::parameter_status(&mut self.came, "server_version", b"19.0");
                    self.came.extend_from_slice(b"K\0\0\0\x0c\0\0\0\x07abcdZ\0\0\0\x05I");
                    let mut client = self.there.take().unwrap_or_else(Client::new);
                    if startup.replication != Replication::No {
                        dispatch::replicate(&mut client.session);
                    }
                    self.session = Some(client);
                }
                Step::Cancel(key) => {
                    told.cancelled.set(key.backend.0);
                    self.ended = true;
                }
                Step::Tls | Step::Wait => {}
            }
            return;
        };
        while let Some(message) = self.frames.read().expect("a message") {
            if message.tag == b'Q' {
                let text = String::from_utf8_lossy(&message.body);
                told.orders.borrow_mut().push(text.trim_end_matches('\0').to_owned());
                if text.starts_with("START_REPLICATION") {
                    // It gives what there is and ends, as nothing else runs meanwhile.
                    let end = Message { tag: b'c', body: Vec::new() };
                    let at = client.port.now() + STREAM;
                    client.port.coming.borrow_mut().push_back((at, Coming::Message(end)));
                }
            }
            if dispatch::handle(&mut client.session, &message) == Flow::End {
                told.goodbyes.set(told.goodbyes.get() + 1);
                self.ended = true;
            }
        }
        self.came.append(&mut client.sent());
    }
}

impl Stream for Wire {
    fn is_open(&self) -> Result<bool, String> {
        match self.0.borrow().port {
            CLOSED => Err("Connection refused".into()),
            _ => Ok(true),
        }
    }

    fn take(&mut self) -> Came {
        let mut far = self.0.borrow_mut();
        match std::mem::take(&mut far.came) {
            came if !came.is_empty() => Came::Bytes(came),
            _ if far.ended || self.1.gone.get() => Came::End(None),
            _ => Came::Nothing,
        }
    }

    fn send(&mut self, bytes: Vec<u8>) {
        let mut far = self.0.borrow_mut();
        if far.port != SILENT {
            far.hear(&bytes, &self.1);
        }
    }

    fn unsent(&self) -> usize {
        0
    }

    fn close(mut self: Box<Self>, last: Vec<u8>) {
        self.send(last);
    }
}

/// A network where every host is a new session, or one of a server that is there.
#[derive(Default)]
pub struct Wires(pub Rc<Told>, pub Option<Rc<Client>>);

impl Transport for Wires {
    fn resolve(
        &self,
        _: &mut Session,
        host: &str,
        port: u16,
    ) -> SqlResult<Result<Vec<SocketAddr>, String>> {
        if host == "nowhere" {
            return Ok(Err("Name or service not known".into()));
        }
        Ok(Ok(vec![SocketAddr::new([10, 0, 0, 1].into(), port)]))
    }

    fn open(&self, to: &Target, _: Keepalive) -> Box<dyn Stream> {
        let Target::Address(to) = to else { panic!("{to:?}") };
        let far = Far {
            session: None,
            there: self.1.as_ref().map(|client| client.another()),
            frames: Frames::default(),
            start: Start::new(false),
            came: Vec::new(),
            ended: false,
            port: to.port(),
        };
        Box::new(Wire(Rc::new(RefCell::new(far)), self.0.clone()))
    }

    fn events(&self) -> u64 {
        0
    }

    fn wait(&self, s: &mut Session, _: u64, limit: Option<Duration>) -> SqlResult<()> {
        assert!(s.slot::<SchemaInUse>().versions.borrow().is_empty(), "it holds the changes back");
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

impl Files for Wires {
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

fn open(
    s: &mut Session,
    told: &Rc<Told>,
    options: &[(&str, &str)],
) -> Result<Box<dyn Remote>, String> {
    let options: Vec<_> = options.iter().map(|(n, v)| ((*n).to_owned(), (*v).to_owned())).collect();
    Dialer(Rc::new(Wires(told.clone(), None))).connect(s, &options).expect("not cancelled")
}

/// The answers to an order, one for each line.
fn run(s: &mut Session, c: &mut dyn Remote, what: Request<'_>) -> String {
    c.send(s, what).expect("sent");
    let mut out = String::new();
    while let Some(answer) = c.next(s).expect("not cancelled") {
        out += &match answer {
            Answer::Tuples(t) => {
                let value = |v: &Option<Vec<u8>>| {
                    v.as_ref().map_or("null".into(), |v| String::from_utf8_lossy(v).into_owned())
                };
                let rows = t.rows.iter().map(|r| r.iter().map(value).collect::<Vec<_>>().join("|"));
                let names: Vec<_> = t.columns.iter().map(|c| c.name.clone()).collect();
                let rows: Vec<_> = rows.collect();
                format!("{}: {} [{}]\n", names.join("|"), rows.join(" "), t.tag)
            }
            Answer::Command(tag) => format!("[{tag}]\n"),
            Answer::Error(e) => format!("{}: {}\n", e.code.as_str(), e.message),
            other => format!("{other:?}\n"),
        };
    }
    out
}

#[test]
fn a_session_gives_orders_to_another_one() {
    let mut near = Client::new();
    let s = &mut near.session;
    let told = Rc::default();
    let mut c = open(s, &told, &[("host", "a")]).map_err(|e| panic!("{e}")).expect("open");
    assert_eq!((c.version(), c.pid(), c.peer()), (190_000, 7, ("a", 5432)));
    let c = &mut *c;
    assert_eq!(
        run(s, c, Request::Query("begin; create table t (a int primary key, b text)")),
        "[BEGIN]\n[CREATE TABLE]\n"
    );
    assert_eq!(c.block(), Block::InTransaction);
    let insert = Request::Params {
        text: "insert into t values ($1, $2), (2, null) returning a, b",
        types: &[],
        values: &[Some(b"1"), Some(b"one")],
        binary: false,
    };
    assert_eq!(run(s, c, insert), "a|b: 1|one 2|null [INSERT 0 2]\n");
    let text = "select b from t where a = $1";
    assert_eq!(run(s, c, Request::Prepare { name: "p", text, types: &[] }), "[]\n");
    assert_eq!(run(s, c, Request::Describe { name: "p" }), "b:  []\n");
    let prepared = Request::Prepared { name: "p", values: &[Some(b"1")], binary: false };
    assert_eq!(run(s, c, prepared), "b: one [SELECT 1]\n");
    assert_eq!(run(s, c, Request::Query("select 1/0; select 2")), "22012: division by zero\n");
    assert_eq!(c.block(), Block::InError);
    assert_eq!(run(s, c, Request::Query("rollback")), "[ROLLBACK]\n");
    assert_eq!(c.block(), Block::Idle);
    assert!(!c.busy(s).expect("not cancelled"));
}

#[test]
fn a_connection_that_goes_away_says_goodbye_and_another_one_cancels() {
    let mut near = Client::new();
    let s = &mut near.session;
    let told = Rc::<Told>::default();
    let mut c = open(s, &told, &[("host", "a")]).map_err(|e| panic!("{e}")).expect("open");
    assert_eq!(c.cancel(s, None).expect("not cancelled"), Ok(()));
    assert_eq!(told.cancelled.get(), 7);
    drop(c);
    assert_eq!(told.goodbyes.get(), 1);
}

// The texts are those of the client of the reference.
#[test]
fn a_connection_that_the_other_side_cut_is_known_without_an_order() {
    let mut near = Client::new();
    let told = Rc::<Told>::default();
    let mut c =
        open(&mut near.session, &told, &[("host", "a")]).map_err(|e| panic!("{e}")).expect("open");
    assert!(!c.is_cut());
    told.gone.set(true);
    assert!(c.is_cut());
    // It is not lost until an order fails.
    assert!(c.is_open());
}

#[test]
fn the_servers_are_tried_in_order_until_one_answers() {
    let mut near = Client::new();
    let s = &mut near.session;
    let told = Rc::<Told>::default();
    let second = [("host", "nowhere,a,b"), ("port", "5,1,7")];
    let c = open(s, &told, &second).map_err(|e| panic!("{e}")).expect("open");
    assert_eq!(c.peer(), ("b", 7));
    let all = [("host", "nowhere,a,b"), ("port", "5,1,2"), ("connect_timeout", "3")];
    // While it waits for one of them, nobody waits for it to change the schema.
    let database = s.database;
    s.slot::<SchemaInUse>().add(database, 1);
    assert_eq!(
        open(s, &told, &all).err().expect("none"),
        "could not translate host name \"nowhere\" to address: Name or service not known\nconnection to server at \"a\" (10.0.0.1), port 1 failed: Connection refused\n\tIs the server running on that host and accepting TCP/IP connections?\nconnection to server at \"b\" (10.0.0.1), port 2 failed: timeout expired"
    );
    let secure = [("host", "a"), ("sslmode", "require")];
    assert_eq!(
        open(s, &told, &secure).err().expect("none"),
        "connection to server at \"a\" (10.0.0.1), port 5432 failed: server does not support SSL, but SSL was required"
    );
    assert_eq!(
        open(s, &told, &[("hostt", "a")]).err().expect("none"),
        "invalid connection option \"hostt\""
    );
}
