//! What the client receives. A message is written straight into the output, with the text already in the encoding of the
//! client.

use teseladb_rel_core::{Severity, SqlError};

/// A message being written: its length is filled in when it is dropped.
pub struct Writer<'a> {
    out: &'a mut Vec<u8>,
    start: usize,
}

impl<'a> Writer<'a> {
    /// Starts a message of a type.
    pub fn new(out: &'a mut Vec<u8>, tag: u8) -> Writer<'a> {
        out.push(tag);
        let start = out.len();
        out.extend_from_slice(&[0; 4]);
        Writer { out, start }
    }

    /// A byte.
    pub fn byte(&mut self, v: u8) -> &mut Self {
        self.out.push(v);
        self
    }

    /// Two bytes.
    pub fn i16(&mut self, v: i16) -> &mut Self {
        self.out.extend_from_slice(&v.to_be_bytes());
        self
    }

    /// A count of two bytes; no list of the protocol has more.
    pub fn count(&mut self, n: usize) -> &mut Self {
        self.out.extend_from_slice(&u16::try_from(n).unwrap_or(u16::MAX).to_be_bytes());
        self
    }

    /// Four bytes.
    pub fn i32(&mut self, v: i32) -> &mut Self {
        self.out.extend_from_slice(&v.to_be_bytes());
        self
    }

    /// Four bytes without sign.
    pub fn u32(&mut self, v: u32) -> &mut Self {
        self.out.extend_from_slice(&v.to_be_bytes());
        self
    }

    /// Eight bytes.
    pub fn i64(&mut self, v: i64) -> &mut Self {
        self.out.extend_from_slice(&v.to_be_bytes());
        self
    }

    /// Bytes as they are.
    pub fn bytes(&mut self, v: &[u8]) -> &mut Self {
        self.out.extend_from_slice(v);
        self
    }

    /// A text and its zero. It ends at a zero of its own, so that it cannot be read as the field after it.
    pub fn string(&mut self, v: &[u8]) -> &mut Self {
        let end = v.iter().position(|b| *b == 0).unwrap_or(v.len());
        self.out.extend_from_slice(&v[..end]);
        self.out.push(0);
        self
    }

    /// A value with its length, or -1 for a null.
    pub fn value(&mut self, v: Option<&[u8]>) -> &mut Self {
        match v {
            Some(v) => self.i32(i32::try_from(v.len()).unwrap_or(i32::MAX)).bytes(v),
            None => self.i32(-1),
        }
    }
}

impl Drop for Writer<'_> {
    fn drop(&mut self) {
        let length = u32::try_from(self.out.len() - self.start).unwrap_or(u32::MAX);
        self.out[self.start..self.start + 4].copy_from_slice(&length.to_be_bytes());
    }
}

/// A column of the rows that follow.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field<'a> {
    /// Its name.
    pub name: &'a [u8],
    /// The table it comes from, or 0.
    pub table: u32,
    /// Its number there.
    pub column: i16,
    /// Its type.
    pub type_oid: u32,
    /// `typlen`.
    pub type_len: i16,
    /// The modifier of its type.
    pub type_mod: i32,
    /// 0 text, 1 binary.
    pub format: i16,
}

/// The states of a session that the client is told.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(missing_docs)]
pub enum Status {
    Idle = b'I' as isize,
    Transaction = b'T' as isize,
    Failed = b'E' as isize,
}

/// A message without a body.
pub fn empty(out: &mut Vec<u8>, tag: u8) {
    drop(Writer::new(out, tag));
}

/// `ParseComplete`.
pub fn parse_complete(out: &mut Vec<u8>) {
    empty(out, b'1');
}

/// `BindComplete`.
pub fn bind_complete(out: &mut Vec<u8>) {
    empty(out, b'2');
}

/// `CloseComplete`.
pub fn close_complete(out: &mut Vec<u8>) {
    empty(out, b'3');
}

/// `NoData`.
pub fn no_data(out: &mut Vec<u8>) {
    empty(out, b'n');
}

/// `PortalSuspended`.
pub fn portal_suspended(out: &mut Vec<u8>) {
    empty(out, b's');
}

/// `EmptyQueryResponse`.
pub fn empty_query(out: &mut Vec<u8>) {
    empty(out, b'I');
}

