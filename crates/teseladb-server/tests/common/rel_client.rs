//! A client of the port of the SQL sessions for the tests of running nodes. A file declares it with
//! `#[path = "common/rel_client.rs"] mod rel_client;`.

// Each test binary that includes this module uses only part of it.
#![allow(dead_code)]

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

use teseladb_auth::scram::{ClientSession, Mechanism};
use teseladb_names::rel::PRODUCT_LOWER;
use teseladb_server::node::Node;
use teseladb_server::procs::NodeProc;
use teseladb_sqlwire::messages::{Backend, Frontend, Initial, read_backend};

/// How long a new cluster has to be made, which is seconds in a machine that does nothing else.
pub const MADE: Duration = Duration::from_secs(180);

/// What a session goes over.
pub trait Wire: Read + Write + Send {}

impl<T: Read + Write + Send> Wire for T {}

/// A connection in clear.
fn plain(at: SocketAddr) -> Box<dyn Wire> {
    let socket = TcpStream::connect(at).unwrap();
    socket.set_read_timeout(Some(MADE)).unwrap();
    Box::new(socket)
}

/// A node whose port of SQL a [`Client`] connects to: in this process or in its own.
pub trait SqlPort {
    /// The first address of its port of SQL.
    fn sql_port(&self) -> SocketAddr;
}

impl SqlPort for Node {
    fn sql_port(&self) -> SocketAddr {
        self.rel_addrs()[0]
    }
}

impl SqlPort for NodeProc {
    fn sql_port(&self) -> SocketAddr {
        self.rel_addrs()[0]
    }
}

/// The rows of a statement, or its error as `state: message`.
pub type Rows = Result<Vec<Vec<String>>, String>;

/// A session of a node's port of SQL.
pub struct Client {
    socket: Box<dyn Wire>,
    bytes: Vec<u8>,
    /// What a cancellation of its statements carries.
    pub key: (i32, i32),
}

impl Client {
    /// Starts a session and gives it with what the node answered, up to where it waits for the client.
    pub fn enter(at: SocketAddr, user: &str) -> (Client, Vec<Backend>) {
        Client::enter_over(plain(at), user)
    }

    /// [`Client::enter`] over a connection made before.
    pub fn enter_over(mut socket: Box<dyn Wire>, user: &str) -> (Client, Vec<Backend>) {
        let params = vec![
            ("user".to_owned(), user.to_owned()),
            ("database".to_owned(), PRODUCT_LOWER.to_owned()),
        ];
        let mut bytes = Vec::new();
        Initial::Startup { params }.write(&mut bytes);
        socket.write_all(&bytes).unwrap();
        let mut client = Client { socket, bytes: Vec::new(), key: (0, 0) };
        let answer = client.answer();
        for message in &answer {
            if let Backend::BackendKeyData { process_id, secret_key } = message {
                client.key = (*process_id, *secret_key);
            }
        }
        (client, answer)
    }

    /// A session, once the cluster is made.
    pub fn new(at: SocketAddr) -> Client {
        Client::over(|| plain(at))
    }

