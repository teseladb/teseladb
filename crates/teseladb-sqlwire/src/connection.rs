//! One connection of the BI protocol as a state machine (025 FR-069 to FR-071, research.md R3): the server gives it
//! the bytes it receives with the time, and sends what it leaves in its output. The TLS, the socket and the clock
//! stay in the server; the statements run in the [`Engine`].
//!
//! The start and the authentication have [`START_DEADLINE_MS`] to end, and their messages
//! [`UNAUTHENTICATED_MAX_MESSAGE`] bytes each. After them a message may have [`MAX_MESSAGE`] bytes.

use teseladb_columns::hash_table::HashMap;

use crate::auth::{SaslServer, SaslStep};
use crate::cancel::CancelKey;
use crate::engine::{Engine, Outcome, Rows, SessionInfo};
use crate::errors::{SqlError, sqlstate};
use crate::messages::{
    Backend, Frontend, Initial, MAX_COUNT, MAX_MESSAGE, TxStatus, UNAUTHENTICATED_MAX_MESSAGE,
    WireError, read_frontend, read_initial,
};
use crate::startup::{ENCRYPTION_NO, StartupParams, TLS_YES};
use crate::types::{ColumnType, Context};

/// The time the start and the authentication have, in milliseconds.
pub const START_DEADLINE_MS: u64 = 10_000;
/// The time an authenticated connection may stay without sending anything, in milliseconds: 10 minutes. The
/// drivers' port has no such limit; the HTTP port closes after 2 minutes, too short for the pools of the BI tools,
/// which keep their connections between a dashboard's refreshes.
pub const IDLE_TIMEOUT_MS: u64 = 600_000;

/// What the server does after giving the connection its bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Send the output and go on reading.
    Continue,
    /// Send the output (the `S` answer) and then the TLS handshake; call [`Connection::tls_established`] after it.
    StartTls,
    /// A cancellation for another connection: find the one with this key and cancel it. Then close this one.
    Cancel(CancelKey),
    /// Send the output and close the connection.
    Close,
}

/// How the connection is set up by the server.
#[derive(Clone, Debug)]
pub struct Config {
    /// Whether the server takes a request of TLS.
    pub tls_available: bool,
    /// Whether a start without TLS is refused (013 FR-034 relaxes it).
    pub tls_required: bool,
    /// The node's version, announced after `server_version`.
    pub node_version: String,
    /// The name of the session's time zone, announced in `TimeZone`.
    pub time_zone: String,
    /// The node's random part of the SCRAM nonce of this connection.
    pub server_nonce: String,
    /// The node's key for the users that do not exist.
    pub decoy_key: [u8; 32],
    /// The key of this connection, from 64 random bits.
    pub cancel_key: CancelKey,
}

enum Phase {
    /// Before the start message: TLS may be asked for.
    Initial,
    /// Authenticating.
    Authenticating { params: Box<StartupParams>, sasl: Box<SaslServer> },
    /// Ready for queries.
    Ready,
    /// Ended: nothing more is read.
    Closed,
}

pub(crate) struct Statement {
    pub(crate) sql: String,
    pub(crate) param_types: Vec<u32>,
    pub(crate) columns: Option<Vec<crate::engine::Column>>,
}

pub(crate) enum PortalState {
    /// Not run yet: its parameters are bound.
    Bound(Vec<crate::types::Value>),
    /// Running: rows left to send, and how many were sent.
    Running(Box<dyn Rows>, u64),
    /// Done: its completion was sent.
    Done,
}

pub(crate) struct Portal {
    pub(crate) sql: String,
    pub(crate) columns: Option<Vec<crate::engine::Column>>,
    pub(crate) formats: Vec<i16>,
    pub(crate) state: PortalState,
}

