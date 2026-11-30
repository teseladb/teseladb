//! The operations of the object store's API (025 FR-063): each a request signed with AWS
//! Signature Version 4 (`teseladb_auth::aws`) and a reader of its reply, without I/O. Whoever
//! holds the connection (the node's outgoing clients, 013) sends the request and hands the
//! response back.

use std::fmt;
use std::fmt::Write as _;

use teseladb_auth::aws::{SigV4, authorization};
use teseladb_http::http1::{Request, Response};

use crate::url::S3Location;
use crate::xml;

/// The service the requests are signed for.
const SERVICE: &str = "s3";
/// The client's name in `User-Agent`.
const USER_AGENT: &str = "teseladb-archive";

/// The node's credentials for the store. Neither the secret nor the session token is ever shown
/// (principle IX): `Debug` prints the key's identifier alone, and the secret is wiped on drop.
#[derive(Clone)]
pub struct Credentials {
    key_id: String,
    secret: Vec<u8>,
    token: Option<String>,
}

impl Credentials {
    /// Credentials of key `key_id` with `secret`, and the session token of temporary ones.
    #[must_use]
    pub fn new(key_id: &str, secret: &[u8], token: Option<&str>) -> Credentials {
        Credentials {
            key_id: key_id.to_owned(),
            secret: secret.to_vec(),
            token: token.map(str::to_owned),
        }
    }

    /// The key's identifier, which may go to a log.
    #[must_use]
    pub fn key_id(&self) -> &str {
        &self.key_id
    }
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Credentials")
            .field("key_id", &self.key_id)
            .field("secret", &"<hidden>")
            .field("token", &self.token.as_ref().map(|_| "<hidden>"))
            .finish()
    }
}

impl Drop for Credentials {
    fn drop(&mut self) {
        self.secret.iter_mut().for_each(|b| *b = 0);
    }
}

/// An operation on the store. Keys are relative to the location's prefix.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    /// Stores `body` whole under `key`.
    Put {
        /// The object's key.
        key: String,
        /// Its bytes.
        body: Vec<u8>,
    },
    /// Reads `key`, or its bytes `[start, end)`.
    Get {
        /// The object's key.
        key: String,
        /// The bytes asked for, start included and end not.
        range: Option<(u64, u64)>,
    },
    /// The size and tag of `key`.
    Head {
        /// The object's key.
        key: String,
    },
    /// A page of the objects whose key starts with `prefix`, after the page `after` ended.
    List {
        /// The prefix of the keys.
        prefix: String,
        /// The token the previous page gave.
        after: Option<String>,
    },
    /// Deletes `key`; a key that is not there is deleted already.
    Delete {
        /// The object's key.
        key: String,
    },
    /// Starts an upload in parts of `key`.
    CreateUpload {
        /// The object's key.
        key: String,
    },
    /// Uploads part `part` (from 1) of upload `upload_id`.
    UploadPart {
        /// The object's key.
        key: String,
        /// The upload.
        upload_id: String,
        /// The part's number.
        part: u32,
        /// Its bytes.
        body: Vec<u8>,
    },
    /// Ends upload `upload_id` with its parts, by number and tag.
    CompleteUpload {
        /// The object's key.
        key: String,
        /// The upload.
        upload_id: String,
        /// The parts' numbers and tags, in order.
        parts: Vec<(u32, String)>,
    },
    /// Abandons upload `upload_id`, whose parts the store then frees.
    AbortUpload {
        /// The object's key.
        key: String,
        /// The upload.
        upload_id: String,
    },
}

/// What the store answered to an operation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reply {
    /// The object is stored, with its tag.
    Stored {
        /// Its tag.
        etag: String,
    },
    /// The bytes read.
    Bytes(Vec<u8>),
    /// The object's size and tag.
    Head {
        /// Bytes.
        size: u64,
        /// Its tag.
        etag: String,
    },
    /// A page of objects, each with its whole key and size, and the token of the next page.
    Listing {
        /// Keys and sizes.
        objects: Vec<(String, u64)>,
        /// The token of the next page, when there is one.
        next: Option<String>,
    },
    /// The object or upload is gone.
    Deleted,
    /// An upload in parts started.
    Upload {
        /// Its identifier.
        upload_id: String,
    },
    /// A part is stored, with its tag.
    Part {
        /// Its tag.
        etag: String,
    },
    /// The object read is not there.
    Missing,
}

/// Why an operation failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ObjError {
    /// The configuration is wrong (credentials, bucket, region, permissions): a retry would fail
    /// the same way, so none is made. It goes to the node's log, which carries no credential.
    Config {
        /// The HTTP status.
        status: u16,
        /// The store's error code.
        code: String,
        /// The store's message.
        message: String,
    },
    /// The store or the network failed for now: worth a retry.
    Transient(String),
}

impl fmt::Display for ObjError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ObjError::Config { status, code, message } => {
                write!(f, "object store configuration: {status} {code}: {message}")
            }
            ObjError::Transient(why) => write!(f, "object store unavailable: {why}"),
        }
    }
}