    /// [`Client::new`] over the connections that `connect` makes.
    pub fn over(connect: impl Fn() -> Box<dyn Wire>) -> Client {
        let until = Instant::now() + MADE;
        loop {
            let (client, answer) = Client::enter_over(connect(), PRODUCT_LOWER);
            if matches!(answer.last(), Some(Backend::ReadyForQuery(_))) {
                return client;
            }
            assert_eq!(state(&answer).as_deref(), Some("57P03"), "{answer:?}");
            assert!(Instant::now() < until, "the cluster was not made: {answer:?}");
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// A session of a node, once the cluster is made.
    pub fn of(node: &impl SqlPort) -> Client {
        Client::new(node.sql_port())
    }

    /// A session of a role with its password over a connection made before, or the state of the refusal.
    pub fn sign_in(wire: Box<dyn Wire>, user: &str, password: &str) -> Result<Client, String> {
        let (mut client, mut answer) = Client::enter_over(wire, user);
        if let Some(Backend::AuthenticationSasl(_)) = answer.last() {
            answer = client.prove(user, password);
        }
        match answer.last() {
            Some(Backend::ReadyForQuery(_)) => Ok(client),
            _ => Err(state(&answer).unwrap_or_else(|| format!("{answer:?}"))),
        }
    }

    /// Asks for a session and says `reply` once the node asks for a proof, whose question is `asked`.
    fn proving(wire: Box<dyn Wire>, user: &str, asked: &[u8], reply: Vec<u8>) -> Client {
        let mut client = Client { socket: wire, bytes: Vec::new(), key: (0, 0) };
        let params = vec![
            ("user".to_owned(), user.to_owned()),
            ("database".to_owned(), PRODUCT_LOWER.to_owned()),
        ];
        let mut bytes = Vec::new();
        Initial::Startup { params }.write(&mut bytes);
        client.socket.write_all(&bytes).unwrap();
        let mut question = vec![0; asked.len()];
        client.socket.read_exact(&mut question).unwrap();
        assert_eq!(question, asked, "{}", String::from_utf8_lossy(&question));
        client.say(&Frontend::Password(reply));
        client
    }

    /// A session of a role whose rule asks for the password in clear, or the state of the refusal.
    pub fn with_password(
        wire: Box<dyn Wire>,
        user: &str,
        password: &str,
    ) -> Result<Client, String> {
        // `AuthenticationCleartextPassword`.
        const ASKED: [u8; 9] = [b'R', 0, 0, 0, 8, 0, 0, 0, 3];
        let reply = [password.as_bytes(), b"\0"].concat();
        let mut client = Client::proving(wire, user, &ASKED, reply);
        let answer = client.answer();
        match answer.last() {
            Some(Backend::ReadyForQuery(_)) => Ok(client),
            _ => Err(state(&answer).unwrap_or_else(|| format!("{answer:?}"))),
        }
    }

    /// A session of a role whose rule asks for a bearer token, or the state of the refusal and what the node said of the
    /// token.
    pub fn with_token(
        wire: Box<dyn Wire>,
        user: &str,
        token: &str,
    ) -> Result<Client, (String, String)> {
        const MECHANISM: &str = "OAUTHBEARER";
        let mut asked = Vec::new();
        Backend::AuthenticationSasl(vec![MECHANISM.to_owned()]).write(&mut asked);
        let first = format!("n,,\x01auth=Bearer {token}\x01\x01");
        let mut reply = [MECHANISM.as_bytes(), b"\0"].concat();
        reply.extend_from_slice(&u32::try_from(first.len()).unwrap().to_be_bytes());
        reply.extend_from_slice(first.as_bytes());
        let mut client = Client::proving(wire, user, &asked, reply);
        match client.next() {
            Some(Backend::AuthenticationOk) => {
                client.answer();
                Ok(client)
            }
            Some(Backend::AuthenticationSaslContinue(said)) => {
                client.say(&Frontend::Password(vec![1]));
                let refused = state(&client.answer()).unwrap_or_default();
                Err((refused, String::from_utf8(said).unwrap()))
            }
            other => panic!("{other:?}"),
        }
    }

    /// [`Client::sign_in`] in clear once the cluster is made and has the role.
    pub fn login(at: SocketAddr, user: &str, password: &str) -> Client {
        Client::login_over(|| plain(at), user, password)
    }

    /// [`Client::login`] over the connections that `connect` makes.
    pub fn login_over(connect: impl Fn() -> Box<dyn Wire>, user: &str, password: &str) -> Client {
        let until = Instant::now() + MADE;
        loop {
            match Client::sign_in(connect(), user, password) {
                Ok(client) => return client,
                Err(refused) => {
                    assert!(refused == "57P03" || refused == "28P01", "{user}: {refused}");
                    assert!(Instant::now() < until, "{user} never came in: {refused}");
                }
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Proves the password with SCRAM-SHA-256, and gives what the node says once it ends.
    fn prove(&mut self, user: &str, password: &str) -> Vec<Backend> {
        let mechanism = Mechanism::ScramSha256;
        let prepared = mechanism.prepare_password(user, password, false).unwrap();
        let (mut proof, first) =
            ClientSession::start(mechanism, user, &prepared, "the-nonce-of-a-test");
        let mut initial = mechanism.name().as_bytes().to_vec();
        initial.push(0);
        initial.extend_from_slice(&u32::try_from(first.len()).unwrap().to_be_bytes());
        initial.extend_from_slice(&first);
        self.say(&Frontend::Password(initial));
        let challenge = match self.next() {
            Some(Backend::AuthenticationSaslContinue(challenge)) => challenge,
            other => return other.into_iter().collect(),
        };
        self.say(&Frontend::Password(proof.respond(&challenge).unwrap()));
        let answer = self.answer();
        if let Some(Backend::AuthenticationSaslFinal(last)) = answer.first() {
            proof.verify(last).expect("the node knows the password");
        }
        for message in &answer {
            if let Backend::BackendKeyData { process_id, secret_key } = message {
                self.key = (*process_id, *secret_key);
            }
        }
        answer
    }

    fn say(&mut self, message: &Frontend) {
        let mut bytes = Vec::new();
        message.write(&mut bytes);
        self.socket.write_all(&bytes).unwrap();
    }

    fn next(&mut self) -> Option<Backend> {
        loop {
            if let Ok(Some((message, used))) = read_backend(&self.bytes) {
                self.bytes.drain(..used);
                return Some(message);
            }
            let mut more = [0; 8 << 10];
            match self.socket.read(&mut more) {
                Ok(n) if n > 0 => self.bytes.extend_from_slice(&more[..n]),
                _ => return None,
            }
        }
    }

    /// The next notification, with its channel and its payload, which has to be the next thing that comes.
    pub fn notification(&mut self) -> (String, String) {
        const HEAD: usize = 5;
        loop {
            if let [tag, a, b, c, d, ..] = self.bytes[..] {
                let end = 1 + u32::from_be_bytes([a, b, c, d]) as usize;
                if self.bytes.len() >= end {
                    let message: Vec<u8> = self.bytes.drain(..end).collect();
                    assert_eq!(tag, b'A', "{message:?}");
                    let texts = String::from_utf8(message[HEAD + 4..].to_vec()).unwrap();
                    let mut texts = texts.split('\0').map(str::to_owned);
                    return (texts.next().unwrap(), texts.next().unwrap());
                }
            }
            let mut more = [0; 8 << 10];
            let n = self.socket.read(&mut more).unwrap();
            assert!(n > 0, "the node closed");
            self.bytes.extend_from_slice(&more[..n]);
        }
    }

    /// The messages until the node waits for the client or closes.
    pub fn answer(&mut self) -> Vec<Backend> {
        let mut all = Vec::new();
        while let Some(message) = self.next() {
            let waits =
                matches!(message, Backend::ReadyForQuery(_) | Backend::AuthenticationSasl(_));
            all.push(message);
            if waits {
                break;
            }
        }
        all
    }

    pub fn send(&mut self, text: &str) {
        let mut bytes = Vec::new();
        Frontend::Query(text.to_owned()).write(&mut bytes);
        self.socket.write_all(&bytes).unwrap();
    }

    /// Sends all the messages of a statement of the extended protocol at once, the `Sync` too.
    pub fn send_at_once(&mut self, text: &str) {
        let mut bytes = Vec::new();
        let empty = String::new;
        let bind = Frontend::Bind {
            portal: empty(),
            statement: empty(),
            param_formats: Vec::new(),
            params: Vec::new(),
            result_formats: Vec::new(),
        };
        let parse = Frontend::Parse { name: empty(), query: text.into(), param_types: Vec::new() };
        for message in
            [parse, bind, Frontend::Execute { portal: empty(), max_rows: 0 }, Frontend::Sync]
        {
            message.write(&mut bytes);
        }
        self.socket.write_all(&bytes).unwrap();
    }

    /// Prepares a statement with a name.
    pub fn prepare(&mut self, name: &str, text: &str) -> Vec<Backend> {
        let parse =
            Frontend::Parse { name: name.into(), query: text.into(), param_types: Vec::new() };
        self.ask(&[parse, Frontend::Sync])
    }

    /// Runs a prepared statement with some values, as texts.
    pub fn execute(&mut self, name: &str, values: &[String]) -> Vec<Backend> {
        let bind = Frontend::Bind {
            portal: String::new(),
            statement: name.into(),
            param_formats: Vec::new(),
            params: values.iter().map(|v| Some(v.clone().into_bytes())).collect(),
            result_formats: Vec::new(),
        };
        self.ask(&[bind, Frontend::Execute { portal: String::new(), max_rows: 0 }, Frontend::Sync])
    }

    fn ask(&mut self, messages: &[Frontend]) -> Vec<Backend> {
        let mut bytes = Vec::new();
        messages.iter().for_each(|m| m.write(&mut bytes));
        self.socket.write_all(&bytes).unwrap();
        self.answer()
    }

    /// What it is told until the node closes.
    pub fn last_words(&mut self) -> Option<String> {
        let mut all = Vec::new();
        while let Some(message) = self.next() {
            assert!(!matches!(message, Backend::ReadyForQuery(_)), "the session goes on: {all:?}");
            all.push(message);
        }
        state(&all)
    }

    pub fn query(&mut self, text: &str) -> Vec<Backend> {
        self.send(text);
        self.answer()
    }

    /// The rows of a statement, a NULL as an empty text, or its error.
    pub fn attempt(&mut self, text: &str) -> Rows {
        self.send(text);
        self.rows_to_come()
    }

    /// The rows of the statement sent before, or its error.
    pub fn rows_to_come(&mut self) -> Rows {
        let answer = self.answer();
        if let Some(state) = state(&answer) {
            return Err(format!("{state}: {}", field(&answer, b'M').unwrap_or_default()));
        }
        if !matches!(answer.last(), Some(Backend::ReadyForQuery(_))) {
            return Err(format!("the node closed: {answer:?}"));
        }
        let value = |v: &Option<Vec<u8>>| String::from_utf8(v.clone().unwrap_or_default()).unwrap();
        let rows = answer.iter().filter_map(|m| match m {
            Backend::DataRow(values) => Some(values.iter().map(value).collect()),
            _ => None,
        });
        Ok(rows.collect())
    }

    /// The rows of a statement that has to go well.
    pub fn rows(&mut self, text: &str) -> Vec<Vec<String>> {
        self.attempt(text).unwrap_or_else(|e| panic!("{text}: {e}"))
    }

    /// Runs a statement that has to go well.
    pub fn run(&mut self, text: &str) {
        self.rows(text);
    }

    /// The only value of a statement that has to go well.
    pub fn one(&mut self, text: &str) -> String {
        let rows = self.rows(text);
        match rows.as_slice() {
            [row] if row.len() == 1 => row[0].clone(),
            _ => panic!("{text}: {rows:?}"),
        }
    }

    /// The first column of what a statement gives, which goes well.
    pub fn values(&mut self, text: &str) -> Vec<String> {
        let answer = self.query(text);
        assert_eq!(state(&answer), None, "{text}: {answer:?}");
        first_values(&answer)
    }

    /// The state a statement fails with.
    pub fn failure(&mut self, text: &str) -> String {
        let answer = self.query(text);
        state(&answer).unwrap_or_else(|| panic!("{text} went well: {answer:?}"))
    }
}

/// The state of the error among `messages`.
pub fn state(messages: &[Backend]) -> Option<String> {
    field(messages, b'C')
}

/// A field of the error among `messages`.
fn field(messages: &[Backend], code: u8) -> Option<String> {
    messages.iter().find_map(|m| match m {
        Backend::ErrorResponse(f) => f.iter().find(|(k, _)| *k == code).map(|(_, v)| v.clone()),
        _ => None,
    })
}

/// The first column of the rows among `messages`.
pub fn first_values(messages: &[Backend]) -> Vec<String> {
    let first = |values: &Vec<Option<Vec<u8>>>| {
        String::from_utf8(values[0].clone().unwrap_or_default()).unwrap()
    };
    messages
        .iter()
        .filter_map(|m| match m {
            Backend::DataRow(values) => Some(first(values)),
            _ => None,
        })
        .collect()
}
