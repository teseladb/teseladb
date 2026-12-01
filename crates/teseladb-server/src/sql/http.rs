//! `POST /v1/sql` of the HTTP port (025 FR-073, FR-074). The route and its JSON and BSON answers are `teseladb-rest`'s
//! (`Op::Sql`), run by the node's executor like every route: the statement is the `sql` command with the request's
//! credential, its first batch and its cursor, which `GET /v1/cursors/{id}` follows as rows. With
//! `Accept: application/vnd.apache.arrow.stream` the answer is the Arrow stream instead, sent in pieces as the
//! statement makes its batches: the command asks its cursor for Arrow (`arrow: true`), whose documents carry the
//! messages the statement wrote from its own batches, with its types and the unique names of `columns` (T228). The
//! schema with the first batch, then the batches of each `getMore`, and the end marker after the last. A failure
//! halfway ends the answer without the marker, which a client reads as a stream cut short; a failure before the first
//! batch is the route's problem. A client that leaves has its cursor killed, which ends the statement.

use std::sync::atomic::{AtomicBool, Ordering};

use teseladb_bson::Document;
use teseladb_columns::ipc::END_OF_STREAM;
use teseladb_http::http1::Request;
use teseladb_http::server::Response;
use teseladb_rest::api::{
    AFTER_CLUSTER_TIME, Executor, OPERATION_TIME, after_cluster_time, header, operation_time,
};
use teseladb_rest::commands::Shape;
use teseladb_rest::media::{ARROW_STREAM, Format, decode, request_format, wants_arrow};
use teseladb_rest::routes::BASE;
use teseladb_wire::commands::sql::ARROW_FIELD;

use super::ports::{ARROW_FIRST_BATCH, ARROW_NEXT_BATCH, Cursor, Started, arrow_bytes, started};
use crate::rest_executor::NodeExecutor;

/// Whether `request` asks `POST /v1/sql` for the Arrow stream.
#[must_use]
pub fn wants_columnar_stream(request: &Request) -> bool {
    let path = request.target.split('?').next().unwrap_or_default();
    request.method == "POST"
        && path.strip_prefix(BASE) == Some("/sql")
        && wants_arrow(header(request, "Accept"))
}

/// The `sql` command of `body` asking its cursor for Arrow: its first batch is the schema's message and the first
/// batch's; `batchSize`, which counts rows in JSON, does not apply.
///
/// # Errors
///
/// The route's errors of a body (`teseladb_rest::sql::command`).
fn arrow_command(
    body: &Document,
) -> Result<(String, Document), teseladb_wire::error::CommandError> {
    let (db, command) = teseladb_rest::sql::command(body)?;
    Ok((db, as_arrow(&command)))
}

/// The `sql` command `command` asking its cursor for Arrow, with the first batch of the schema's message and the
/// first batch's.
fn as_arrow(command: &Document) -> Document {
    let mut asked = Document::new();
    for (k, v) in command.iter() {
        if k != "batchSize" && k != ARROW_FIELD {
            asked.push(k, v.clone());
        }
    }
    asked.with("batchSize", ARROW_FIRST_BATCH).with(ARROW_FIELD, true)
}

/// A statement whose answer is the Arrow stream: its cursor and the piece of its first batch.
pub struct ArrowStream {
    cursor: Cursor,
    first: Vec<u8>,
}

/// The database and the `sql` command asking for Arrow of `request`, with `TeselaDB-After-Cluster-Time` as the
/// command's `readConcern.afterClusterTime`, as the route applies it to every read (the contract of HTTP and Flight
/// of 025).
///
/// # Errors
///
/// `BadValue` for a body that does not read or a header that is not a `Timestamp`; the route's errors of a body.
fn arrow_request(
    request: &Request,
) -> Result<(String, Document), teseladb_wire::error::CommandError> {
    let body = if request.body.is_empty() {
        Ok(Document::new())
    } else {
        request_format(header(request, "Content-Type")).and_then(|f| decode(&request.body, f))
    };
    let body = body.map_err(|e| {
        teseladb_wire::error::CommandError::new(
            teseladb_wire::error::BAD_VALUE,
            format!("the body does not read: {e:?}"),
        )
    })?;
    let (db, mut command) = arrow_command(&body)?;
    if let Some(h) = header(request, AFTER_CLUSTER_TIME) {
        after_cluster_time(&mut command, h)?;
    }
    Ok((db, command))
}

