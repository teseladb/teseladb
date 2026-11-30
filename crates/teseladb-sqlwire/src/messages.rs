//! The messages of the BI protocol, version 3 (025 FR-069, `contracts/bi-wire.md`): what each side sends, read as it
//! is written.
//!
//! A connection starts with an untagged message ([`Initial`]): a request of TLS or of GSS encryption, a cancellation
//! or the start with its parameters. After it every message is a type byte, a length of four bytes that counts
//! itself, and the body. A reader takes the bytes received so far and gives the message and the bytes it used, or
//! `None` while the message is not whole. Its length is checked as soon as the header has arrived, so a message
//! over the limit is refused without waiting for it. Text is UTF-8: the only encoding the node speaks.

/// The version 3.0 of the protocol in the start message.
pub const PROTOCOL_V3: i32 = 3 << 16;
/// The code of a request of TLS.
pub const SSL_REQUEST: i32 = 80_877_103;
/// The code of a request of GSS encryption.
pub const GSSENC_REQUEST: i32 = 80_877_104;
/// The code of a cancellation.
pub const CANCEL_REQUEST: i32 = 80_877_102;
/// The most bytes a message may have before the connection is authenticated, its header included.
pub const UNAUTHENTICATED_MAX_MESSAGE: usize = 10_000;
/// The most bytes a message may have after: those of a message of the drivers' port (48,000,000).
pub const MAX_MESSAGE: usize = 48_000_000;
/// The most items a count of a message holds (16 signed bits): parameters of a statement, columns of a row. The
/// node checks a result against it before writing, since a writer past it has no count to write.
pub const MAX_COUNT: usize = 32_767;

const HEADER: usize = 5;

/// Why bytes are not a message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WireError {
    /// The bytes break the grammar of the message: what is wrong.
    Malformed(&'static str),
    /// A message over its limit.
    TooLarge {
        /// The length the message declares.
        len: usize,
        /// The most it could have.
        limit: usize,
    },
    /// Something the node does not speak: a version of the protocol or an encoding.
    Unsupported(&'static str),
}

impl std::fmt::Display for WireError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WireError::Malformed(what) => write!(f, "invalid message: {what}"),
            WireError::TooLarge { len, limit } => {
                write!(f, "a message of {len} bytes is over the limit of {limit}")
            }
            WireError::Unsupported(what) => write!(f, "unsupported {what}"),
        }
    }
}

impl std::error::Error for WireError {}

/// The first message of a connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Initial {
    /// The client asks for TLS.
    SslRequest,
    /// The client asks for GSS encryption.
    GssEncRequest,
    /// The client asks, on a new connection, to cancel the statement of another.
    Cancel {
        /// The first field of the other connection's key.
        process_id: i32,
        /// The second field.
        secret_key: i32,
    },
    /// The start of a session, with its parameters in the order sent.
    Startup {
        /// `user`, `database`, `options`, `application_name`, `client_encoding` and the rest.
        params: Vec<(String, String)>,
    },
    /// The start of a session that asks for a later minor version of 3 (3.2): the node answers with
    /// `NegotiateProtocolVersion` and speaks 3.0.
    StartupNewer {
        /// The minor version asked for.
        minor: u16,
        /// The parameters, as in [`Initial::Startup`].
        params: Vec<(String, String)>,
    },
}

/// What a `Describe` or a `Close` names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// A prepared statement (`S`).
    Statement,
    /// A portal (`P`).
    Portal,
}

impl Target {
    fn byte(self) -> u8 {
        match self {
            Target::Statement => b'S',
            Target::Portal => b'P',
        }
    }

    fn from_byte(byte: u8) -> Result<Target, WireError> {
        match byte {
            b'S' => Ok(Target::Statement),
            b'P' => Ok(Target::Portal),
            _ => Err(WireError::Malformed("target of Describe or Close")),
        }
    }
}

