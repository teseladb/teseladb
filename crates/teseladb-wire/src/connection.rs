//! One client connection, without I/O: bytes come in with [`Connection::receive`], whole
//! requests come out of [`Connection::next_request`], and [`Connection::reply`] turns a reply
//! document into the bytes to write (compressed like the request, with a checksum if it had
//! one, as an `OP_REPLY` for the `OP_QUERY` handshake).

use teseladb_bson::{Document, Fragments, RawDoc, Value};
use teseladb_types::Bytes;

use crate::commands::auth::AuthState;
use crate::compressed::{self, Compressor};
use crate::error::CommandError;
use crate::failpoint::Fault;
use crate::msg::{HEADER_LEN, Header, OpMsg, command_limits, flags, opcode, reply_limits};
use crate::query::{AWAIT_CAPABLE, OpQuery, QUERY_FAILURE, encode_reply};
use crate::{MAX_MESSAGE_SIZE, WireError};

/// How a request arrived, which decides how it is answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// `OP_MSG`.
    Msg,
    /// `OP_QUERY` on `<db>.$cmd`: the handshake.
    Query,
    /// `OP_QUERY` on a collection, removed from the reference server.
    LegacyQuery,
}

/// A request read from the connection.
#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    /// Its header (of the original message when it came compressed).
    pub header: Header,
    /// How it arrived.
    pub kind: Kind,
    /// The compressor it came with.
    pub compressor: Option<Compressor>,
    /// `OP_MSG` flag bits (0 for `OP_QUERY`).
    pub flags: u32,
    /// The command's database (`$db`, or the namespace of an `OP_QUERY`); empty if missing.
    pub db: String,
    /// The command: the body with the document sequences as array fields.
    pub command: Document,
    /// The fields of `command` that arrived as document sequences, which the reference server
    /// leaves out of the command it quotes in an `Unauthorized` message (013).
    pub sequences: Vec<String>,
    /// An error to answer instead of running it.
    pub problem: Option<CommandError>,
}

impl Request {
    /// The command's name: the body's first field.
    pub fn name(&self) -> &str {
        self.command.iter().next().map_or("", |(k, _)| k)
    }

    /// The client sends no more and expects no reply (`moreToCome`).
    pub fn more_to_come(&self) -> bool {
        self.flags & flags::MORE_TO_COME != 0
    }

    /// The client accepts a stream of replies (`exhaustAllowed`).
    pub fn exhaust_allowed(&self) -> bool {
        self.flags & flags::EXHAUST_ALLOWED != 0
    }
}

/// What the handshake keeps per connection.
#[derive(Clone, Debug, PartialEq)]
pub struct HelloState {
    /// Compressors the node takes (`--networkMessageCompressors`).
    pub enabled: Vec<Compressor>,
    /// Compressors negotiated in a `hello` (in the client's order).
    pub compressors: Vec<Compressor>,
    /// A `hello` was answered already: client metadata may not come again.
    pub greeted: bool,
    /// `client.application.name` of the first `hello`.
    pub app_name: Option<String>,
    /// The client metadata document of the first `hello`.
    pub metadata: Option<Document>,
}

impl Default for HelloState {
    fn default() -> HelloState {
        HelloState {
            enabled: Compressor::ALL.to_vec(),
            compressors: Vec::new(),
            greeted: false,
            app_name: None,
            metadata: None,
        }
    }
}

/// Where a connection keeps the buffer of each request it reads, which the request's documents
/// share (012 FR-027): the server places it on pages of 2 MiB when the system has them (012
/// FR-032).
pub trait RequestArena: Send + Sync + std::fmt::Debug {
    /// `message` copied into this memory, or `None` when it has no room for it.
    fn hold(&self, message: &[u8]) -> Option<Bytes>;
}

/// A client connection.
#[derive(Debug)]
pub struct Connection {
    id: i32,
    buf: Vec<u8>,
    next_id: i32,
    /// Handshake state.
    pub hello: HelloState,
    /// What the failpoint does to the request held by `blockConnection`, when it runs again.
    pub fault: Option<Fault>,
    /// The client's address (`host:port`), when the server knows it.
    pub peer: Option<String>,
    /// The client holds the action `bypassDefaultMaxTimeMS` on the cluster: set by each
    /// authorization; always on a node that does not authorize, as on a reference server without
    /// `--auth`.
    pub bypass_default_max_time: bool,
    /// Its authentication (013).
    pub auth: AuthState,
    /// The tenant the request being run works in (007 FR-025).
    pub tenant: u32,
    /// Where the buffers of its requests go; the heap without one.
    pub arena: Option<std::sync::Arc<dyn RequestArena>>,
}

