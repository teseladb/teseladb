//! What the tests of the connection share: an engine of fixed answers and a client that speaks to the connection
//! as a BI tool does.

#![allow(dead_code, reason = "each test file uses a part of the support")]

use std::collections::HashMap;

use teseladb_auth::scram::{ClientSession, Credentials, Mechanism};
use teseladb_sqlwire::cancel::CancelKey;
use teseladb_sqlwire::connection::{Config, Connection, Step};
use teseladb_sqlwire::engine::{Column, Description, Engine, Outcome, Rows, SessionInfo};
use teseladb_sqlwire::errors::{SqlError, sqlstate};
use teseladb_sqlwire::messages::{Backend, Frontend, Initial, read_backend};
use teseladb_sqlwire::types::{ColumnType, Context, Value, oid};

pub const PASSWORD: &str = "pencil";
pub const USER: &str = "ana";
pub const KEY_BITS: u64 = 0x0123_4567_89ab_cdef;

/// Rows of a fixed result, then the error it ends with, if any.
pub struct FixedRows {
    pub rows: std::vec::IntoIter<Vec<Value>>,
    pub error: Option<SqlError>,
}

impl Rows for FixedRows {
    fn next_row(&mut self) -> Option<Result<Vec<Value>, SqlError>> {
        self.rows.next().map(Ok).or_else(|| self.error.take().map(Err))
    }
}

/// An engine with users and results given by the test.
#[derive(Default)]
pub struct FakeEngine {
    pub users: HashMap<(String, String), Credentials>,
    pub results: HashMap<String, (Vec<Column>, Vec<Vec<Value>>)>,
    /// Results whose rows end with this error after their rows.
    pub failing_rows: HashMap<String, SqlError>,
    pub executed: Vec<(String, Vec<Value>)>,
    pub sessions: Vec<SessionInfo>,
    /// The reported parameters the next `SET` changes, as the node would give them.
    pub on_set: Vec<(String, String)>,
    /// The changes not yet taken by the connection.
    pub changed: Vec<(String, String)>,
    /// Statements whose columns `describe` does not know (they are known when they run).
    pub undescribed: Vec<String>,
}

pub fn credentials(password: &str) -> Credentials {
    let mech = Mechanism::ScramSha256;
    let prepared = mech.prepare_password(USER, password, false).unwrap();
    Credentials::derive(mech, &prepared, b"0123456789abcdef0123456789ab", 4096)
}

pub fn int_column(name: &str) -> Column {
    Column { name: name.into(), ty: ColumnType::Int64 }
}

impl FakeEngine {
    pub fn with_user(user: &str, auth_source: &str) -> FakeEngine {
        let mut engine = FakeEngine::default();
        engine.users.insert((user.into(), auth_source.into()), credentials(PASSWORD));
        engine.results.insert(
            "SELECT n FROM t".into(),
            (vec![int_column("n")], (1..=5).map(|n| vec![Value::Int64(n)]).collect()),
        );
        engine.results.insert("SELECT $1".into(), (vec![int_column("x")], Vec::new()));
        engine
    }
}

impl Engine for FakeEngine {
    fn credentials(&mut self, user: &str, auth_source: &str) -> Option<Credentials> {
        self.users.get(&(user.to_owned(), auth_source.to_owned())).cloned()
    }

    fn describe(
        &mut self,
        _session: &SessionInfo,
        sql: &str,
        param_types: &[u32],
    ) -> Result<Description, SqlError> {
        let sql = sql.trim();
        if sql.starts_with("SET") || sql.starts_with("RESET") {
            return Ok(Description { param_types: param_types.to_vec(), columns: None });
        }
        let (columns, _) = self.results.get(sql).ok_or_else(|| unknown(sql))?;
        if self.undescribed.iter().any(|s| s == sql) {
            return Ok(Description { param_types: param_types.to_vec(), columns: None });
        }
        let params = sql.matches('$').count();
        let types = (0..params)
            .map(|i| param_types.get(i).copied().filter(|t| *t != 0).unwrap_or(oid::INT8))
            .collect();
        Ok(Description { param_types: types, columns: Some(columns.clone()) })
    }

    fn execute(
        &mut self,
        session: &SessionInfo,
        sql: &str,
        params: &[Value],
    ) -> Result<Outcome, SqlError> {
        let sql = sql.trim();
        self.executed.push((sql.to_owned(), params.to_vec()));
        self.sessions.push(session.clone());
        if sql.starts_with("SET") {
            self.changed.append(&mut self.on_set);
            return Ok(Outcome::Command("SET".into()));
        }
        if sql.starts_with("RESET") {
            return Ok(Outcome::Command("RESET".into()));
        }
        if sql == "SELECT $1" {
            return Ok(Outcome::Rows {
                columns: vec![int_column("x")],
                rows: Box::new(FixedRows { rows: vec![params.to_vec()].into_iter(), error: None }),
            });
        }
        let (columns, rows) = self.results.get(sql).cloned().ok_or_else(|| unknown(sql))?;
        let error = self.failing_rows.get(sql).cloned();
        Ok(Outcome::Rows { columns, rows: Box::new(FixedRows { rows: rows.into_iter(), error }) })
    }