/// The most prepared statements a connection keeps: a client that never closes them is refused more instead of
/// growing the node's memory.
pub const MAX_STATEMENTS: usize = 10_000;
/// The most bytes of text its prepared statements hold together.
pub const MAX_STATEMENT_BYTES: usize = 64 << 20;
/// The most portals a connection keeps open; each may hold a statement's cursor.
pub const MAX_PORTALS: usize = 1_000;

/// The bytes of output past which the connection stops writing rows until the server has sent them: a result is
/// never held whole in memory, however many rows it has.
pub const OUTPUT_HIGH_WATER: usize = 1 << 20;

/// How a run of [`Connection::send_rows`] stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Sent {
    /// The rows ended.
    Ended,
    /// The client's limit of rows was reached: the portal is suspended.
    Limit,
    /// The output reached [`OUTPUT_HIGH_WATER`]: the rows go on once it was sent.
    Full,
}

/// A result whose rows stopped at [`OUTPUT_HIGH_WATER`], with what follows it.
pub(crate) struct Paused {
    pub(crate) rows: Box<dyn Rows>,
    pub(crate) columns: Vec<crate::engine::Column>,
    pub(crate) formats: Vec<i16>,
    /// The rows sent of the whole result.
    pub(crate) sent: u64,
    /// The rows sent by this `Execute`, which its limit counts.
    pub(crate) this_time: u64,
    pub(crate) then: Then,
}

/// What comes after a paused result.
pub(crate) enum Then {
    /// The statements of the simple query after this one, then `ReadyForQuery`.
    Simple(Vec<String>),
    /// The `Execute` of portal `name`, whose limit of rows is `max_rows` (0 none); the portal takes its place again.
    Execute {
        /// The portal's name.
        name: String,
        /// Its text.
        sql: String,
        /// The `Execute`'s limit.
        max_rows: u64,
    },
}

/// One connection.
pub struct Connection {
    config: Config,
    phase: Phase,
    tls: bool,
    binding: Option<Vec<u8>>,
    started_ms: u64,
    /// When the client last sent bytes, or the connection last went on with a paused result.
    last_ms: u64,
    input: Vec<u8>,
    output: Vec<u8>,
    pub(crate) session: Option<SessionInfo>,
    pub(crate) tx: TxStatus,
    pub(crate) statements: HashMap<String, Statement>,
    pub(crate) portals: HashMap<String, Portal>,
    /// After an error of an extended query: messages are dropped until `Sync`.
    pub(crate) skipping: bool,
    /// The client asked to cancel the running statement.
    pub(crate) cancelled: bool,
    /// A result that waits for its output to be sent; no message is read until it ends.
    pub(crate) paused: Option<Paused>,
    /// The authentication just ended with bytes left after it: they wait for the next call, so that the server
    /// admits the user (address restrictions, its tenant's state and connections) before any statement runs.
    held: bool,
}

impl Connection {
    /// A connection accepted at `now_ms`.
    pub fn new(config: Config, now_ms: u64) -> Connection {
        Connection {
            config,
            phase: Phase::Initial,
            tls: false,
            binding: None,
            started_ms: now_ms,
            last_ms: now_ms,
            input: Vec::new(),
            output: Vec::new(),
            session: None,
            tx: TxStatus::Idle,
            statements: <HashMap<_, _>>::default(),
            portals: <HashMap<_, _>>::default(),
            skipping: false,
            cancelled: false,
            paused: None,
            held: false,
        }
    }

    /// Whether the connection has more to do without new bytes: once its output was sent, the server calls
    /// [`Connection::receive`] again with no bytes instead of waiting for the client.
    pub fn has_pending(&self) -> bool {
        self.paused.is_some() || self.held
    }

    /// The key of this connection.
    pub fn cancel_key(&self) -> CancelKey {
        self.config.cancel_key
    }

    /// Whether the session is authenticated and taking queries.
    pub fn is_ready(&self) -> bool {
        matches!(self.phase, Phase::Ready)
    }