/// The commands of a greeting and of an authentication: what a connection says before it
/// works, and all that a connection a driver watches the node with ever says.
const GREETINGS: [&[u8]; 6] =
    [b"hello", b"isMaster", b"ismaster", b"saslStart", b"saslContinue", b"authenticate"];

/// Whether the body of an `OP_MSG` (what follows its header) is a command of [`GREETINGS`].
/// Its flags take four bytes; its first section is the command's document when its kind is 0,
/// and the document's first field names the command.
fn is_greeting(body: &[u8]) -> bool {
    // The kind (1 byte), the document's length (4) and its first field's type (1), then the name.
    let name = body.get(4).filter(|kind| **kind == 0).and_then(|_| body.get(10..));
    let name = name.and_then(|rest| rest.split(|b| *b == 0).next()).unwrap_or_default();
    GREETINGS.contains(&name)
}

/// The longest message a connection takes before it authenticates, with authentication on: a
/// longer one closes it at its header, without an answer (measured on 04-11-2026 on the reference
/// router and a reference replica set member 9.0.4: 16,384 bytes answered, 16,385 closed).
pub const UNAUTHENTICATED_MAX_MESSAGE: usize = 16 * 1024;

impl Connection {
    /// A new connection with `connectionId` `id` and every compressor enabled.
    pub fn new(id: i32) -> Connection {
        Connection::with_compressors(id, &Compressor::ALL)
    }

    /// A new connection that takes only the compressors of `enabled`.
    pub fn with_compressors(id: i32, enabled: &[Compressor]) -> Connection {
        let hello = HelloState { enabled: enabled.to_vec(), ..HelloState::default() };
        Connection {
            id,
            buf: Vec::new(),
            next_id: 1,
            hello,
            fault: None,
            peer: None,
            bypass_default_max_time: true,
            auth: AuthState::default(),
            tenant: 0,
            arena: None,
        }
    }

    /// Its `connectionId`.
    pub fn id(&self) -> i32 {
        self.id
    }