    fn context(&self, _session: &SessionInfo) -> Context {
        Context::default()
    }

    fn reported_changes(&mut self) -> Vec<(String, String)> {
        std::mem::take(&mut self.changed)
    }
}

fn unknown(sql: &str) -> SqlError {
    SqlError::error(sqlstate::SYNTAX_ERROR, format!("syntax error in {sql}")).at(1)
}

pub fn config() -> Config {
    Config {
        tls_available: true,
        tls_required: false,
        node_version: "0.3.0".into(),
        time_zone: "UTC".into(),
        server_nonce: "servernonce".into(),
        decoy_key: [7; 32],
        cancel_key: CancelKey::from_random(KEY_BITS),
    }
}

/// A connection and its engine, spoken to as a client does.
pub struct Harness {
    pub conn: Connection,
    pub engine: FakeEngine,
    pub now: u64,
    pub last_step: Step,
}

pub fn read_all(mut bytes: &[u8]) -> Vec<Backend> {
    let mut out = Vec::new();
    while let Some((message, used)) = read_backend(bytes).expect("the node writes valid messages") {
        out.push(message);
        bytes = &bytes[used..];
    }
    assert!(bytes.is_empty(), "the node wrote a partial message");
    out
}

/// Checks that the node wrote whole messages. The one-byte answers to the requests of encryption (`S`, `N`) come
/// before them and are not messages.
pub fn whole_messages(mut out: &[u8]) {
    loop {
        let mut rest = out;
        let mut whole = true;
        while !rest.is_empty() {
            match read_backend(rest) {
                Ok(Some((_, used))) => rest = &rest[used..],
                _ => {
                    whole = false;
                    break;
                }
            }
        }
        if whole {
            return;
        }
        match out.split_first() {
            Some((b'S' | b'N', after)) => out = after,
            _ => panic!("the node wrote a partial or wrong message: {out:?}"),
        }
    }
}

impl Harness {
    pub fn new(engine: FakeEngine) -> Harness {
        Harness { conn: Connection::new(config(), 0), engine, now: 0, last_step: Step::Continue }
    }

    pub fn raw(&mut self, bytes: &[u8]) -> Vec<u8> {
        self.last_step = self.conn.receive(bytes, self.now, &mut self.engine);
        self.conn.take_output()
    }

    pub fn initial(&mut self, message: &Initial) -> Vec<Backend> {
        let mut bytes = Vec::new();
        message.write(&mut bytes);
        read_all(&self.raw(&bytes))
    }

    pub fn send(&mut self, messages: &[Frontend]) -> Vec<Backend> {
        let mut bytes = Vec::new();
        for m in messages {
            m.write(&mut bytes);
        }
        read_all(&self.raw(&bytes))
    }

    pub fn startup(&mut self, params: &[(&str, &str)]) -> Vec<Backend> {
        let params = params.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect();
        self.initial(&Initial::Startup { params })
    }

    /// The whole SCRAM exchange with this password; gives what the node answered to the last message.
    pub fn scram(
        &mut self,
        password: &str,
        mechanism: &str,
        binding: Option<&[u8]>,
    ) -> Vec<Backend> {
        let mech = Mechanism::ScramSha256;
        let prepared = mech.prepare_password("", password, false).unwrap();
        let (mut client, first) = match binding {
            Some(data) => ClientSession::start_with_channel_binding(
                mech,
                "",
                &prepared,
                "clientnonce",
                "tls-server-end-point",
                data,
            ),
            None => ClientSession::start(mech, "", &prepared, "clientnonce"),
        };
        let mut initial = mechanism.as_bytes().to_vec();
        initial.push(0);
        initial.extend_from_slice(&i32::try_from(first.len()).unwrap().to_be_bytes());
        initial.extend_from_slice(&first);
        let answer = self.send(&[Frontend::Password(initial)]);
        let Some(Backend::AuthenticationSaslContinue(server_first)) = answer.first() else {
            return answer;
        };
        let last = client.respond(server_first).unwrap();
        let answer = self.send(&[Frontend::Password(last)]);
        if let Some(Backend::AuthenticationSaslFinal(v)) = answer.first() {
            client.verify(v).expect("the node proves it knows the password");
        }
        answer
    }

    /// A connection authenticated as [`USER`].
    pub fn ready(engine: FakeEngine) -> Harness {
        let mut h = Harness::new(engine);
        h.startup(&[("user", USER), ("database", "shop")]);
        let answer = h.scram(PASSWORD, "SCRAM-SHA-256", None);
        assert!(matches!(answer.last(), Some(Backend::ReadyForQuery(_))), "{answer:?}");
        h
    }
}

/// The SQLSTATE of an error response.
pub fn sqlstate_of(message: &Backend) -> Option<&str> {
    match message {
        Backend::ErrorResponse(fields) => {
            fields.iter().find(|(c, _)| *c == b'C').map(|(_, v)| v.as_str())
        }
        _ => None,
    }
}