    /// The bytes to send, taken.
    pub fn take_output(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.output)
    }

    /// The TLS handshake ended; `binding` is the hash of the server's certificate for `tls-server-end-point`.
    pub fn tls_established(&mut self, binding: Vec<u8>) {
        self.tls = true;
        self.binding = Some(binding);
    }

    /// Cuts the running statement, as a `killOp` does: the portal ends with `57014` at its next row.
    pub fn cancel(&mut self) {
        self.cancelled = true;
    }

    /// When the server closes the connection if the client sends nothing more: [`START_DEADLINE_MS`] after it was
    /// accepted until the user is in, then [`IDLE_TIMEOUT_MS`] after its last activity.
    pub fn deadline_ms(&self) -> u64 {
        if self.is_ready() {
            self.last_ms.saturating_add(IDLE_TIMEOUT_MS)
        } else {
            self.started_ms.saturating_add(START_DEADLINE_MS)
        }
    }

    /// Ends the connection when the start or the authentication took longer than they may.
    pub fn check_deadline(&mut self, now_ms: u64) -> Step {
        if matches!(self.phase, Phase::Initial | Phase::Authenticating { .. })
            && now_ms.saturating_sub(self.started_ms) > START_DEADLINE_MS
        {
            return self.fatal(&SqlError::fatal(
                sqlstate::CONNECTION_TIMEOUT,
                "the start and the authentication took longer than 10 s",
            ));
        }
        Step::Continue
    }

    pub(crate) fn send(&mut self, message: &Backend) {
        message.write(&mut self.output);
    }

    pub(crate) fn out(&mut self) -> &mut Vec<u8> {
        &mut self.output
    }

    fn fatal(&mut self, error: &SqlError) -> Step {
        self.send(&error.response());
        self.phase = Phase::Closed;
        Step::Close
    }

    pub(crate) fn context(&self, engine: &dyn Engine) -> Context {
        self.session.as_ref().map(|s| engine.context(s)).unwrap_or_default()
    }

    /// Takes bytes received at `now_ms` and runs every message they complete.
    pub fn receive(&mut self, bytes: &[u8], now_ms: u64, engine: &mut dyn Engine) -> Step {
        if matches!(self.phase, Phase::Closed) {
            return Step::Close;
        }
        if let Step::Close = self.check_deadline(now_ms) {
            return Step::Close;
        }
        self.input.extend_from_slice(bytes);
        self.last_ms = self.last_ms.max(now_ms);
        self.held = false;
        let mut used = 0;
        let step = loop {
            let was_ready = self.is_ready();
            if self.paused.is_some() {
                self.go_on(engine);
                if self.paused.is_some() {
                    // The output is full again: the next call, once it was sent, goes on.
                    break Step::Continue;
                }
                continue;
            }
            let rest = &self.input[used..];
            if rest.is_empty() {
                break Step::Continue;
            }
            let step = if matches!(self.phase, Phase::Initial) {
                match read_initial(rest) {
                    Ok(Some((message, n))) => {
                        used += n;
                        self.initial(message)
                    }
                    Ok(None) => break Step::Continue,
                    Err(e) => self.fatal(&wire_error(e)),
                }
            } else {
                let limit = if self.is_ready() { MAX_MESSAGE } else { UNAUTHENTICATED_MAX_MESSAGE };
                match read_frontend(rest, limit) {
                    Ok(Some((message, n))) => {
                        used += n;
                        self.message(message, engine)
                    }
                    Ok(None) => break Step::Continue,
                    Err(e) => self.fatal(&wire_error(e)),
                }
            };
            if step != Step::Continue {
                break step;
            }
            if !was_ready && self.is_ready() {
                // The proof was answered: what the client sent after it is read on the next call, once the server
                // admitted the user. Until then no statement runs.
                self.held = used < self.input.len();
                break Step::Continue;
            }
        };
        if step == Step::StartTls {
            // The handshake starts after the `S`: nothing the client sent after its request is read in clear.
            self.input.clear();
        } else {
            self.input.drain(..used);
        }
        step
    }

    fn initial(&mut self, message: Initial) -> Step {
        match message {
            Initial::SslRequest if self.config.tls_available && !self.tls => {
                self.output.push(TLS_YES);
                Step::StartTls
            }
            Initial::SslRequest | Initial::GssEncRequest => {
                self.output.push(ENCRYPTION_NO);
                Step::Continue
            }
            Initial::Cancel { process_id, secret_key } => {
                self.phase = Phase::Closed;
                Step::Cancel(CancelKey { process_id, secret_key })
            }
            Initial::Startup { params } => self.start(params, 0),
            Initial::StartupNewer { minor, params } => self.start(params, minor),
        }
    }

    /// The start of a session that asked for minor version `minor` of 3: a later one than 3.0, or options of the
    /// protocol (`_pq_.*`), are answered with `NegotiateProtocolVersion` (3.0 and the options left out) before the
    /// authentication, as the protocol's servers do, and the session goes on in 3.0.
    fn start(&mut self, params: Vec<(String, String)>, minor: u16) -> Step {
        let (unrecognized, params): (Vec<_>, Vec<_>) =
            params.into_iter().partition(|(name, _)| name.starts_with("_pq_."));
        let unrecognized: Vec<String> = unrecognized.into_iter().map(|(name, _)| name).collect();
        if self.config.tls_required && !self.tls {
            return self.fatal(&SqlError::fatal(
                sqlstate::INVALID_AUTHORIZATION,
                "the connection must use TLS",
            ));
        }
        let params = match StartupParams::from_params(&params) {
            Ok(p) => p,
            Err(e) => return self.fatal(&e),
        };
        if minor > 0 || !unrecognized.is_empty() {
            self.send(&Backend::NegotiateProtocolVersion { newest_minor: 0, unrecognized });
        }
        let sasl = SaslServer::new(
            self.binding.clone(),
            self.config.server_nonce.clone(),
            self.config.decoy_key,
        );
        self.send(&sasl.offer());
        self.phase = Phase::Authenticating { params: Box::new(params), sasl: Box::new(sasl) };
        Step::Continue
    }

    fn message(&mut self, message: Frontend, engine: &mut dyn Engine) -> Step {
        if let Phase::Authenticating { .. } = self.phase {
            return self.authenticate(message, engine);
        }
        match message {
            Frontend::Terminate => {
                self.phase = Phase::Closed;
                Step::Close
            }
            Frontend::Password(_) => {
                self.fatal(&SqlError::fatal(sqlstate::PROTOCOL_VIOLATION, "already authenticated"))
            }
            // After an error of an extended query the protocol drops every message until `Sync`, a simple query
            // too: it neither runs nor answers.
            Frontend::Query(_) if self.skipping => Step::Continue,
            Frontend::Query(text) => {
                self.simple_query(&text, engine);
                Step::Continue
            }
            other => {
                self.extended(other, engine);
                Step::Continue
            }
        }
    }

    fn authenticate(&mut self, message: Frontend, engine: &mut dyn Engine) -> Step {
        let Frontend::Password(payload) = message else {
            return self
                .fatal(&SqlError::fatal(sqlstate::PROTOCOL_VIOLATION, "expected a SASL response"));
        };
        let Phase::Authenticating { params, sasl } = &mut self.phase else {
            return Step::Close;
        };
        let credentials = engine.credentials(&params.user, &params.auth_source);
        match sasl.step(&payload, &params.user, credentials) {
            Err(e) => self.fatal(&e),
            Ok(SaslStep::Continue(data)) => {
                self.send(&Backend::AuthenticationSaslContinue(data));
                Step::Continue
            }
            Ok(SaslStep::Done(data)) => {
                let params = params.clone();
                self.send(&Backend::AuthenticationSaslFinal(data));
                self.send(&Backend::AuthenticationOk);
                for status in
                    params.parameter_status(&self.config.node_version, &self.config.time_zone)
                {
                    self.send(&status);
                }
                self.send(&self.config.cancel_key.backend_key_data());
                self.send(&Backend::ReadyForQuery(TxStatus::Idle));
                self.session = Some(SessionInfo {
                    user: params.user,
                    auth_source: params.auth_source,
                    database: params.database,
                    settings: params.settings,
                });
                self.phase = Phase::Ready;
                Step::Continue
            }
        }
    }

    /// Sends rows of a running result until it ends, `this_time` reaches `max_rows` (0 is no limit) or the output
    /// reaches [`OUTPUT_HIGH_WATER`]; says which. An error of a row or a cancellation ends it with its error.
    pub(crate) fn send_rows(
        &mut self,
        rows: &mut dyn Rows,
        columns: &[crate::engine::Column],
        formats: &[i16],
        max_rows: u64,
        sent: &mut u64,
        this_time: &mut u64,
        ctx: Context,
    ) -> Result<Sent, SqlError> {
        loop {
            if self.cancelled {
                self.cancelled = false;
                return Err(SqlError::error(
                    sqlstate::QUERY_CANCELED,
                    "canceling statement due to user request",
                ));
            }
            if max_rows != 0 && *this_time == max_rows {
                return Ok(Sent::Limit);
            }
            if self.output.len() >= OUTPUT_HIGH_WATER {
                return Ok(Sent::Full);
            }
            let Some(row) = rows.next_row() else {
                return Ok(Sent::Ended);
            };
            let row = row?;
            let encoded: Vec<Option<Vec<u8>>> = row
                .iter()
                .zip(columns)
                .enumerate()
                .map(|(i, (value, column))| encode(value, &column.ty, format_of(formats, i), ctx))
                .collect();
            check_row(&encoded)?;
            crate::messages::write_data_row(self.out(), encoded.iter().map(|v| v.as_deref()));
            *this_time += 1;
            *sent += 1;
        }
    }

    /// Goes on with the paused result once its output was sent: more rows, then what follows it.
    fn go_on(&mut self, engine: &mut dyn Engine) {
        let Some(mut paused) = self.paused.take() else {
            return;
        };
        let ctx = self.context(engine);
        let max_rows = match &paused.then {
            Then::Simple(_) => 0,
            Then::Execute { max_rows, .. } => *max_rows,
        };
        let result = self.send_rows(
            paused.rows.as_mut(),
            &paused.columns,
            &paused.formats,
            max_rows,
            &mut paused.sent,
            &mut paused.this_time,
            ctx,
        );
        if let Ok(Sent::Full) = result {
            self.paused = Some(paused);
            return;
        }
        let Paused { rows, columns, formats, sent, then, .. } = paused;
        match (result, then) {
            (Ok(Sent::Full), _) => unreachable!("a full output was kept above"),
            (Ok(Sent::Ended | Sent::Limit), Then::Simple(rest)) => {
                self.send(&Backend::CommandComplete(format!("SELECT {sent}")));
                self.simple_statements(rest, engine);
            }
            (Err(e), Then::Simple(_)) => {
                self.send(&e.response());
                let tx = self.tx;
                self.send(&Backend::ReadyForQuery(tx));
            }
            (Ok(Sent::Ended), Then::Execute { name, sql, .. }) => {
                self.send(&Backend::CommandComplete(format!("SELECT {sent}")));
                let portal =
                    Portal { sql, columns: Some(columns), formats, state: PortalState::Done };
                self.portals.insert(name, portal);
            }
            (Ok(Sent::Limit), Then::Execute { name, sql, .. }) => {
                self.send(&Backend::PortalSuspended);
                let state = PortalState::Running(rows, sent);
                let portal = Portal { sql, columns: Some(columns), formats, state };
                self.portals.insert(name, portal);
            }
            // A portal that failed is gone, and the extended query drops messages until `Sync`.
            (Err(e), Then::Execute { .. }) => {
                self.send(&e.response());
                self.skipping = true;
            }
        }
    }

    pub(crate) fn run(
        &mut self,
        sql: &str,
        params: &[crate::types::Value],
        engine: &mut dyn Engine,
    ) -> Result<Outcome, SqlError> {
        self.cancelled = false;
        let session = self.session.as_ref().expect("a ready connection has its session");
        let outcome = engine.execute(session, sql, params);
        self.report_changes(engine);
        outcome
    }

    /// Sends a `ParameterStatus` for each reported parameter the engine changed (a `SET application_name`, the
    /// start's `TimeZone` given to the session), before the statement's own answer, as the protocol does.
    /// A change whose name or value holds a NUL is not announced: the protocol's strings end at it, so the client
    /// would be told a value cut short (the node's variables refuse such a value at `SET`).
    pub(crate) fn report_changes(&mut self, engine: &mut dyn Engine) {
        for (name, value) in engine.reported_changes() {
            if name.contains('\0') || value.contains('\0') {
                continue;
            }
            self.send(&Backend::ParameterStatus { name, value });
        }
    }
}