    /// Bytes read from the socket.
    pub fn receive(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    /// Bytes received and not yet consumed by a request.
    pub fn buffered(&self) -> usize {
        self.buf.len()
    }

    /// Whether the next whole message asks for work: any command but those of a greeting and
    /// of an authentication ([`is_greeting`]), which a driver also sends on the connections
    /// it only watches the node with. `false` while no whole message arrived. An `OP_QUERY`,
    /// which only a first greeting uses, is not work; a compressed message, which no
    /// greeting is, and a message with a length no message has are.
    pub fn next_is_work(&self) -> bool {
        let buf = &self.buf;
        if buf.len() < HEADER_LEN {
            return false;
        }
        let len = i32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
        let size =
            usize::try_from(len).ok().filter(|n| (HEADER_LEN..=MAX_MESSAGE_SIZE).contains(n));
        let Some(size) = size else { return true };
        if buf.len() < size {
            return false;
        }
        match i32::from_le_bytes([buf[12], buf[13], buf[14], buf[15]]) {
            opcode::OP_QUERY => false,
            opcode::OP_MSG => !is_greeting(&buf[HEADER_LEN..size]),
            _ => true,
        }
    }

    /// The next whole request, if one arrived. An error means the connection must close.
    pub fn next_request(&mut self) -> Result<Option<Request>, WireError> {
        if self.buf.len() < 4 {
            return Ok(None);
        }
        let len = i32::from_le_bytes([self.buf[0], self.buf[1], self.buf[2], self.buf[3]]);
        let size = usize::try_from(len)
            .ok()
            .filter(|n| (HEADER_LEN..=MAX_MESSAGE_SIZE).contains(n))
            .ok_or(WireError::MessageLength(len))?;
        if size > UNAUTHENTICATED_MAX_MESSAGE && self.auth.required && self.auth.user.is_none() {
            return Err(WireError::UnauthenticatedLength(len));
        }
        if self.buf.len() < size {
            return Ok(None);
        }
        // The request's buffer: every canonical document of the message keeps a view of it, and
        // it goes with the last of them once the reply is written (012 FR-027).
        let whole = self
            .arena
            .as_ref()
            .and_then(|a| a.hold(&self.buf[..size]))
            .unwrap_or_else(|| Bytes::from_owner(self.buf[..size].to_vec()));
        self.buf.drain(..size);
        let header = Header::parse(&whole);
        match header.op_code {
            opcode::OP_MSG => msg_request(&whole, None).map(Some),
            opcode::OP_QUERY => query_request(&whole).map(Some),
            opcode::OP_COMPRESSED => {
                let (inner, c) = compressed::decompress(&whole)?;
                if !self.hello.enabled.contains(&c) {
                    return Err(WireError::UnknownCompressor(c.id()));
                }
                msg_request(&Bytes::from_owner(inner), Some(c)).map(Some)
            }
            op => Err(WireError::UnsupportedOpcode(op)),
        }
    }

    /// The bytes of the reply `doc` to `req` (none for a `moreToCome` request: the caller does
    /// not write them). `more_to_come` streams it (exhaust).
    pub fn reply(&mut self, req: &Request, doc: &Document, more_to_come: bool) -> Vec<u8> {
        self.reply_to(req.header.request_id, req, doc, more_to_come).0
    }

    /// [`Connection::reply`] as pieces for a vectored write: an uncompressed `OP_MSG` reply
    /// takes each document of `doc` that keeps its stored bytes from its own buffer (006 FR-040);
    /// any other reply is one buffer.
    pub fn reply_pieces<'a>(
        &mut self,
        req: &Request,
        doc: &'a Document,
        more_to_come: bool,
    ) -> ReplyPieces<'a> {
        if req.kind != Kind::Msg || req.compressor.is_some() {
            return ReplyPieces::Bytes(self.reply(req, doc, more_to_come));
        }
        let id = self.next_id;
        let mut bits = req.flags & flags::CHECKSUM_PRESENT;
        if more_to_come {
            bits |= flags::MORE_TO_COME;
        }
        match OpMsg::encode_fragments(id, req.header.request_id, bits, doc, reply_limits()) {
            Ok(f) => {
                self.next_id = self.next_id.wrapping_add(1).max(1);
                ReplyPieces::Pieces(f)
            }
            Err(_) => ReplyPieces::Bytes(self.reply(req, doc, more_to_come)),
        }
    }

    /// [`Connection::reply`] answering message `response_to` (the previous reply of an exhaust
    /// stream); the bytes and the reply's request id.
    pub fn reply_to(
        &mut self,
        response_to: i32,
        req: &Request,
        doc: &Document,
        more_to_come: bool,
    ) -> (Vec<u8>, i32) {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        // A reply the server built that does not encode (a name with a zero byte, or past the
        // limits) is answered with the error of that BSON fault.
        let fallback = |e: teseladb_bson::BsonError| {
            let (code, name) = e.code();
            let err = crate::error::Code { code, name };
            let fallback = CommandError::new(err, "reply document is invalid or too large");
            fallback.to_document().to_bytes().unwrap_or_default()
        };
        let body = || doc.to_bytes_with(reply_limits()).unwrap_or_else(fallback);
        let bytes = match req.kind {
            Kind::Msg => {
                let mut bits = req.flags & flags::CHECKSUM_PRESENT;
                if more_to_come {
                    bits |= flags::MORE_TO_COME;
                }
                // The body is written behind the header, in one buffer.
                crate::msg::OpMsg::encode_document(id, response_to, bits, doc, reply_limits())
                    .unwrap_or_else(|e| {
                        crate::msg::OpMsg::encode(id, response_to, bits, &fallback(e))
                    })
            }
            Kind::Query => encode_reply(id, response_to, AWAIT_CAPABLE, &body()),
            Kind::LegacyQuery => encode_reply(id, response_to, QUERY_FAILURE, &body()),
        };
        match req.compressor {
            Some(c) => (compressed::compress(&bytes, c), id),
            None => (bytes, id),
        }
    }
}

/// A reply ready to write: one buffer, or pieces whose stored documents stay in their own
/// buffers (006 FR-040).
#[derive(Debug)]
pub enum ReplyPieces<'a> {
    /// The whole message in one buffer: an `OP_QUERY` reply, a compressed one, or a reply whose
    /// document did not encode and carries its error.
    Bytes(Vec<u8>),
    /// An `OP_MSG` reply in pieces.
    Pieces(Fragments<'a>),
}

