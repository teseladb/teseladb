//! gRPC over the HTTP/2 of this crate (025 FR-076), the transport of Flight SQL: the call a request names, its
//! messages with their five-byte prefix, its time limit, the limit of the size of an incoming message, and the
//! status that ends an answer in its trailers. The service runs in the consumer; this module holds no I/O.
//!
//! A call is a `POST` of `application/grpc` to `/<service>/<method>`, with `te: trailers`. Each message is a byte that
//! says whether it is compressed, its length in four bytes and its bytes; the node takes no compression. An answer
//! is the status 200 with `content-type`, the messages as DATA, and the trailers `grpc-status` and `grpc-message`; an
//! answer without messages may carry them in its only header block.

use crate::http1::Request;

/// The media type of a call.
pub const CONTENT_TYPE: &str = "application/grpc";
/// The bytes of a message's prefix.
pub const PREFIX: usize = 5;
/// The default limit of an incoming message: 4 MiB, as gRPC's own default.
pub const DEFAULT_MAX_INCOMING: usize = 4 * 1024 * 1024;

/// The status codes of gRPC.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Code {
    /// Done.
    Ok = 0,
    /// Cancelled by the client.
    Cancelled = 1,
    /// An error of no other kind.
    Unknown = 2,
    /// A request that is not valid whatever the state.
    InvalidArgument = 3,
    /// The time limit passed.
    DeadlineExceeded = 4,
    /// What the request names does not exist.
    NotFound = 5,
    /// It exists already.
    AlreadyExists = 6,
    /// The caller may not do it.
    PermissionDenied = 7,
    /// A limit was reached: a message too large, a quota.
    ResourceExhausted = 8,
    /// The state does not allow it.
    FailedPrecondition = 9,
    /// Stopped by a conflict.
    Aborted = 10,
    /// Outside a valid range.
    OutOfRange = 11,
    /// The method is not implemented, or what it asks is not supported.
    Unimplemented = 12,
    /// An error of the service.
    Internal = 13,
    /// The service cannot answer now.
    Unavailable = 14,
    /// Data lost.
    DataLoss = 15,
    /// The caller did not authenticate.
    Unauthenticated = 16,
}

/// How a call ends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    /// Its code.
    pub code: Code,
    /// What happened, for a person.
    pub message: String,
}

impl Status {
    /// A status of `code` with `message`.
    pub fn new(code: Code, message: impl Into<String>) -> Status {
        Status { code, message: message.into() }
    }

    /// The status of a call that ended well.
    #[must_use]
    pub fn ok() -> Status {
        Status::new(Code::Ok, "")
    }

    /// The trailers that carry it: `grpc-status` and, when there is a message, `grpc-message` percent-encoded.
    #[must_use]
    pub fn trailers(&self) -> Vec<(String, String)> {
        let mut out = vec![("grpc-status".to_owned(), (self.code as i32).to_string())];
        if !self.message.is_empty() {
            out.push(("grpc-message".to_owned(), percent_encode(&self.message)));
        }
        out
    }

    /// The fields of an answer that is only a status, with no messages: status 200, the media type and the
    /// trailers in the same block.
    #[must_use]
    pub fn trailers_only(&self) -> Vec<(String, String)> {
        let mut out = response_headers();
        out.extend(self.trailers());
        out
    }
}

/// The fields of an answer before its messages.
#[must_use]
pub fn response_headers() -> Vec<(String, String)> {
    vec![("content-type".to_owned(), CONTENT_TYPE.to_owned())]
}