/// A message the client sends after the start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Frontend {
    /// A simple query: one or more statements.
    Query(String),
    /// Prepares a statement.
    Parse {
        /// The statement's name; empty for the unnamed one.
        name: String,
        /// Its text.
        query: String,
        /// The type of each parameter the client fixes; 0 leaves it to the node.
        param_types: Vec<u32>,
    },
    /// Binds a statement's parameters into a portal.
    Bind {
        /// The portal's name.
        portal: String,
        /// The statement's name.
        statement: String,
        /// The format of the parameters: none (all text), one for all, or one each; 0 text, 1 binary.
        param_formats: Vec<i16>,
        /// Each parameter's value; `None` is NULL.
        params: Vec<Option<Vec<u8>>>,
        /// The format of the result's columns, by the same rule.
        result_formats: Vec<i16>,
    },
    /// Asks for the description of a statement or a portal.
    Describe {
        /// Which of the two.
        target: Target,
        /// Its name.
        name: String,
    },
    /// Runs a portal.
    Execute {
        /// The portal's name.
        portal: String,
        /// The most rows to send before suspending it; 0 is no limit.
        max_rows: i32,
    },
    /// Closes a statement or a portal.
    Close {
        /// Which of the two.
        target: Target,
        /// Its name.
        name: String,
    },
    /// Ends an extended query.
    Sync,
    /// Asks for what is pending to be sent.
    Flush,
    /// Ends the connection.
    Terminate,
    /// A password or a SASL message (`p`), read by the authentication by its state.
    Password(Vec<u8>),
    /// Data of a copy.
    CopyData(Vec<u8>),
    /// The end of a copy.
    CopyDone,
    /// A copy the client abandons, with why.
    CopyFail(String),
    /// A call of a function by its identifier, which the node refuses.
    FunctionCall(Vec<u8>),
}

/// The state of the session that `ReadyForQuery` announces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TxStatus {
    /// Outside a transaction (`I`).
    Idle,
    /// In a transaction block (`T`).
    InTransaction,
    /// In a failed transaction block (`E`).
    Failed,
}

impl TxStatus {
    fn byte(self) -> u8 {
        match self {
            TxStatus::Idle => b'I',
            TxStatus::InTransaction => b'T',
            TxStatus::Failed => b'E',
        }
    }
}

/// A column of a `RowDescription`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldDescription {
    /// The column's name.
    pub name: String,
    /// The table it comes from, or 0.
    pub table_oid: u32,
    /// Its number in that table, or 0.
    pub column: i16,
    /// The type's identifier.
    pub type_oid: u32,
    /// The type's size, negative when it varies.
    pub type_size: i16,
    /// The type's modifier, -1 for none.
    pub type_modifier: i32,
    /// 0 text, 1 binary.
    pub format: i16,
}

/// A message the node sends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Backend {
    /// The authentication succeeded.
    AuthenticationOk,
    /// The SASL mechanisms the node offers, in its order.
    AuthenticationSasl(Vec<String>),
    /// A step of the SASL exchange.
    AuthenticationSaslContinue(Vec<u8>),
    /// The last data of the SASL exchange.
    AuthenticationSaslFinal(Vec<u8>),
    /// The key a cancellation of this connection must give.
    BackendKeyData {
        /// Its first field.
        process_id: i32,
        /// Its second field.
        secret_key: i32,
    },
    /// `Bind` done.
    BindComplete,
    /// `Close` done.
    CloseComplete,
    /// A statement done, with its tag (`SELECT 3`).
    CommandComplete(String),
    /// A row: each column's bytes, `None` for NULL.
    DataRow(Vec<Option<Vec<u8>>>),
    /// The query was empty.
    EmptyQueryResponse,
    /// An error: its fields by their code (`S` severity, `C` SQLSTATE, `M` message, `P` position...).
    ErrorResponse(Vec<(u8, String)>),
    /// A notice, with the fields of an error.
    NoticeResponse(Vec<(u8, String)>),
    /// The statement or portal described gives no rows.
    NoData,
    /// The newest minor version of 3 the node speaks, and the options of the start (`_pq_.*`) it does not know.
    NegotiateProtocolVersion {
        /// The minor version.
        newest_minor: i32,
        /// The options it leaves out.
        unrecognized: Vec<String>,
    },
    /// The types of a statement's parameters.
    ParameterDescription(Vec<u32>),
    /// The value of a parameter of the session the client follows.
    ParameterStatus {
        /// Its name.
        name: String,
        /// Its value.
        value: String,
    },
    /// `Parse` done.
    ParseComplete,
    /// The portal stopped at its rows and can go on.
    PortalSuspended,
    /// The node waits for the next query.
    ReadyForQuery(TxStatus),
    /// The columns of the rows that follow.
    RowDescription(Vec<FieldDescription>),
}