impl ReplyPieces<'_> {
    /// The pieces in order, for a vectored write.
    pub fn slices(&self) -> Vec<&[u8]> {
        match self {
            ReplyPieces::Bytes(b) => vec![b.as_slice()],
            ReplyPieces::Pieces(f) => f.slices(),
        }
    }

    /// Bytes in all.
    pub fn len(&self) -> usize {
        match self {
            ReplyPieces::Bytes(b) => b.len(),
            ReplyPieces::Pieces(f) => f.len(),
        }
    }

    /// Whether it has no bytes (never, for a reply).
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The bytes that go from the buffers of stored documents.
    pub fn borrowed(&self) -> usize {
        match self {
            ReplyPieces::Bytes(_) => 0,
            ReplyPieces::Pieces(f) => f.borrowed(),
        }
    }
}

fn msg_request(whole: &Bytes, compressor: Option<Compressor>) -> Result<Request, WireError> {
    let header = Header::parse(whole);
    let m = OpMsg::parse_in(whole)?;
    let mut command = m.body.unwrap_or_default();
    let problem = m.problem;
    let mut sequences = Vec::with_capacity(m.sequences.len());
    for s in m.sequences {
        if command.get(&s.id).is_some() {
            // The reference router 9.0 closes the connection (measured).
            return Err(WireError::Malformed("Duplicate field between body and document sequence"));
        }
        let docs: Vec<Value> = s.docs.into_iter().map(Value::Document).collect();
        sequences.push(s.id.clone());
        command.push(s.id, docs);
    }
    let db = match command.get("$db") {
        Some(Value::String(s)) => s.clone(),
        _ => String::new(),
    };
    Ok(Request {
        header,
        kind: Kind::Msg,
        compressor,
        flags: m.flags,
        db,
        command,
        sequences,
        problem,
    })
}

fn query_request(whole: &[u8]) -> Result<Request, WireError> {
    let header = Header::parse(whole);
    let q = OpQuery::parse(whole)?;
    let raw = RawDoc::from_bytes_with(&q.query, command_limits()).map_err(WireError::Bson)?;
    let (kind, db) = match q.command_db() {
        Some(db) => (Kind::Query, db.to_owned()),
        None => (Kind::LegacyQuery, String::new()),
    };
    let command = Document::from(raw);
    Ok(Request {
        header,
        kind,
        compressor: None,
        flags: 0,
        db,
        command,
        sequences: Vec::new(),
        problem: None,
    })
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod work_tests {
    use super::*;

    fn message(cmd: &Document) -> Vec<u8> {
        OpMsg::encode(1, 0, 0, &cmd.to_bytes().expect("a document"))
    }

    fn with(bytes: &[u8]) -> Connection {
        let mut c = Connection::new(1);
        c.receive(bytes);
        c
    }

    #[test]
    fn a_greeting_or_an_authentication_is_not_work() {
        for name in ["hello", "isMaster", "ismaster", "saslStart", "saslContinue", "authenticate"] {
            let cmd = Document::new().with(name, 1).with("$db", "admin");
            assert!(!with(&message(&cmd)).next_is_work(), "{name}");
        }
    }

    #[test]
    fn any_other_command_is_work() {
        for name in ["ping", "find", "insert", "helloThere", "hell", "endSessions"] {
            let cmd = Document::new().with(name, 1).with("$db", "admin");
            assert!(with(&message(&cmd)).next_is_work(), "{name}");
        }
    }

    #[test]
    fn nothing_is_work_until_a_whole_message_arrived() {
        let ping = message(&Document::new().with("ping", 1).with("$db", "admin"));
        assert!(!Connection::new(1).next_is_work());
        assert!(!with(&ping[..10]).next_is_work(), "part of its header");
        assert!(!with(&ping[..ping.len() - 1]).next_is_work(), "all but its last byte");
        assert!(with(&ping).next_is_work());
        // The first message decides: a greeting with a command behind it is a greeting still.
        let mut both = message(&Document::new().with("hello", 1).with("$db", "admin"));
        both.extend_from_slice(&ping);
        assert!(!with(&both).next_is_work());
    }

    #[test]
    fn an_old_query_greets_and_a_compressed_or_broken_message_works() {
        let header = |op: i32| {
            let mut m = 20i32.to_le_bytes().to_vec();
            m.extend_from_slice(&[0u8; 8]);
            m.extend_from_slice(&op.to_le_bytes());
            m.extend_from_slice(&[0u8; 4]);
            m
        };
        assert!(!with(&header(opcode::OP_QUERY)).next_is_work());
        assert!(with(&header(opcode::OP_COMPRESSED)).next_is_work());
        // A length no message has: the connection reads it and closes, wherever it is.
        let mut broken = header(opcode::OP_MSG);
        broken[..4].copy_from_slice(&3i32.to_le_bytes());
        assert!(with(&broken).next_is_work());
    }
}