/// `grpc-message` as gRPC writes it: printable ASCII but `%` as itself, everything else as `%XX` of its UTF-8.
#[must_use]
pub fn percent_encode(text: &str) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(text.len());
    for b in text.bytes() {
        if (0x20..=0x7e).contains(&b) && b != b'%' {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

/// A call of a method.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Call {
    /// The service, as `arrow.flight.protocol.FlightService`.
    pub service: String,
    /// The method, as `DoGet`.
    pub method: String,
    /// The time the call has, in milliseconds, when the client gave one.
    pub timeout_ms: Option<u64>,
    /// Its messages, without their prefix.
    pub messages: Vec<Vec<u8>>,
}

/// The time limit of `grpc-timeout`: at most eight digits and a unit (`H`, `M`, `S`, `m`, `u`, `n`), in
/// milliseconds rounded up so that a short limit is not taken as none.
#[must_use]
pub fn timeout_ms(value: &str) -> Option<u64> {
    let (digits, unit) = value.split_at(value.len().checked_sub(1)?);
    if digits.is_empty() || digits.len() > 8 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: u64 = digits.parse().ok()?;
    Some(match unit {
        "H" => n * 3_600_000,
        "M" => n * 60_000,
        "S" => n * 1000,
        "m" => n,
        "u" => n.div_ceil(1000),
        "n" => n.div_ceil(1_000_000),
        _ => return None,
    })
}

/// Writes a message with its prefix, uncompressed.
pub fn write_message(payload: &[u8], out: &mut Vec<u8>) {
    out.push(0);
    out.extend_from_slice(&u32::try_from(payload.len()).unwrap_or(u32::MAX).to_be_bytes());
    out.extend_from_slice(payload);
}

/// The messages of a body, each of `max_incoming` bytes at most.
///
/// # Errors
///
/// `RESOURCE_EXHAUSTED` for a message over the limit, read from its prefix; `UNIMPLEMENTED` for a compressed one;
/// `INTERNAL` for a message cut short or a flag that is neither 0 nor 1.
pub fn read_messages(mut body: &[u8], max_incoming: usize) -> Result<Vec<Vec<u8>>, Status> {
    let mut out = Vec::new();
    while !body.is_empty() {
        if body.len() < PREFIX {
            return Err(Status::new(Code::Internal, "a message cut in its prefix"));
        }
        let compressed = body[0];
        let len = u32::from_be_bytes([body[1], body[2], body[3], body[4]]) as usize;
        if len > max_incoming {
            return Err(Status::new(
                Code::ResourceExhausted,
                format!("a message of {len} bytes is over the limit of {max_incoming}"),
            ));
        }
        match compressed {
            0 => {}
            1 => {
                return Err(Status::new(
                    Code::Unimplemented,
                    "compressed messages are not supported",
                ));
            }
            _ => return Err(Status::new(Code::Internal, "an invalid compression flag")),
        }
        let rest = &body[PREFIX..];
        if rest.len() < len {
            return Err(Status::new(Code::Internal, "a message cut in its bytes"));
        }
        out.push(rest[..len].to_vec());
        body = &rest[len..];
    }
    Ok(out)
}

/// The first field of a request named `name`, ignoring case.
fn field<'a>(request: &'a Request, name: &str) -> Option<&'a str> {
    request.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
}

/// The call a request makes, or the status that refuses it.
///
/// # Errors
///
/// The status of a request that is not a call: not a `POST` or without a method (`UNIMPLEMENTED`), of another
/// media type (`UNKNOWN`), of an encoding the node does not take (`UNIMPLEMENTED`), with an invalid `grpc-timeout`
/// (`INVALID_ARGUMENT`), or whose messages [`read_messages`] refuses.
pub fn call_of(request: &Request, max_incoming: usize) -> Result<Call, Status> {
    if request.method != "POST" {
        return Err(Status::new(Code::Unimplemented, "a call is a POST"));
    }
    let media = field(request, "content-type").unwrap_or("");
    let base = media.split([';', '+']).next().unwrap_or("");
    if !base.eq_ignore_ascii_case(CONTENT_TYPE) {
        return Err(Status::new(Code::Unknown, format!("a call of media type {media}")));
    }
    if let Some(encoding) = field(request, "grpc-encoding")
        && encoding != "identity"
    {
        return Err(Status::new(
            Code::Unimplemented,
            format!("the encoding {encoding} is not supported"),
        ));
    }
    let path = request.target.strip_prefix('/').unwrap_or("");
    let (service, method) = path
        .split_once('/')
        .filter(|(s, m)| !s.is_empty() && !m.is_empty() && !m.contains('/'))
        .ok_or_else(|| {
            Status::new(Code::Unimplemented, format!("no method at {}", request.target))
        })?;
    let timeout_ms = match field(request, "grpc-timeout") {
        None => None,
        Some(value) => Some(timeout_ms(value).ok_or_else(|| {
            Status::new(Code::InvalidArgument, format!("invalid grpc-timeout {value}"))
        })?),
    };
    Ok(Call {
        service: service.to_owned(),
        method: method.to_owned(),
        timeout_ms,
        messages: read_messages(&request.body, max_incoming)?,
    })
}
