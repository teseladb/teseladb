//! Translated from fe-exec.c and fe-protocol3.c of the client library of the reference (see the NOTICE of
//! teseladb-rel-session): the orders of a client and the answers of the server, without I/O.

use teseladb_rel_core::remote::{Answer, Block, Copied, CopyShape, RemoteColumn, Request, Tuples};
use teseladb_rel_core::{Oid, Severity, SqlError, SqlState, states};

use super::super::message::Body;
use super::super::out::Writer;
use super::super::tag;
use super::channel::Channel;

const HEADER: usize = 5;
/// The longest message that is believed of a type that is never long.
const SHORT: usize = 30_000;
const LONG: &[u8] = b"TDdVENA";
const PARAMETERS: usize = 65_535;

/// What the other side did when it went away.
pub(super) const LOST: &str = "server closed the connection unexpectedly\n\tThis probably means the server terminated abnormally\n\tbefore or while processing the request.";

/// The messages of the server that come cut in any way.
#[derive(Default)]
pub(super) struct Input {
    bytes: Vec<u8>,
    start: usize,
}

impl Input {
    pub(super) fn push(&mut self, bytes: &[u8]) {
        if self.start > 0 {
            self.bytes.drain(..self.start);
            self.start = 0;
        }
        self.bytes.extend_from_slice(bytes);
    }

    pub(super) fn is_empty(&self) -> bool {
        self.start == self.bytes.len()
    }

    /// The first byte that waits.
    pub(super) fn first(&self) -> Option<u8> {
        self.bytes.get(self.start).copied()
    }

    /// Takes that byte.
    pub(super) fn skip(&mut self) {
        self.start = (self.start + 1).min(self.bytes.len());
    }

    /// The length the message that waits says it has, without its type.
    pub(super) fn length(&self) -> Option<i32> {
        let length = self.bytes.get(self.start + 1..self.start + HEADER)?;
        length.try_into().ok().map(i32::from_be_bytes)
    }

    /// The type and the body of the next message; `None` while it is not whole.
    fn peek(&self) -> Result<Option<(u8, &[u8])>, String> {
        let (Some(kind), Some(length)) = (self.first(), self.length()) else { return Ok(None) };
        let size = usize::try_from(length).unwrap_or(0);
        if size < 4 || (size > SHORT && !LONG.contains(&kind)) {
            return Err(format!(
                "lost synchronization with server: got message type \"{}\", length {length}",
                char::from(kind)
            ));
        }
        let from = self.start + HEADER;
        Ok(self.bytes.get(from..from + size - 4).map(|body| (kind, body)))
    }

