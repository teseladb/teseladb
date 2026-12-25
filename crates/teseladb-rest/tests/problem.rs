//! Errors as RFC 9457 problems (019 FR-013): the HTTP status of each one and its body.

use teseladb_bson::{Document, Value};
use teseladb_rest::error::{
    ALL, AUTHENTICATION_FAILED, BAD_VALUE, CURSOR_NOT_FOUND, CommandError, DUPLICATE_KEY,
    INTERNAL_ERROR, INTERRUPTED, MAX_TIME_MS_EXPIRED, NAMESPACE_NOT_FOUND, RETRYABLE_WRITE_ERROR,
    UNAUTHORIZED, WRITE_CONFLICT,
};
use teseladb_rest::problem::{PROBLEM_JSON, http_problem, problem, status};

#[test]
fn status_of_each_error() {
    for code in ALL {
        let expected = match *code {
            AUTHENTICATION_FAILED => 401,
            UNAUTHORIZED => 403,
            NAMESPACE_NOT_FOUND | CURSOR_NOT_FOUND => 404,
            DUPLICATE_KEY | WRITE_CONFLICT => 409,
            MAX_TIME_MS_EXPIRED => 504,
            INTERNAL_ERROR => 500,
            _ => 400,
        };
        assert_eq!(status(&CommandError::new(*code, "m")), expected, "{}", code.name);
    }
    let again = CommandError::new(INTERRUPTED, "m").with_label(RETRYABLE_WRITE_ERROR);
    assert_eq!(status(&again), 503);
}

#[test]
fn problem_body() {
    let mut e = CommandError::new(DUPLICATE_KEY, "duplicate key value")
        .with_label(RETRYABLE_WRITE_ERROR)
        .with_label(RETRYABLE_WRITE_ERROR);
    e.extra.push("sqlState", "23505");
    let expected = Document::new()
        .with("type", "urn:teseladb:error:DuplicateKey")
        .with("title", "DuplicateKey")
        .with("status", 503)
        .with("code", 11_000)
        .with("codeName", "DuplicateKey")
        .with("errmsg", "duplicate key value")
        .with("errorLabels", vec![Value::from(RETRYABLE_WRITE_ERROR)])
        .with("sqlState", "23505");
    assert_eq!(problem(&e), (503, expected));
    assert_eq!(e.to_string(), "DuplicateKey: duplicate key value");
    let (_, plain) = problem(&CommandError::new(BAD_VALUE, "x"));
    assert!(plain.get("errorLabels").is_none());
    assert_eq!(PROBLEM_JSON, "application/problem+json");
}

#[test]
fn http_problems_without_a_code() {
    let expected = Document::new()
        .with("type", "about:blank")
        .with("title", "Unsupported Media Type")
        .with("status", 415);
    assert_eq!(http_problem(415), expected);
    for (code, title) in [
        (406, "Not Acceptable"),
        (413, "Content Too Large"),
        (422, "Unprocessable Content"),
        (429, "Too Many Requests"),
        (400, "Bad Request"),
        (401, "Unauthorized"),
        (404, "Not Found"),
        (405, "Method Not Allowed"),
        (500, "Internal Server Error"),
        (503, "Service Unavailable"),
        (599, "Error"),
    ] {
        assert_eq!(http_problem(code).get("title"), Some(&Value::from(title)), "{code}");
    }
}