/// Starts a message of type `tag` and gives where its length goes.
fn begin(out: &mut Vec<u8>, tag: u8) -> usize {
    out.push(tag);
    let at = out.len();
    out.extend_from_slice(&[0; 4]);
    at
}

/// Writes the length of the message that started at `at`.
fn end(out: &mut [u8], at: usize) {
    let len = i32::try_from(out.len() - at).expect("a message the node writes fits its length");
    out[at..at + 4].copy_from_slice(&len.to_be_bytes());
}

/// Writes `s` as a string of the protocol, which ends at its NUL: a NUL inside `s` would end it early and leave the
/// rest to be read as the message's next field, so `s` is written up to its first NUL and the message stays whole.
/// The node never means to send one (its variables refuse a value with a NUL, 025 FR-077).
fn put_str(out: &mut Vec<u8>, s: &str) {
    let text = s.as_bytes();
    let end = text.iter().position(|&b| b == 0).unwrap_or(text.len());
    out.extend_from_slice(&text[..end]);
    out.push(0);
}

fn put_i16(out: &mut Vec<u8>, v: i16) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn put_i32(out: &mut Vec<u8>, v: i32) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn put_count(out: &mut Vec<u8>, n: usize) {
    put_i16(out, i16::try_from(n).expect("a count the node writes fits 16 bits"));
}

fn put_value(out: &mut Vec<u8>, value: Option<&[u8]>) {
    match value {
        None => put_i32(out, -1),
        Some(bytes) => {
            put_i32(out, i32::try_from(bytes.len()).expect("a value fits its length"));
            out.extend_from_slice(bytes);
        }
    }
}

fn put_fields(out: &mut Vec<u8>, fields: &[(u8, String)]) {
    for (code, value) in fields {
        out.push(*code);
        put_str(out, value);
    }
    out.push(0);
}

/// Writes a row straight into the output, without building its message first: the path of every row of a result.
pub fn write_data_row<'a>(
    out: &mut Vec<u8>,
    values: impl ExactSizeIterator<Item = Option<&'a [u8]>>,
) {
    let at = begin(out, b'D');
    put_count(out, values.len());
    for value in values {
        put_value(out, value);
    }
    end(out, at);
}

/// The body of a start message: its version and its parameters.
fn start_body(out: &mut Vec<u8>, version: i32, params: &[(String, String)]) {
    put_i32(out, version);
    for (name, value) in params {
        put_str(out, name);
        put_str(out, value);
    }
    out.push(0);
}

impl Initial {
    /// Writes the message as the client sends it.
    pub fn write(&self, out: &mut Vec<u8>) {
        let at = out.len();
        out.extend_from_slice(&[0; 4]);
        match self {
            Initial::SslRequest => put_i32(out, SSL_REQUEST),
            Initial::GssEncRequest => put_i32(out, GSSENC_REQUEST),
            Initial::Cancel { process_id, secret_key } => {
                put_i32(out, CANCEL_REQUEST);
                put_i32(out, *process_id);
                put_i32(out, *secret_key);
            }
            Initial::Startup { params } => start_body(out, PROTOCOL_V3, params),
            Initial::StartupNewer { minor, params } => {
                start_body(out, PROTOCOL_V3 | i32::from(*minor), params);
            }
        }
        end(out, at);
    }
}