    /// Takes the next message.
    pub(super) fn take(&mut self) -> Result<Option<(u8, Vec<u8>)>, String> {
        let Some((kind, body)) = self.peek()? else { return Ok(None) };
        let message = (kind, body.to_vec());
        self.start += HEADER + message.1.len();
        if self.is_empty() {
            self.start = 0;
            self.bytes.clear();
            self.bytes.shrink_to(64 << 10);
        }
        Ok(Some(message))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Order {
    Query,
    Extended,
    Prepare,
    Describe,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Idle,
    Busy,
    CopyIn,
    CopyOut,
    CopyBoth,
}

/// What there is for whoever waits for an answer.
#[derive(Debug)]
pub enum Taken {
    /// Nothing until more comes.
    Wait,
    /// The order ended.
    End,
    /// An answer.
    Answer(Answer),
}

/// A connection that was opened.
pub struct Conversation {
    pub(super) channel: Channel,
    pub(super) input: Input,
    pub(super) protocol: u32,
    pub(super) password_used: bool,
    state: State,
    order: Order,
    block: Block,
    rows: Option<Tuples>,
    shape: CopyShape,
    parameters: Vec<(String, String)>,
    pid: i32,
    key: Vec<u8>,
    notices: Vec<SqlError>,
    notifications: Vec<(i32, String, String)>,
    open: bool,
}

pub(super) fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn lost(message: impl Into<String>) -> SqlError {
    SqlError::new(states::CONNECTION_FAILURE, message)
}

pub(super) fn disagrees(kind: u8) -> SqlError {
    SqlError::new(
        states::PROTOCOL_VIOLATION,
        format!(
            "message contents do not agree with length in message type \"{}\"",
            char::from(kind)
        ),
    )
}

/// Reads an error or a notice.
pub(super) fn read_error(body: &[u8]) -> Option<SqlError> {
    let mut body = Body::new(body);
    let mut e = SqlError::new(states::INTERNAL_ERROR, "");
    loop {
        let field = body.byte().ok()?;
        if field == 0 {
            return Some(e);
        }
        let value = text(body.string().ok()?);
        let number = || value.parse::<u32>().ok();
        match field {
            b'V' => {
                e.severity = match value.as_str() {
                    "FATAL" | "PANIC" => Severity::Fatal,
                    "WARNING" => Severity::Warning,
                    "NOTICE" => Severity::Notice,
                    "INFO" => Severity::Info,
                    "LOG" => Severity::Log,
                    "DEBUG" => Severity::Debug(1),
                    _ => Severity::Error,
                }
            }
            b'C' => e.code = value.as_bytes().try_into().map_or(states::INTERNAL_ERROR, SqlState),
            b'M' => e.message = value,
            b'D' => e.fields.detail = Some(value),
            b'H' => e.fields.hint = Some(value),
            b'P' => e.fields.position = number(),
            b'p' => e.fields.internal_position = number(),
            b'q' => e.fields.internal_query = Some(value),
            b'W' => e.fields.context = value.split('\n').map(str::to_owned).collect(),
            b's' => e.fields.schema = Some(value),
            b't' => e.fields.table = Some(value),
            b'c' => e.fields.column = Some(value),
            b'd' => e.fields.data_type = Some(value),
            b'n' => e.fields.constraint = Some(value),
            // Where in its code the server raised it.
            _ => {}
        }
    }
}

/// An error as the client library writes it, without the last end of line.
pub fn error_text(e: &SqlError) -> String {
    let mut out = format!("{}:  {}", super::super::out::severity(e.severity), e.message);
    let fields = &e.fields;
    if let Some(at) = fields.position.or(fields.internal_position) {
        out.push_str(&format!(" at character {at}"));
    }
    let context = (!fields.context.is_empty()).then(|| fields.context.join("\n"));
    let more = [
        ("DETAIL", &fields.detail),
        ("HINT", &fields.hint),
        ("QUERY", &fields.internal_query),
        ("CONTEXT", &context),
    ];
    for (name, value) in more {
        if let Some(value) = value {
            out.push_str(&format!("\n{name}:  {value}"));
        }
    }
    out
}

pub(super) fn columns(body: &[u8]) -> Option<Vec<RemoteColumn>> {
    let mut body = Body::new(body);
    let count = body.count().ok()?;
    let mut out = Vec::new();
    for _ in 0..count {
        out.push(RemoteColumn {
            name: text(body.string().ok()?),
            table: Oid(body.u32().ok()?),
            number: body.i16().ok()?,
            kind: Oid(body.u32().ok()?),
            len: body.i16().ok()?,
            typmod: body.i32().ok()?,
            binary: body.i16().ok()? == 1,
        });
    }
    body.end().ok()?;
    Some(out)
}

pub(super) fn row(body: &[u8]) -> Option<Vec<Option<Vec<u8>>>> {
    let mut body = Body::new(body);
    let count = body.count().ok()?;
    let mut out = Vec::with_capacity(count.min(body.left()));
    for _ in 0..count {
        let length = body.i32().ok()?;
        out.push(match usize::try_from(length) {
            Ok(length) => Some(body.take(length).ok()?.to_vec()),
            Err(_) => None,
        });
    }
    body.end().ok()?;
    Some(out)
}

fn shape(body: &[u8]) -> Option<CopyShape> {
    let mut body = Body::new(body);
    let binary = body.byte().ok()? == 1;
    let columns = body.formats().ok()?.into_iter().map(|f| f == 1).collect();
    body.end().ok()?;
    Some(CopyShape { binary, columns })
}

pub(super) fn sync(out: &mut Vec<u8>) {
    super::super::out::empty(out, tag::SYNC);
}

pub(super) fn parse(out: &mut Vec<u8>, name: &str, statement: &str, types: &[Oid]) {
    let mut w = Writer::new(out, tag::PARSE);
    w.string(name.as_bytes()).string(statement.as_bytes()).count(types.len());
    for kind in types {
        w.u32(kind.0);
    }
}

fn run(out: &mut Vec<u8>, name: &str, values: &[Option<&[u8]>], binary: bool) {
    let mut w = Writer::new(out, tag::BIND);
    // The portal without a name, and every value as a text.
    w.string(b"").string(name.as_bytes()).count(0).count(values.len());
    for value in values {
        w.value(*value);
    }
    w.count(1).i16(i16::from(binary));
    drop(w);
    Writer::new(out, tag::DESCRIBE).byte(b'P').string(b"");
    Writer::new(out, tag::EXECUTE).string(b"").i32(0);
    sync(out);
}

impl Conversation {
    /// One that has proved who the client is, and waits for the server to be ready.
    pub(super) fn new(channel: Channel, input: Input, protocol: u32, password_used: bool) -> Self {
        Conversation {
            channel,
            input,
            protocol,
            password_used,
            state: State::Busy,
            order: Order::Query,
            block: Block::Idle,
            rows: None,
            shape: CopyShape::default(),
            parameters: Vec::new(),
            pid: 0,
            key: Vec::new(),
            notices: Vec::new(),
            notifications: Vec::new(),
            open: true,
        }
    }

    /// Whether it is not lost, as far as it is known.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Where its transaction is.
    pub fn block(&self) -> Block {
        match (self.open, self.state) {
            (false, _) => Block::Unknown,
            (true, State::Idle) => self.block,
            (true, _) => Block::Active,
        }
    }

    /// The value the server last told of a parameter.
    pub fn parameter(&self, name: &str) -> Option<&str> {
        self.parameters.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }

    /// The version of the server as one number.
    pub fn version(&self) -> i32 {
        let Some(version) = self.parameter("server_version") else { return 0 };
        let end = version.find(|c: char| c != '.' && !c.is_ascii_digit());
        let parts: Vec<i32> = version[..end.unwrap_or(version.len())]
            .split('.')
            .filter_map(|p| p.parse().ok())
            .collect();
        match parts[..] {
            [major, minor, ..] if major >= 10 => major * 10_000 + minor,
            [major] if major >= 10 => major * 10_000,
            [major, minor, revision, ..] => (major * 100 + minor) * 100 + revision,
            [major, minor] => (major * 100 + minor) * 100,
            _ => 0,
        }
    }

    /// The number of the process that serves it.
    pub fn pid(&self) -> i32 {
        self.pid
    }

    /// Whether the server asked for a password and it was given.
    pub fn password_used(&self) -> bool {
        self.password_used
    }

    /// The packet that asks to stop what it does; `None` if the server gave no key.
    pub fn cancel_packet(&self) -> Option<Vec<u8>> {
        const CANCEL: u32 = (1234 << 16) | 5678;
        if self.key.is_empty() {
            return None;
        }
        let length = u32::try_from(12 + self.key.len()).ok()?;
        let mut out = length.to_be_bytes().to_vec();
        out.extend_from_slice(&CANCEL.to_be_bytes());
        out.extend_from_slice(&self.pid.to_be_bytes());
        out.extend_from_slice(&self.key);
        Some(out)
    }

    /// The notices that came since the last time.
    pub fn notices(&mut self) -> Vec<SqlError> {
        std::mem::take(&mut self.notices)
    }

    /// The notifications that came since the last time.
    pub fn notifications(&mut self) -> Vec<(i32, String, String)> {
        std::mem::take(&mut self.notifications)
    }

    /// The bytes to put on the wire.
    pub fn output(&mut self) -> Vec<u8> {
        self.channel.output()
    }

    /// Takes what came from the wire.
    pub fn receive(&mut self, bytes: &[u8]) -> Result<(), String> {
        let plain = self.channel.receive(bytes)?;
        self.input.push(&plain);
        Ok(())
    }

    /// Whether the server said that it sends no more.
    pub fn is_ended(&self) -> bool {
        self.channel.is_ended()
    }

    /// The connection was lost. The order that was going on fails with why.
    pub fn lose(&mut self, why: Option<String>) -> SqlError {
        self.open = false;
        self.state = State::Idle;
        self.rows = None;
        lost(why.unwrap_or_else(|| LOST.to_owned()))
    }

    /// The data of a copy ended because the connection did: the answer says why.
    pub fn cut_copy(&mut self) {
        self.state = State::Busy;
    }

    /// Whether the connection is encrypted.
    pub fn is_encrypted(&self) -> bool {
        self.channel.is_encrypted()
    }

    fn put(&mut self, bytes: &[u8]) -> Result<(), SqlError> {
        self.channel.send(bytes).map_err(|e| self.lose(Some(e)))
    }

    /// Sends an order.
    pub fn send(&mut self, what: Request<'_>) -> Result<(), SqlError> {
        if !self.open {
            return Err(SqlError::new(
                states::CONNECTION_DOES_NOT_EXIST,
                "no connection to the server",
            ));
        }
        if self.state != State::Idle {
            return Err(SqlError::internal("another command is already in progress"));
        }
        let count = match what {
            Request::Params { values, types, .. } => values.len().max(types.len()),
            Request::Prepared { values, .. } => values.len(),
            Request::Prepare { types, .. } => types.len(),
            Request::Query(_) | Request::Describe { .. } => 0,
        };
        if count > PARAMETERS {
            let text = format!("number of parameters must be between 0 and {PARAMETERS}");
            return Err(SqlError::new(states::PROGRAM_LIMIT_EXCEEDED, text));
        }
        let mut out = Vec::new();
        self.order = match what {
            Request::Query(statement) => {
                Writer::new(&mut out, tag::QUERY).string(statement.as_bytes());
                Order::Query
            }
            Request::Params { text, types, values, binary } => {
                parse(&mut out, "", text, types);
                run(&mut out, "", values, binary);
                Order::Extended
            }
            Request::Prepare { name, text, types } => {
                parse(&mut out, name, text, types);
                sync(&mut out);
                Order::Prepare
            }
            Request::Prepared { name, values, binary } => {
                run(&mut out, name, values, binary);
                Order::Extended
            }
            Request::Describe { name } => {
                Writer::new(&mut out, tag::DESCRIBE).byte(b'S').string(name.as_bytes());
                sync(&mut out);
                Order::Describe
            }
        };
        self.state = State::Busy;
        self.put(&out)
    }

    fn setting(&mut self, body: &[u8]) -> Option<()> {
        let mut body = Body::new(body);
        let name = text(body.string().ok()?);
        let value = text(body.string().ok()?);
        self.parameters.retain(|(n, _)| *n != name);
        self.parameters.push((name, value));
        Some(())
    }

    /// The messages that can come at any moment.
    fn aside(&mut self, kind: u8, body: &[u8]) -> Option<()> {
        match kind {
            b'N' => self.notices.push(read_error(body)?),
            b'A' => {
                let mut body = Body::new(body);
                let from = body.i32().ok()?;
                let channel = text(body.string().ok()?);
                let payload = text(body.string().ok()?);
                self.notifications.push((from, channel, payload));
            }
            _ => self.setting(body)?,
        }
        Some(())
    }

    fn backend_key(&mut self, body: &[u8]) -> Result<(), String> {
        const NAME: &str = "received invalid BackendKeyData message";
        let mut body = Body::new(body);
        self.pid = body.i32().unwrap_or(0);
        let key = body.rest();
        let length = key.len();
        if length != 4 && self.protocol == super::super::PROTOCOL_3_0 {
            return Err(format!(
                "{NAME}: cancel key with length {length} not allowed in protocol version 3.0 (must be 4 bytes)"
            ));
        }
        if length < 4 {
            return Err(format!(
                "{NAME}: cancel key with length {length} is too short (minimum 4 bytes)"
            ));
        }
        if length > 256 {
            return Err(format!(
                "{NAME}: cancel key with length {length} is too long (maximum 256 bytes)"
            ));
        }
        self.key = key.to_vec();
        Ok(())
    }

    /// The next answer to the order that is going on.
    pub fn take(&mut self) -> Taken {
        match self.state {
            State::CopyIn => return Taken::Answer(Answer::CopyIn(self.shape.clone())),
            State::CopyOut => return Taken::Answer(Answer::CopyOut(self.shape.clone())),
            State::CopyBoth => return Taken::Answer(Answer::CopyBoth(self.shape.clone())),
            State::Idle => {
                self.idle();
                return Taken::End;
            }
            State::Busy => {}
        }
        loop {
            let (kind, body) = match self.input.take() {
                Err(e) => return Taken::Answer(Answer::Error(self.lose(Some(e)))),
                Ok(None) => return Taken::Wait,
                Ok(Some(message)) => message,
            };
            match self.message(kind, &body) {
                None => {
                    self.rows = None;
                    return Taken::Answer(Answer::Error(disagrees(kind)));
                }
                Some(None) if self.state == State::Idle => return Taken::End,
                Some(None) => {}
                Some(Some(answer)) => return Taken::Answer(answer),
            }
        }
    }

    /// Takes the messages that come while there is no order.
    pub fn idle(&mut self) {
        while self.state == State::Idle && self.open {
            match self.input.take() {
                Err(e) => drop(self.lose(Some(e))),
                Ok(None) => return,
                Ok(Some((b'E', body))) => self.notices.extend(read_error(&body)),
                Ok(Some((kind @ (b'N' | b'A' | b'S'), body))) => {
                    // One that is wrong is only a notice less.
                    let _ = self.aside(kind, &body);
                }
                Ok(Some((kind, _))) => {
                    let text = format!("message type 0x{kind:02x} arrived from server while idle");
                    self.notices.push(SqlError::notice(text));
                }
            }
        }
    }

    /// A message while an order goes on: `None` when it is not as it should be.
    fn message(&mut self, kind: u8, body: &[u8]) -> Option<Option<Answer>> {
        let quiet = matches!(self.order, Order::Prepare);
        Some(match kind {
            b'C' => {
                let tag = text(Body::new(body).string().ok()?);
                Some(match self.rows.take() {
                    Some(rows) => Answer::Tuples(Tuples { tag, ..rows }),
                    None => Answer::Command(tag),
                })
            }
            b'E' => {
                self.rows = None;
                let e = read_error(body)?;
                Some(Answer::Error(e))
            }
            b'Z' => {
                self.block = match body {
                    b"I" => Block::Idle,
                    b"T" => Block::InTransaction,
                    b"E" => Block::InError,
                    _ => return None,
                };
                self.state = State::Idle;
                None
            }
            b'I' => Some(Answer::Empty),
            b'1' => quiet.then(|| Answer::Command(String::new())),
            b'2' | b'3' | b't' | b'd' | b'c' => None,
            b'N' | b'A' | b'S' => {
                self.aside(kind, body)?;
                None
            }
            b'K' => match self.backend_key(body) {
                Ok(()) => None,
                Err(e) => Some(Answer::Error(self.lose(Some(e)))),
            },
            b'T' => {
                let rows = Tuples { columns: columns(body)?, ..Tuples::default() };
                if self.order == Order::Describe {
                    return Some(Some(Answer::Tuples(rows)));
                }
                self.rows = Some(rows);
                None
            }
            b'n' if self.order == Order::Describe => Some(Answer::Command(String::new())),
            b'n' => None,
            b'D' => {
                let Some(rows) = &mut self.rows else {
                    let text = "server sent data (\"D\" message) without prior row description (\"T\" message)";
                    return Some(Some(Answer::Error(SqlError::new(
                        states::PROTOCOL_VIOLATION,
                        text,
                    ))));
                };
                let row = row(body)?;
                if row.len() != rows.columns.len() {
                    let text = "unexpected field count in \"D\" message";
                    return Some(Some(Answer::Error(SqlError::new(
                        states::PROTOCOL_VIOLATION,
                        text,
                    ))));
                }
                rows.rows.push(row);
                None
            }
            b'G' | b'H' | b'W' => {
                self.shape = shape(body)?;
                let shape = self.shape.clone();
                let (state, answer) = match kind {
                    b'G' => (State::CopyIn, Answer::CopyIn(shape)),
                    b'H' => (State::CopyOut, Answer::CopyOut(shape)),
                    _ => (State::CopyBoth, Answer::CopyBoth(shape)),
                };
                self.state = state;
                Some(answer)
            }
            other => {
                let text = format!(
                    "unexpected response from server; first received character was \"{}\"",
                    char::from(other)
                );
                Some(Answer::Error(SqlError::new(states::PROTOCOL_VIOLATION, text)))
            }
        })
    }

    fn sends_copy(&self) -> Result<(), SqlError> {
        if matches!(self.state, State::CopyIn | State::CopyBoth) {
            return Ok(());
        }
        Err(SqlError::internal("no COPY in progress"))
    }

    /// Sends data of a copy.
    pub fn put_copy(&mut self, data: &[u8]) -> Result<(), SqlError> {
        self.sends_copy()?;
        let mut out = Vec::with_capacity(data.len() + HEADER);
        super::super::out::copy_data(&mut out, data);
        self.put(&out)
    }

    /// Ends the data this side sends.
    pub fn end_copy(&mut self, error: Option<&str>) -> Result<(), SqlError> {
        self.sends_copy()?;
        let mut out = Vec::new();
        match error {
            Some(error) => drop(Writer::new(&mut out, tag::COPY_FAIL).string(error.as_bytes())),
            None => super::super::out::copy_done(&mut out),
        }
        if self.order == Order::Extended {
            sync(&mut out);
        }
        self.state = if self.state == State::CopyBoth { State::CopyOut } else { State::Busy };
        self.put(&out)
    }

    /// Whether the other side is sending a copy.
    pub fn gives_copy(&self) -> bool {
        matches!(self.state, State::CopyOut | State::CopyBoth)
    }

    /// The next data of a copy.
    pub fn take_copy(&mut self) -> Result<Copied, SqlError> {
        if !matches!(self.state, State::CopyOut | State::CopyBoth) {
            return Err(SqlError::internal("no COPY in progress"));
        }
        loop {
            let kind = match self.input.peek() {
                Err(e) => return Err(self.lose(Some(e))),
                Ok(None) => return Ok(Copied::Nothing),
                Ok(Some((kind, _))) => kind,
            };
            if !matches!(kind, b'A' | b'N' | b'S' | b'd' | b'c') {
                // Any other one ends the copy, and is of whoever asks how it went.
                self.state = State::Busy;
                return Ok(Copied::Done);
            }
            let Ok(Some((_, body))) = self.input.take() else { return Ok(Copied::Nothing) };
            match kind {
                b'd' => return Ok(Copied::Data(body)),
                b'c' => {
                    self.state =
                        if self.state == State::CopyBoth { State::CopyIn } else { State::Busy };
                    return Ok(Copied::Done);
                }
                _ => self.aside(kind, &body).ok_or_else(|| disagrees(kind))?,
            }
        }
    }

    /// Says goodbye.
    pub fn end(&mut self) {
        if self.open {
            let mut out = Vec::new();
            super::super::out::empty(&mut out, tag::TERMINATE);
            // The other side finds it out by itself if this does not go.
            let _ = self.channel.send(&out);
        }
        self.open = false;
    }
}