/// Refuses a statement with more parameters than `ParameterDescription` and `Bind` can count: the engine checks it
/// before it makes anything of that size, since the count comes from the client's text (`$40000`).
///
/// # Errors
///
/// `54000` past [`MAX_COUNT`].
pub fn check_parameters(count: usize) -> Result<(), SqlError> {
    if count > MAX_COUNT {
        return Err(SqlError::error(
            sqlstate::PROGRAM_LIMIT_EXCEEDED,
            format!("a statement has {MAX_COUNT} parameters at most, not {count}"),
        ));
    }
    Ok(())
}

/// Refuses a result with more columns than `RowDescription` and `DataRow` can count.
///
/// # Errors
///
/// `54011` past [`MAX_COUNT`].
pub fn check_columns(columns: &[crate::engine::Column]) -> Result<(), SqlError> {
    if columns.len() > MAX_COUNT {
        return Err(SqlError::error(
            sqlstate::TOO_MANY_COLUMNS,
            format!("a result has {MAX_COUNT} columns at most, not {}", columns.len()),
        ));
    }
    Ok(())
}

/// Refuses a row whose values do not fit a message of [`MAX_MESSAGE`] bytes: its length would not fit the length
/// of its message.
fn check_row(values: &[Option<Vec<u8>>]) -> Result<(), SqlError> {
    let bytes = values.iter().map(|v| 4 + v.as_ref().map_or(0, Vec::len)).sum::<usize>();
    if bytes > MAX_MESSAGE {
        return Err(SqlError::error(
            sqlstate::PROGRAM_LIMIT_EXCEEDED,
            format!("a row of {bytes} bytes is over the {MAX_MESSAGE} bytes of a message"),
        ));
    }
    Ok(())
}

/// The format of column `i` by the rule of `Bind`: none is all text, one is for all, else one each.
pub(crate) fn format_of(formats: &[i16], i: usize) -> i16 {
    match formats {
        [] => crate::types::FORMAT_TEXT,
        [one] => *one,
        many => many.get(i).copied().unwrap_or(crate::types::FORMAT_TEXT),
    }
}

fn encode(
    value: &crate::types::Value,
    ty: &ColumnType,
    format: i16,
    ctx: Context,
) -> Option<Vec<u8>> {
    if format == crate::types::FORMAT_BINARY {
        crate::types::to_binary(value, ty, ctx)
    } else {
        crate::types::to_text(value, ty, ctx).map(String::into_bytes)
    }
}

fn wire_error(e: WireError) -> SqlError {
    match e {
        WireError::Unsupported("client_encoding") => SqlError::fatal(
            sqlstate::INVALID_PARAMETER_VALUE,
            "the node speaks only the client encoding UTF8",
        ),
        WireError::Unsupported(_) | WireError::Malformed(_) | WireError::TooLarge { .. } => {
            SqlError::fatal(sqlstate::PROTOCOL_VIOLATION, e.to_string())
        }
    }
}
