//! The messages of the BI protocol written: the header with its length, the fields of each message, and each side's
//! messages as bytes.

use super::*;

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
