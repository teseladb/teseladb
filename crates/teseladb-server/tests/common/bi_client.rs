//! A client of the BI protocol in clear for the tests of the tenants' limits on the port of the BI tools (025 FR-079):
//! it signs in with SCRAM-SHA-256 and runs simple queries. The tests of the port itself, over TLS and with the bound
//! mechanism, have their own in `sql_listener.rs`.

#![allow(dead_code)]

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

use teseladb_auth::scram::{ClientSession, Mechanism};
use teseladb_sqlwire::messages::{Backend, Frontend, Initial, read_backend};

/// The mechanism the client signs in with.
const MECHANISM: &str = "SCRAM-SHA-256";

/// A connection of the BI protocol in clear.
pub struct Bi {
    s: TcpStream,
    buf: Vec<u8>,
}

impl Bi {
    /// Connects to `at`.
    pub fn connect(at: SocketAddr) -> Bi {
        let s = TcpStream::connect(at).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        Bi { s, buf: Vec::new() }
    }

    /// Sends `messages` without reading the answer.
    pub fn send(&mut self, messages: &[Frontend]) {
        let mut out = Vec::new();
        for m in messages {
            m.write(&mut out);
        }
        let _ = self.s.write_all(&out);
    }

    /// The next message of the node; `None` once it closed.
    pub fn next(&mut self) -> Option<Backend> {
        loop {
            if let Ok(Some((m, used))) = read_backend(&self.buf) {
                self.buf.drain(..used);
                return Some(m);
            }
            let mut more = vec![0u8; 64 << 10];
            let n = self.s.read(&mut more).unwrap_or(0);
            if n == 0 {
                return None;
            }
            self.buf.extend_from_slice(&more[..n]);
        }
    }

    /// The messages up to `ReadyForQuery`, a fatal error or the close.
    pub fn until_ready(&mut self) -> Vec<Backend> {
        let mut all = Vec::new();
        while let Some(m) = self.next() {
            let end = matches!(m, Backend::ReadyForQuery(_)) || fatal(&m);
            all.push(m);
            if end {
                break;
            }
        }
        all
    }

    /// Starts a session of `user` with `password` on `database`: the node's answers up to `ReadyForQuery`, a fatal
    /// error or the close.
    pub fn login(&mut self, user: &str, password: &str, database: &str) -> Vec<Backend> {
        let params = vec![
            ("user".to_owned(), user.to_owned()),
            ("database".to_owned(), database.to_owned()),
        ];
        let mut start = Vec::new();
        Initial::Startup { params }.write(&mut start);
        let _ = self.s.write_all(&start);
        match self.next() {
            Some(Backend::AuthenticationSasl(_)) => {}
            Some(other) => return self.after(other),
            None => return Vec::new(),
        }
        let mech = Mechanism::ScramSha256;
        let prepared = mech.prepare_password("", password, false).unwrap();
        let (mut client, first) = ClientSession::start(mech, "", &prepared, "bi-limits-nonce");
        let mut initial = MECHANISM.as_bytes().to_vec();
        initial.push(0);
        initial.extend_from_slice(&i32::try_from(first.len()).unwrap().to_be_bytes());
        initial.extend_from_slice(&first);
        self.send(&[Frontend::Password(initial)]);
        let server_first = match self.next() {
            Some(Backend::AuthenticationSaslContinue(server_first)) => server_first,
            Some(other) => return self.after(other),
            None => return Vec::new(),
        };
        let last = client.respond(&server_first).unwrap();
        self.send(&[Frontend::Password(last)]);
        self.until_ready()
    }

    /// `first` and the messages after it up to `ReadyForQuery`, a fatal error or the close.
    fn after(&mut self, first: Backend) -> Vec<Backend> {
        if matches!(first, Backend::ReadyForQuery(_)) || fatal(&first) {
            return vec![first];
        }
        let mut all = vec![first];
        all.extend(self.until_ready());
        all
    }

    /// The answer of the simple query `text`.
    pub fn query(&mut self, text: &str) -> Vec<Backend> {
        self.send(&[Frontend::Query(text.to_owned())]);
        self.until_ready()
    }
}

/// Whether `m` is an error that ends the connection.
pub fn fatal(m: &Backend) -> bool {
    matches!(m, Backend::ErrorResponse(f) if f.iter().any(|(k, v)| *k == b'S' && v == "FATAL"))
}

/// The SQLSTATE of the first error of `messages`.
pub fn sqlstate(messages: &[Backend]) -> Option<String> {
    messages.iter().find_map(|m| match m {
        Backend::ErrorResponse(f) => f.iter().find(|(k, _)| *k == b'C').map(|(_, v)| v.clone()),
        _ => None,
    })
}

/// Whether `messages` are those of a session that started.
pub fn signed_in(messages: &[Backend]) -> bool {
    messages.contains(&Backend::AuthenticationOk)
        && matches!(messages.last(), Some(Backend::ReadyForQuery(_)))
}