/// `CommandComplete` with its tag.
pub fn command_complete(out: &mut Vec<u8>, tag: &str) {
    Writer::new(out, b'C').string(tag.as_bytes());
}

/// `ReadyForQuery`.
pub fn ready(out: &mut Vec<u8>, status: Status) {
    Writer::new(out, b'Z').byte(status as u8);
}

/// `ParameterStatus`.
pub fn parameter_status(out: &mut Vec<u8>, name: &str, value: &[u8]) {
    Writer::new(out, b'S').string(name.as_bytes()).string(value);
}

/// `BackendKeyData`.
pub fn backend_key(out: &mut Vec<u8>, key: &super::cancel::CancelKey) {
    Writer::new(out, b'K').i32(key.backend.0).bytes(&key.secret);
}

/// `NegotiateProtocolVersion`.
pub fn negotiate(out: &mut Vec<u8>, version: u32, options: &[String]) {
    let mut w = Writer::new(out, b'v');
    w.u32(version).i32(options.len() as i32);
    for option in options {
        w.string(option.as_bytes());
    }
}

/// `ParameterDescription`.
pub fn parameter_description(out: &mut Vec<u8>, types: &[u32]) {
    let mut w = Writer::new(out, b't');
    w.count(types.len());
    for t in types {
        w.u32(*t);
    }
}

