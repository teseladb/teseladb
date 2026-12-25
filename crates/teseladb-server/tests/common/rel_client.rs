//! A client of the port of the SQL sessions for the tests of running nodes. A file declares it with
//! `#[path = "common/rel_client.rs"] mod rel_client;`.

// Each test binary that includes this module uses only part of it.
#![allow(dead_code)]

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

use teseladb_names::rel::PRODUCT_LOWER;
use teseladb_sqlwire::messages::{Backend, Frontend, Initial, read_backend};

/// How long a new cluster has to be made.
pub const MADE: Duration = Duration::from_secs(60);

/// What a session goes over.
pub trait Wire: Read + Write + Send {}

impl<T: Read + Write + Send> Wire for T {}

/// A connection in clear.
fn plain(at: SocketAddr) -> Box<dyn Wire> {
    let socket = TcpStream::connect(at).unwrap();
    socket.set_read_timeout(Some(MADE)).unwrap();
    Box::new(socket)
}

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
}

/// The state of the error among `messages`.
pub fn state(messages: &[Backend]) -> Option<String> {
    messages.iter().find_map(|m| match m {
        Backend::ErrorResponse(f) => f.iter().find(|(k, _)| *k == b'C').map(|(_, v)| v.clone()),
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