impl Frontend {
    /// Writes the message as the client sends it.
    pub fn write(&self, out: &mut Vec<u8>) {
        match self {
            Frontend::Query(text) => {
                let at = begin(out, b'Q');
                put_str(out, text);
                end(out, at);
            }
            Frontend::Parse { name, query, param_types } => {
                let at = begin(out, b'P');
                put_str(out, name);
                put_str(out, query);
                put_count(out, param_types.len());
                for t in param_types {
                    out.extend_from_slice(&t.to_be_bytes());
                }
                end(out, at);
            }
            Frontend::Bind { portal, statement, param_formats, params, result_formats } => {
                let at = begin(out, b'B');
                put_str(out, portal);
                put_str(out, statement);
                put_count(out, param_formats.len());
                for f in param_formats {
                    put_i16(out, *f);
                }
                put_count(out, params.len());
                for p in params {
                    put_value(out, p.as_deref());
                }
                put_count(out, result_formats.len());
                for f in result_formats {
                    put_i16(out, *f);
                }
                end(out, at);
            }
            Frontend::Describe { target, name } | Frontend::Close { target, name } => {
                let tag = if matches!(self, Frontend::Describe { .. }) { b'D' } else { b'C' };
                let at = begin(out, tag);
                out.push(target.byte());
                put_str(out, name);
                end(out, at);
            }
            Frontend::Execute { portal, max_rows } => {
                let at = begin(out, b'E');
                put_str(out, portal);
                put_i32(out, *max_rows);
                end(out, at);
            }
            Frontend::Sync => end_empty(out, b'S'),
            Frontend::Flush => end_empty(out, b'H'),
            Frontend::Terminate => end_empty(out, b'X'),
            Frontend::CopyDone => end_empty(out, b'c'),
            Frontend::Password(bytes) => raw(out, b'p', bytes),
            Frontend::CopyData(bytes) => raw(out, b'd', bytes),
            Frontend::FunctionCall(bytes) => raw(out, b'F', bytes),
            Frontend::CopyFail(why) => {
                let at = begin(out, b'f');
                put_str(out, why);
                end(out, at);
            }
        }
    }
}

fn end_empty(out: &mut Vec<u8>, tag: u8) {
    let at = begin(out, tag);
    end(out, at);
}

fn raw(out: &mut Vec<u8>, tag: u8, bytes: &[u8]) {
    let at = begin(out, tag);
    out.extend_from_slice(bytes);
    end(out, at);
}

impl Backend {
    /// Writes the message as the node sends it.
    pub fn write(&self, out: &mut Vec<u8>) {
        match self {
            Backend::AuthenticationOk => auth(out, 0, |_| {}),
            Backend::AuthenticationSasl(mechanisms) => auth(out, 10, |out| {
                for m in mechanisms {
                    put_str(out, m);
                }
                out.push(0);
            }),
            Backend::AuthenticationSaslContinue(data) => {
                auth(out, 11, |out| out.extend_from_slice(data))
            }
            Backend::AuthenticationSaslFinal(data) => {
                auth(out, 12, |out| out.extend_from_slice(data))
            }
            Backend::BackendKeyData { process_id, secret_key } => {
                let at = begin(out, b'K');
                put_i32(out, *process_id);
                put_i32(out, *secret_key);
                end(out, at);
            }
            Backend::BindComplete => end_empty(out, b'2'),
            Backend::CloseComplete => end_empty(out, b'3'),
            Backend::CommandComplete(tag) => {
                let at = begin(out, b'C');
                put_str(out, tag);
                end(out, at);
            }
            Backend::DataRow(values) => write_data_row(out, values.iter().map(|v| v.as_deref())),
            Backend::EmptyQueryResponse => end_empty(out, b'I'),
            Backend::ErrorResponse(fields) | Backend::NoticeResponse(fields) => {
                let tag = if matches!(self, Backend::ErrorResponse(_)) { b'E' } else { b'N' };
                let at = begin(out, tag);
                put_fields(out, fields);
                end(out, at);
            }
            Backend::NoData => end_empty(out, b'n'),
            Backend::NegotiateProtocolVersion { newest_minor, unrecognized } => {
                let at = begin(out, b'v');
                put_i32(out, *newest_minor);
                put_i32(out, i32::try_from(unrecognized.len()).unwrap_or(i32::MAX));
                for option in unrecognized {
                    put_str(out, option);
                }
                end(out, at);
            }
            Backend::ParameterDescription(types) => {
                let at = begin(out, b't');
                put_count(out, types.len());
                for t in types {
                    out.extend_from_slice(&t.to_be_bytes());
                }
                end(out, at);
            }
            Backend::ParameterStatus { name, value } => {
                let at = begin(out, b'S');
                put_str(out, name);
                put_str(out, value);
                end(out, at);
            }
            Backend::ParseComplete => end_empty(out, b'1'),
            Backend::PortalSuspended => end_empty(out, b's'),
            Backend::ReadyForQuery(status) => {
                let at = begin(out, b'Z');
                out.push(status.byte());
                end(out, at);
            }
            Backend::RowDescription(fields) => {
                let at = begin(out, b'T');
                put_count(out, fields.len());
                for f in fields {
                    put_str(out, &f.name);
                    out.extend_from_slice(&f.table_oid.to_be_bytes());
                    put_i16(out, f.column);
                    out.extend_from_slice(&f.type_oid.to_be_bytes());
                    put_i16(out, f.type_size);
                    put_i32(out, f.type_modifier);
                    put_i16(out, f.format);
                }
                end(out, at);
            }
        }
    }
}

