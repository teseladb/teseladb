//! Errors as RFC 9457 problems (019 FR-013): the HTTP status of each one and the `application/problem+json` body with its
//! code, name, message, labels and other fields. Errors of HTTP itself, which have no code, are `about:blank` problems with
//! the phrase of their status in RFC 9110.

use teseladb_bson::{Document, Value};

use crate::error::{
    AUTHENTICATION_FAILED, CURSOR_NOT_FOUND, CommandError, DUPLICATE_KEY, INTERNAL_ERROR,
    MAX_TIME_MS_EXPIRED, NAMESPACE_NOT_FOUND, RETRYABLE_WRITE_ERROR, UNAUTHORIZED, WRITE_CONFLICT,
};

/// Media type of the error bodies.
pub const PROBLEM_JSON: &str = "application/problem+json";
/// Prefix of `type` for the errors with a code.
const TYPE_PREFIX: &str = "urn:teseladb:error:";
/// `type` of the errors of HTTP itself (RFC 9457, section 4.2.1).
const ABOUT_BLANK: &str = "about:blank";

/// The HTTP status of an error.
#[must_use]
pub fn status(e: &CommandError) -> u16 {
    if e.labels.contains(&RETRYABLE_WRITE_ERROR) {
        return 503;
    }
    match e.code {
        AUTHENTICATION_FAILED => 401,
        UNAUTHORIZED => 403,
        NAMESPACE_NOT_FOUND | CURSOR_NOT_FOUND => 404,
        DUPLICATE_KEY | WRITE_CONFLICT => 409,
        MAX_TIME_MS_EXPIRED => 504,
        INTERNAL_ERROR => 500,
        _ => 400,
    }
}

/// The status and the body of an error.
#[must_use]
pub fn problem(e: &CommandError) -> (u16, Document) {
    let status = status(e);
    let mut d = Document::new()
        .with("type", format!("{TYPE_PREFIX}{}", e.code.name))
        .with("title", e.code.name)
        .with("status", i32::from(status))
        .with("code", e.code.code)
        .with("codeName", e.code.name)
        .with("errmsg", e.errmsg.as_str());
    if !e.labels.is_empty() {
        d.push("errorLabels", e.labels.iter().map(|&l| Value::from(l)).collect::<Vec<_>>());
    }
    for (k, v) in e.extra.iter() {
        d.push(k, v.clone());
    }
    (status, d)
}

/// The phrase of an HTTP status (RFC 9110, section 15).
fn phrase(status: u16) -> &'static str {
    match status {
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        405 => "Method Not Allowed",
        406 => "Not Acceptable",
        413 => "Content Too Large",
        415 => "Unsupported Media Type",
        422 => "Unprocessable Content",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "Error",
    }
}

/// The body of an error of HTTP itself (`406`, `413`, `415`, `422`, `429`…).
#[must_use]
pub fn http_problem(status: u16) -> Document {
    Document::new()
        .with("type", ABOUT_BLANK)
        .with("title", phrase(status))
        .with("status", i32::from(status))
}