impl std::error::Error for ObjError {}

/// `X-Amz-Date` of the instant `unix_secs` seconds after the epoch: `YYYYMMDDTHHMMSSZ`.
#[must_use]
pub fn amz_date(unix_secs: i64) -> String {
    let days = unix_secs.div_euclid(86_400);
    let secs = unix_secs.rem_euclid(86_400);
    // Civil date of a day count (proleptic Gregorian calendar).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}{month:02}{day:02}T{:02}{:02}{:02}Z",
        secs / 3_600,
        secs % 3_600 / 60,
        secs % 60
    )
}

/// `s` with every byte but the unreserved ones (and `/` when `keep_slash`) as `%XX`.
pub(crate) fn uri_encode(s: &str, keep_slash: bool) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric()
            || matches!(b, b'-' | b'.' | b'_' | b'~')
            || (keep_slash && b == b'/')
        {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// The request `method` of `path` (not encoded) with the encoded query `query` (`a=1&b=2`, a name
/// alone for a parameter without value), the headers `extra` and `body`, signed at `date` with
/// `creds` for the region of `loc`.
#[must_use]
pub fn signed(
    loc: &S3Location,
    creds: &Credentials,
    date: &str,
    method: &str,
    path: &str,
    query: &str,
    extra: &[(&str, &str)],
    body: Vec<u8>,
) -> Request {
    let encoded = uri_encode(path, true);
    let canonical_query: Vec<String> = query
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| if p.contains('=') { p.to_owned() } else { format!("{p}=") })
        .collect();
    let canonical_query = canonical_query.join("&");
    let payload = hex(&teseladb_hash::sha256(&body));
    let host = loc.host();
    let mut sign: Vec<(&str, &str)> =
        vec![("host", &host), ("x-amz-content-sha256", &payload), ("x-amz-date", date)];
    if let Some(token) = &creds.token {
        sign.push(("x-amz-security-token", token));
    }
    sign.extend_from_slice(extra);
    let auth = authorization(&SigV4 {
        method,
        path: &encoded,
        query: &canonical_query,
        headers: &sign,
        body: &body,
        region: &loc.region,
        service: SERVICE,
        date,
        key_id: &creds.key_id,
        secret: &creds.secret,
    });
    let target = if query.is_empty() { encoded } else { format!("{encoded}?{query}") };
    let mut r = Request::new(method, &target).header("Host", &host);
    for (name, value) in &sign[1..] {
        r = r.header(name, value);
    }
    r = r.header("Authorization", &auth).header("User-Agent", USER_AGENT);
    if body.is_empty() && matches!(method, "PUT" | "POST") {
        r = r.header("Content-Length", "0");
    }
    r.body(body)
}

/// The path of `key` under the location's prefix.
fn object_path(loc: &S3Location, key: &str) -> String {
    let root = loc.root();
    let sep = if root.ends_with('/') { "" } else { "/" };
    format!("{root}{sep}{}{key}", loc.prefix)
}

/// The request of `op` on `loc`, signed with `creds` at `date` ([`amz_date`]).
#[must_use]
pub fn request(loc: &S3Location, creds: &Credentials, op: &Op, date: &str) -> Request {
    let s = |method: &str, path: String, query: &str, extra: &[(&str, &str)], body: Vec<u8>| {
        signed(loc, creds, date, method, &path, query, extra, body)
    };
    match op {
        Op::Put { key, body } => s("PUT", object_path(loc, key), "", &[], body.clone()),
        Op::Get { key, range } => match range {
            Some((start, end)) => {
                let range = format!("bytes={start}-{}", end.saturating_sub(1));
                s("GET", object_path(loc, key), "", &[("Range", &range)], Vec::new())
            }
            None => s("GET", object_path(loc, key), "", &[], Vec::new()),
        },
        Op::Head { key } => s("HEAD", object_path(loc, key), "", &[], Vec::new()),
        Op::List { prefix, after } => {
            let mut query = Vec::new();
            if let Some(token) = after {
                query.push(format!("continuation-token={}", uri_encode(token, false)));
            }
            query.push("list-type=2".to_owned());
            query.push(format!("prefix={}", uri_encode(&format!("{}{prefix}", loc.prefix), false)));
            s("GET", loc.root(), &query.join("&"), &[], Vec::new())
        }
        Op::Delete { key } => s("DELETE", object_path(loc, key), "", &[], Vec::new()),
        Op::CreateUpload { key } => s("POST", object_path(loc, key), "uploads", &[], Vec::new()),
        Op::UploadPart { key, upload_id, part, body } => {
            let query = format!("partNumber={part}&uploadId={}", uri_encode(upload_id, false));
            s("PUT", object_path(loc, key), &query, &[], body.clone())
        }
        Op::CompleteUpload { key, upload_id, parts } => {
            let query = format!("uploadId={}", uri_encode(upload_id, false));
            let mut xml = String::from("<CompleteMultipartUpload>");
            for (n, etag) in parts {
                let _ = write!(
                    xml,
                    "<Part><PartNumber>{n}</PartNumber><ETag>{}</ETag></Part>",
                    xml::escape(etag)
                );
            }
            xml.push_str("</CompleteMultipartUpload>");
            s("POST", object_path(loc, key), &query, &[], xml.into_bytes())
        }
        Op::AbortUpload { key, upload_id } => {
            let query = format!("uploadId={}", uri_encode(upload_id, false));
            s("DELETE", object_path(loc, key), &query, &[], Vec::new())
        }
    }
}