fn auth(out: &mut Vec<u8>, code: i32, body: impl FnOnce(&mut Vec<u8>)) {
    let at = begin(out, b'R');
    put_i32(out, code);
    body(out);
    end(out, at);
}

/// A reader over the body of one message.
struct Body<'a> {
    bytes: &'a [u8],
}

impl<'a> Body<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], WireError> {
        if self.bytes.len() < n {
            return Err(WireError::Malformed("the message ends early"));
        }
        let (head, rest) = self.bytes.split_at(n);
        self.bytes = rest;
        Ok(head)
    }

    fn u8(&mut self) -> Result<u8, WireError> {
        Ok(self.take(1)?[0])
    }

    fn i16(&mut self) -> Result<i16, WireError> {
        let b = self.take(2)?;
        Ok(i16::from_be_bytes([b[0], b[1]]))
    }

    fn i32(&mut self) -> Result<i32, WireError> {
        let b = self.take(4)?;
        Ok(i32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn u32(&mut self) -> Result<u32, WireError> {
        let b = self.take(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn count(&mut self) -> Result<usize, WireError> {
        usize::try_from(self.i16()?).map_err(|_| WireError::Malformed("negative count"))
    }

    fn str(&mut self) -> Result<String, WireError> {
        let nul = self
            .bytes
            .iter()
            .position(|&b| b == 0)
            .ok_or(WireError::Malformed("text without its end"))?;
        let text = self.take(nul)?;
        self.take(1)?;
        std::str::from_utf8(text)
            .map(str::to_owned)
            .map_err(|_| WireError::Malformed("text is not UTF-8"))
    }

    fn value(&mut self) -> Result<Option<Vec<u8>>, WireError> {
        match self.i32()? {
            -1 => Ok(None),
            n => {
                let n = usize::try_from(n)
                    .map_err(|_| WireError::Malformed("negative length of a value"))?;
                Ok(Some(self.take(n)?.to_vec()))
            }
        }
    }

    fn rest(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.bytes).to_vec()
    }

    fn done(&self) -> Result<(), WireError> {
        if self.bytes.is_empty() {
            Ok(())
        } else {
            Err(WireError::Malformed("bytes after the message"))
        }
    }

    fn fields(&mut self) -> Result<Vec<(u8, String)>, WireError> {
        let mut out = Vec::new();
        loop {
            match self.u8()? {
                0 => return Ok(out),
                code => out.push((code, self.str()?)),
            }
        }
    }

    /// `count` items, refusing a count the bytes left cannot hold at `min` bytes each before allocating for it.
    fn items<T>(
        &mut self,
        min: usize,
        mut item: impl FnMut(&mut Self) -> Result<T, WireError>,
    ) -> Result<Vec<T>, WireError> {
        let n = self.count()?;
        if n.saturating_mul(min) > self.bytes.len() {
            return Err(WireError::Malformed("more items than bytes"));
        }
        (0..n).map(|_| item(self)).collect()
    }
}

/// The type, the body and the length of the tagged message at the start of `bytes`, if it has arrived whole.
fn frame(bytes: &[u8], limit: usize) -> Result<Option<(u8, &[u8], usize)>, WireError> {
    if bytes.len() < HEADER {
        return Ok(None);
    }
    let declared = i32::from_be_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]);
    let len =
        usize::try_from(declared).ok().filter(|&n| n >= 4).ok_or(WireError::Malformed("length"))?;
    if len + 1 > limit {
        return Err(WireError::TooLarge { len: len + 1, limit });
    }
    if bytes.len() < len + 1 {
        return Ok(None);
    }
    Ok(Some((bytes[0], &bytes[HEADER..len + 1], len + 1)))
}