/// The fields of the head of the stream: its media type, `no-store`, and `TeselaDB-Operation-Time` with the
/// statement's time from `reply`.
fn stream_headers(reply: &Document) -> Vec<(String, String)> {
    let mut headers = vec![
        ("Content-Type".to_owned(), ARROW_STREAM.to_owned()),
        ("Cache-Control".to_owned(), "no-store".to_owned()),
    ];
    if let Some(t) = operation_time(reply) {
        headers.push((OPERATION_TIME.to_owned(), t));
    }
    headers
}

/// Runs the statement of `request` for the Arrow stream: the head of the answer, and the stream of its rows; the
/// answer of a request that does not run.
pub fn open(exec: &mut NodeExecutor, request: &Request) -> (Response, Option<ArrowStream>) {
    let (db, command) = match arrow_request(request) {
        Ok(b) => b,
        Err(e) => {
            let reply = e.to_document();
            return (teseladb_rest::api::answer(reply, &Shape::Plain, Format::Relaxed, None), None);
        }
    };
    let reply = exec.run(&db, command);
    let headers = stream_headers(&reply);
    let Started { cursor, .. } = match started(&db, &reply) {
        Ok(s) => s,
        Err(_) => {
            let answer = teseladb_rest::api::answer(reply, &Shape::Plain, Format::Relaxed, None);
            return (answer, None);
        }
    };
    let mut cursor = cursor.with_batch(ARROW_NEXT_BATCH);
    let first = arrow_bytes(&cursor.take_buffered());
    let head = Response { status: 200, headers, body: Vec::new() };
    (head, Some(ArrowStream { cursor, first }))
}

impl ArrowStream {
    /// The body in pieces: the schema with the first batch, then the batches of each `getMore`, and the end marker.
    /// A client that leaves gets its cursor killed at the next piece, and with it the statement.
    #[must_use]
    pub fn into_pieces(self, mut exec: NodeExecutor) -> crate::http_listener::Pieces {
        let ArrowStream { mut cursor, first } = self;
        let mut pending = first;
        let mut done = false;
        Box::new(move |cancelled: &AtomicBool| {
            loop {
                if done {
                    return None;
                }
                // Looked at before anything else: the listener calls a stream that the client left once more with
                // the flag set, and only then may the statement go (`node_ports::bridged_pieces`).
                if cancelled.load(Ordering::Relaxed) {
                    cursor.close(&mut exec);
                    done = true;
                    return None;
                }
                if !pending.is_empty() {
                    return Some(std::mem::take(&mut pending));
                }
                match cursor.next_batch(&mut exec) {
                    // The client left while the batch was made: nobody reads it.
                    Ok(_) if cancelled.load(Ordering::Relaxed) => {}
                    Ok(documents) if documents.is_empty() && !cursor.is_open() => {
                        done = true;
                        return Some(END_OF_STREAM.to_vec());
                    }
                    Ok(documents) if documents.is_empty() => {}
                    Ok(documents) => return Some(arrow_bytes(&documents)),
                    // Cut without the marker: the client sees a stream that ended short, and the node's log why.
                    Err(failure) => {
                        let why = cut_reason(failure.code);
                        crate::log::defer_failure(
                            crate::log::Level::Warn,
                            "An Arrow stream of the HTTP port was cut",
                            &why,
                        );
                        done = true;
                        return None;
                    }
                }
            }
        })
    }
}