/// `RowDescription`.
pub fn row_description(out: &mut Vec<u8>, fields: &[Field<'_>]) {
    let mut w = Writer::new(out, b'T');
    w.count(fields.len());
    for f in fields {
        w.string(f.name).u32(f.table).i16(f.column).u32(f.type_oid);
        w.i16(f.type_len).i32(f.type_mod).i16(f.format);
    }
}

/// `CopyInResponse` (`G`), `CopyOutResponse` (`H`) or `CopyBothResponse` (`W`).
pub fn copy_response(out: &mut Vec<u8>, tag: u8, format: i16, columns: usize) {
    let mut w = Writer::new(out, tag);
    w.byte(format as u8).count(columns);
    for _ in 0..columns {
        w.i16(format);
    }
}

/// `CopyData`.
pub fn copy_data(out: &mut Vec<u8>, data: &[u8]) {
    Writer::new(out, b'd').bytes(data);
}

/// `CopyDone`.
pub fn copy_done(out: &mut Vec<u8>) {
    empty(out, b'c');
}

/// `NotificationResponse`.
pub fn notification(out: &mut Vec<u8>, backend: i32, channel: &[u8], payload: &[u8]) {
    Writer::new(out, b'A').i32(backend).string(channel).string(payload);
}

/// `FunctionCallResponse`.
pub fn function_result(out: &mut Vec<u8>, value: Option<&[u8]>) {
    Writer::new(out, b'V').value(value);
}

/// What the server asks to know who the client is.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(missing_docs)]
pub enum AuthRequest {
    Ok,
    CleartextPassword,
    /// The digest of the password with these bytes.
    Md5Password([u8; 4]),
    /// The mechanisms, in the order the server prefers.
    Sasl(Vec<&'static str>),
    SaslContinue(Vec<u8>),
    SaslFinal(Vec<u8>),
}

/// `Authentication…`.
pub fn authentication(out: &mut Vec<u8>, request: &AuthRequest) {
    let mut w = Writer::new(out, b'R');
    match request {
        AuthRequest::Ok => {
            w.i32(0);
        }
        AuthRequest::CleartextPassword => {
            w.i32(3);
        }
        AuthRequest::Md5Password(salt) => {
            w.i32(5).bytes(salt);
        }
        AuthRequest::Sasl(mechanisms) => {
            w.i32(10);
            for m in mechanisms {
                w.string(m.as_bytes());
            }
            w.byte(0);
        }
        AuthRequest::SaslContinue(data) => {
            w.i32(11).bytes(data);
        }
        AuthRequest::SaslFinal(data) => {
            w.i32(12).bytes(data);
        }
    }
}

/// How a severity is written.
pub fn severity(severity: Severity) -> &'static str {
    match severity {
        Severity::Debug(_) => "DEBUG",
        Severity::Log => "LOG",
        Severity::Info => "INFO",
        Severity::Notice => "NOTICE",
        Severity::Warning => "WARNING",
        Severity::Error => "ERROR",
        Severity::Fatal => "FATAL",
    }
}

/// `ErrorResponse` or `NoticeResponse`, by the severity. `encode` gives a text in the encoding of the client.
pub fn error(out: &mut Vec<u8>, e: &SqlError, encode: &dyn Fn(&str) -> Vec<u8>) {
    let mut w = Writer::new(out, if e.severity >= Severity::Error { b'E' } else { b'N' });
    let level = severity(e.severity).as_bytes();
    w.byte(b'S').string(level).byte(b'V').string(level);
    w.byte(b'C').string(e.code.as_str().as_bytes());
    let message = if e.message.is_empty() { "missing error text" } else { &e.message };
    w.byte(b'M').string(&encode(message));
    let f = &e.fields;
    let context = (!f.context.is_empty()).then(|| f.context.join("\n"));
    let text = [(b'D', &f.detail), (b'H', &f.hint), (b'W', &context), (b's', &f.schema)];
    let more = [(b't', &f.table), (b'c', &f.column), (b'd', &f.data_type), (b'n', &f.constraint)];
    for (code, value) in text.into_iter().chain(more) {
        if let Some(value) = value {
            w.byte(code).string(&encode(value));
        }
    }
    let position = f.position.map(|p| p.to_string());
    let internal = f.internal_position.map(|p| p.to_string());
    for (code, value) in [(b'P', &position), (b'p', &internal), (b'q', &f.internal_query)] {
        if let Some(value) = value {
            w.byte(code).string(&encode(value));
        }
    }
    if let Some((file, line)) = f.place.file_and_line() {
        w.byte(b'F').string(file.as_bytes()).byte(b'L').string(line.to_string().as_bytes());
    }
    w.byte(0);
}

#[cfg(test)]
mod tests {
    use super::*;
    use teseladb_rel_core::error::Place;
    use teseladb_rel_core::states;

    fn written(f: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
        let mut out = Vec::new();
        f(&mut out);
        out
    }

    #[test]
    fn a_message_has_its_length() {
        assert_eq!(written(|o| ready(o, Status::Failed)), b"Z\0\0\0\x05E");
        assert_eq!(written(|o| command_complete(o, "SELECT 1")), b"C\0\0\0\x0dSELECT 1\0");
        assert_eq!(written(|o| copy_response(o, b'G', 1, 2)), b"G\0\0\0\x0b\x01\0\x02\0\x01\0\x01");
        assert_eq!(written(|o| notification(o, 7, b"c", b"")), b"A\0\0\0\x0b\0\0\0\x07c\0\0");
        assert_eq!(written(|o| function_result(o, None)), b"V\0\0\0\x08\xff\xff\xff\xff");
        let negotiated = written(|o| negotiate(o, super::super::PROTOCOL_3_2, &["_pq_.a".into()]));
        assert_eq!(negotiated, b"v\0\0\0\x13\0\x03\0\x02\0\0\0\x01_pq_.a\0");
        let sasl = written(|o| authentication(o, &AuthRequest::Sasl(vec!["A", "B"])));
        assert_eq!(sasl, b"R\0\0\0\x0d\0\0\0\x0aA\0B\0\0");
    }

    #[test]
    fn an_error_has_the_fields_it_was_given_in_order() {
        let line = line!() + 1;
        let e = SqlError::new(states::DIVISION_BY_ZERO, "division by zero")
            .hint("h")
            .detail("a\0b")
            .within("inner")
            .within("outer")
            .at("select 1/0", 7);
        let out = written(|o| error(o, &e, &|t| t.as_bytes().to_vec()));
        assert_eq!(out[0], b'E');
        let expected = format!(
            "SERROR\0VERROR\0C22012\0Mdivision by zero\0Da\0Hh\0Winner\nouter\0P8\0Fout.rs\0L{line}\0\0"
        );
        assert_eq!(&out[5..], expected.as_bytes());
        let mut notice = SqlError::notice("x");
        notice.fields.place = Place::Unknown;
        let notice = written(|o| error(o, &notice, &|t| t.as_bytes().to_vec()));
        assert!(notice.starts_with(b"N") && notice.ends_with(b"C00000\0Mx\0\0"));
    }
}