/// The first message of a connection, if it has arrived whole: [`UNAUTHENTICATED_MAX_MESSAGE`] bytes at most.
pub fn read_initial(bytes: &[u8]) -> Result<Option<(Initial, usize)>, WireError> {
    if bytes.len() < 4 {
        return Ok(None);
    }
    let declared = i32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    let len =
        usize::try_from(declared).ok().filter(|&n| n >= 8).ok_or(WireError::Malformed("length"))?;
    if len > UNAUTHENTICATED_MAX_MESSAGE {
        return Err(WireError::TooLarge { len, limit: UNAUTHENTICATED_MAX_MESSAGE });
    }
    if bytes.len() < len {
        return Ok(None);
    }
    let mut body = Body { bytes: &bytes[4..len] };
    let message = match body.i32()? {
        SSL_REQUEST => Initial::SslRequest,
        GSSENC_REQUEST => Initial::GssEncRequest,
        CANCEL_REQUEST => Initial::Cancel { process_id: body.i32()?, secret_key: body.i32()? },
        // A later minor version of 3 (3.2, which the clients of the protocol's version 18 may ask for): the node
        // answers it with the newest it speaks, 3.0, and goes on.
        version if version >> 16 == 3 => {
            let mut params = Vec::new();
            loop {
                if body.bytes.first() == Some(&0) {
                    body.take(1)?;
                    break;
                }
                let name = body.str()?;
                let value = body.str()?;
                if name == "client_encoding" && !is_utf8_name(&value) {
                    return Err(WireError::Unsupported("client_encoding"));
                }
                params.push((name, value));
            }
            match u16::try_from(version & 0xFFFF).unwrap_or(u16::MAX) {
                0 => Initial::Startup { params },
                minor => Initial::StartupNewer { minor, params },
            }
        }
        _ => return Err(WireError::Unsupported("protocol version")),
    };
    body.done()?;
    Ok(Some((message, len)))
}

/// Whether an encoding's name is UTF-8 by any of the spellings clients send.
fn is_utf8_name(name: &str) -> bool {
    let plain: String = name.chars().filter(|c| *c != '-' && *c != '_').collect();
    plain.eq_ignore_ascii_case("utf8") || plain.eq_ignore_ascii_case("unicode")
}