/// What the node's log says of an Arrow stream cut by its statement's failure: the failure's code alone. The message
/// of a statement's failure may quote the values it read or the statement's literals (a cast that failed names its
/// value), which the log does not keep whatever `redactClientLogData` says (security review R54).
fn cut_reason(code: impl std::fmt::Display) -> String {
    format!("the statement failed with code {code}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use teseladb_bson::Value;

    /// Security review R54: the log line of a cut stream names the failure's code, never its message.
    #[test]
    fn a_cut_stream_logs_its_failures_code_without_its_message() {
        let why = cut_reason(241);
        assert_eq!(why, "the statement failed with code 241");
        assert!(!why.contains("secret"));
    }

    fn post(body: &str, headers: &[(&str, &str)]) -> Request {
        let mut r = Request::new("POST", "/v1/sql");
        r.headers.push(("Content-Type".to_owned(), "application/json".to_owned()));
        r.headers.push(("Accept".to_owned(), ARROW_STREAM.to_owned()));
        r.headers.extend(headers.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())));
        r.body = body.as_bytes().to_vec();
        r
    }

    #[test]
    fn the_stream_applies_after_cluster_time_as_the_routes_do() {
        let ts = r#"{"$timestamp":{"t":10,"i":2}}"#;
        let r = post(r#"{"sql":"SELECT 1","database":"shop"}"#, &[(AFTER_CLUSTER_TIME, ts)]);
        let (db, command) = arrow_request(&r).expect("a command");
        assert_eq!(db, "shop");
        let concern = command.get("readConcern").and_then(Value::as_document).expect("readConcern");
        let expected = Value::Timestamp { time: 10, increment: 2 };
        assert_eq!(concern.get("afterClusterTime"), Some(&expected));
        assert_eq!(command.get(ARROW_FIELD), Some(&Value::Boolean(true)));
    }

    #[test]
    fn a_cluster_time_that_is_not_a_timestamp_is_a_bad_value_before_the_statement_runs() {
        let r = post(r#"{"sql":"SELECT 1"}"#, &[(AFTER_CLUSTER_TIME, "yesterday")]);
        let e = arrow_request(&r).expect_err("refused");
        assert_eq!(e.code, teseladb_wire::error::BAD_VALUE);
    }

    #[test]
    fn the_head_of_the_stream_carries_the_operation_time_of_the_statement() {
        let time = Value::Timestamp { time: 7, increment: 1 };
        let reply = Document::new().with("ok", 1.0).with("operationTime", time);
        let headers = stream_headers(&reply);
        let time = headers.iter().find(|(k, _)| k == OPERATION_TIME).map(|(_, v)| v.as_str());
        assert_eq!(time, Some(r#"{"$timestamp":{"t":7,"i":1}}"#));
        assert!(headers.contains(&("Cache-Control".to_owned(), "no-store".to_owned())));
        let without = stream_headers(&Document::new().with("ok", 1.0));
        assert!(!without.iter().any(|(k, _)| k == OPERATION_TIME));
    }

    #[test]
    fn only_a_post_to_the_sql_route_that_prefers_arrow_asks_for_the_stream() {
        assert!(wants_columnar_stream(&post("{}", &[])));
        let mut query = post("{}", &[]);
        query.target = "/v1/sql?pretty=1".to_owned();
        assert!(wants_columnar_stream(&query), "the query string is not the path");
        let mut get = post("{}", &[]);
        get.method = "GET".to_owned();
        assert!(!wants_columnar_stream(&get));
        let mut other = post("{}", &[]);
        other.target = "/v1/sqlx".to_owned();
        assert!(!wants_columnar_stream(&other));
        let mut cursors = post("{}", &[]);
        cursors.target = "/v1/cursors/1".to_owned();
        assert!(!wants_columnar_stream(&cursors));
    }

    #[test]
    fn a_json_or_missing_accept_keeps_the_json_answer() {
        let mut json = Request::new("POST", "/v1/sql");
        json.headers.push(("Accept".to_owned(), "application/json".to_owned()));
        assert!(!wants_columnar_stream(&json));
        let none = Request::new("POST", "/v1/sql");
        assert!(!wants_columnar_stream(&none));
    }

    #[test]
    fn the_arrow_command_drops_the_client_s_batch_size_and_asks_for_arrow_once() {
        let command = Document::new()
            .with("sql", "SELECT 1")
            .with("batchSize", 500_i32)
            .with(ARROW_FIELD, false)
            .with("maxTimeMS", 10_i32);
        let asked = as_arrow(&command);
        assert_eq!(asked.get("sql"), Some(&Value::from("SELECT 1")));
        assert_eq!(asked.get("maxTimeMS"), Some(&Value::Int32(10)));
        assert_eq!(asked.get("batchSize"), Some(&Value::Int64(ARROW_FIRST_BATCH)));
        assert_eq!(asked.get(ARROW_FIELD), Some(&Value::Boolean(true)));
        let arrows = asked.iter().filter(|(k, _)| *k == ARROW_FIELD).count();
        let sizes = asked.iter().filter(|(k, _)| *k == "batchSize").count();
        assert_eq!((arrows, sizes), (1, 1), "each field once");
    }

    #[test]
    fn a_body_that_does_not_decode_is_a_bad_value() {
        let r = post("{not json", &[]);
        let e = arrow_request(&r).expect_err("refused");
        assert_eq!(e.code, teseladb_wire::error::BAD_VALUE);
    }

    #[test]
    fn a_body_of_an_unknown_media_type_is_a_bad_value() {
        let mut r = post(r#"{"sql":"SELECT 1"}"#, &[]);
        r.headers.retain(|(k, _)| k != "Content-Type");
        r.headers.push(("Content-Type".to_owned(), "text/csv".to_owned()));
        let e = arrow_request(&r).expect_err("refused");
        assert_eq!(e.code, teseladb_wire::error::BAD_VALUE);
    }

    #[test]
    fn an_empty_body_is_the_route_s_missing_statement() {
        let r = post("", &[]);
        let e = arrow_request(&r).expect_err("no statement");
        assert_eq!(e.code, teseladb_wire::error::FAILED_TO_PARSE);
    }
}