/// Error codes that a retry may get past.
const TRANSIENT_CODES: [&str; 5] =
    ["RequestTimeout", "SlowDown", "InternalError", "ServiceUnavailable", "OperationAborted"];

/// The error of a response that is not a success.
fn failure(status: u16, body: &[u8]) -> ObjError {
    let text = String::from_utf8_lossy(body);
    let code = xml::first(&text, "Code").unwrap_or_default();
    let message = xml::first(&text, "Message").unwrap_or_default();
    let transient =
        status >= 500 || status == 429 || status == 408 || TRANSIENT_CODES.contains(&code.as_str());
    if transient {
        ObjError::Transient(format!("{status} {code}"))
    } else {
        ObjError::Config { status, code, message }
    }
}

fn etag(r: &Response) -> String {
    r.header("ETag").unwrap_or_default().to_owned()
}

/// The bytes `[start, end)` of an object from the answer to a ranged read: a `206` with exactly
/// those bytes, or a `200` with the whole object (a store that ignores `Range`), cut to them. Any
/// other length (a short answer, a range past the end) is an error a retry may get past, never
/// bytes of another length handed on as the range's.
fn ranged(status: u16, body: &[u8], start: u64, end: u64) -> Result<Reply, ObjError> {
    let want = end.saturating_sub(start);
    let len = body.len() as u64;
    if status != 200 && len == want {
        return Ok(Reply::Bytes(body.to_vec()));
    }
    if status == 200 && len >= end {
        // `end` fits in `body`'s length, so both ends fit in usize.
        let (s, e) = (start as usize, end as usize);
        return Ok(Reply::Bytes(body[s.min(e)..e].to_vec()));
    }
    Err(ObjError::Transient(format!(
        "{status} reply of {len} bytes to a read of {want} bytes at {start}"
    )))
}

/// What `response` says of `op`.
///
/// # Errors
///
/// [`ObjError::Config`] for an error a retry would not get past, [`ObjError::Transient`] for one
/// it may, a success whose body does not read included.
pub fn reply(op: &Op, response: &Response) -> Result<Reply, ObjError> {
    let status = response.status;
    let code = || xml::first(&String::from_utf8_lossy(&response.body), "Code");
    if !(200..300).contains(&status) {
        let missing = status == 404;
        return match op {
            Op::Get { .. } | Op::Head { .. }
                if missing && code().is_none_or(|c| c == "NoSuchKey") =>
            {
                Ok(Reply::Missing)
            }
            Op::Delete { .. } if missing && code().is_none_or(|c| c == "NoSuchKey") => {
                Ok(Reply::Deleted)
            }
            Op::AbortUpload { .. } if missing && code().is_none_or(|c| c == "NoSuchUpload") => {
                Ok(Reply::Deleted)
            }
            _ => Err(failure(status, &response.body)),
        };
    }
    let text = || String::from_utf8_lossy(&response.body).into_owned();
    let malformed = |what: &str| ObjError::Transient(format!("{status} reply without {what}"));
    match op {
        Op::Put { .. } => Ok(Reply::Stored { etag: etag(response) }),
        Op::Get { range: None, .. } => Ok(Reply::Bytes(response.body.clone())),
        Op::Get { range: Some((start, end)), .. } => ranged(status, &response.body, *start, *end),
        Op::Head { .. } => {
            let size = response.header("Content-Length").and_then(|v| v.trim().parse().ok());
            let size = size.ok_or_else(|| malformed("Content-Length"))?;
            Ok(Reply::Head { size, etag: etag(response) })
        }
        Op::List { .. } => xml::listing(&text()).ok_or_else(|| malformed("a listing")),
        Op::Delete { .. } | Op::AbortUpload { .. } => Ok(Reply::Deleted),
        Op::CreateUpload { .. } => {
            let id = xml::first(&text(), "UploadId").ok_or_else(|| malformed("UploadId"))?;
            Ok(Reply::Upload { upload_id: id })
        }
        Op::UploadPart { .. } => Ok(Reply::Part { etag: etag(response) }),
        Op::CompleteUpload { .. } => {
            let body = text();
            // The store may answer 200 and fail later in the body.
            if xml::first(&body, "Code").is_some() {
                return Err(failure(status, response.body.as_slice()));
            }
            let tag = xml::first(&body, "ETag").ok_or_else(|| malformed("ETag"))?;
            Ok(Reply::Stored { etag: tag })
        }
    }
}