/// A message of the client, if it has arrived whole, of `limit` bytes at most.
pub fn read_frontend(bytes: &[u8], limit: usize) -> Result<Option<(Frontend, usize)>, WireError> {
    let Some((tag, body, used)) = frame(bytes, limit)? else {
        return Ok(None);
    };
    let mut b = Body { bytes: body };
    let message = match tag {
        b'Q' => Frontend::Query(b.str()?),
        b'P' => {
            Frontend::Parse { name: b.str()?, query: b.str()?, param_types: b.items(4, Body::u32)? }
        }
        b'B' => Frontend::Bind {
            portal: b.str()?,
            statement: b.str()?,
            param_formats: b.items(2, Body::i16)?,
            params: b.items(4, Body::value)?,
            result_formats: b.items(2, Body::i16)?,
        },
        b'D' => Frontend::Describe { target: Target::from_byte(b.u8()?)?, name: b.str()? },
        b'C' => Frontend::Close { target: Target::from_byte(b.u8()?)?, name: b.str()? },
        b'E' => Frontend::Execute { portal: b.str()?, max_rows: b.i32()? },
        b'S' => Frontend::Sync,
        b'H' => Frontend::Flush,
        b'X' => Frontend::Terminate,
        b'c' => Frontend::CopyDone,
        b'p' => Frontend::Password(b.rest()),
        b'd' => Frontend::CopyData(b.rest()),
        b'F' => Frontend::FunctionCall(b.rest()),
        b'f' => Frontend::CopyFail(b.str()?),
        _ => return Err(WireError::Malformed("message type")),
    };
    b.done()?;
    Ok(Some((message, used)))
}

/// A message of the node, if it has arrived whole: what a client and the tests read.
pub fn read_backend(bytes: &[u8]) -> Result<Option<(Backend, usize)>, WireError> {
    let Some((tag, body, used)) = frame(bytes, MAX_MESSAGE)? else {
        return Ok(None);
    };
    let mut b = Body { bytes: body };
    let message = match tag {
        b'R' => match b.i32()? {
            0 => Backend::AuthenticationOk,
            10 => {
                let mut mechanisms = Vec::new();
                while b.bytes.first().is_some_and(|&c| c != 0) {
                    mechanisms.push(b.str()?);
                }
                b.take(1)?;
                Backend::AuthenticationSasl(mechanisms)
            }
            11 => Backend::AuthenticationSaslContinue(b.rest()),
            12 => Backend::AuthenticationSaslFinal(b.rest()),
            _ => return Err(WireError::Unsupported("authentication request")),
        },
        b'K' => Backend::BackendKeyData { process_id: b.i32()?, secret_key: b.i32()? },
        b'2' => Backend::BindComplete,
        b'3' => Backend::CloseComplete,
        b'C' => Backend::CommandComplete(b.str()?),
        b'D' => Backend::DataRow(b.items(4, Body::value)?),
        b'I' => Backend::EmptyQueryResponse,
        b'E' => Backend::ErrorResponse(b.fields()?),
        b'N' => Backend::NoticeResponse(b.fields()?),
        b'n' => Backend::NoData,
        b'v' => {
            let newest_minor = b.i32()?;
            let count =
                usize::try_from(b.i32()?).map_err(|_| WireError::Malformed("negative count"))?;
            if count > b.bytes.len() {
                return Err(WireError::Malformed("more items than bytes"));
            }
            let unrecognized = (0..count).map(|_| b.str()).collect::<Result<_, _>>()?;
            Backend::NegotiateProtocolVersion { newest_minor, unrecognized }
        }
        b't' => Backend::ParameterDescription(b.items(4, Body::u32)?),
        b'S' => Backend::ParameterStatus { name: b.str()?, value: b.str()? },
        b'1' => Backend::ParseComplete,
        b's' => Backend::PortalSuspended,
        b'Z' => Backend::ReadyForQuery(match b.u8()? {
            b'I' => TxStatus::Idle,
            b'T' => TxStatus::InTransaction,
            b'E' => TxStatus::Failed,
            _ => return Err(WireError::Malformed("transaction status")),
        }),
        b'T' => Backend::RowDescription(b.items(19, |b| {
            Ok(FieldDescription {
                name: b.str()?,
                table_oid: b.u32()?,
                column: b.i16()?,
                type_oid: b.u32()?,
                type_size: b.i16()?,
                type_modifier: b.i32()?,
                format: b.i16()?,
            })
        })?),
        _ => return Err(WireError::Malformed("message type")),
    };
    b.done()?;
    Ok(Some((message, used)))
}
