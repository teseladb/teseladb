//! `POST /v1/sql` of the HTTP port (025 FR-073, FR-074). The route and its JSON and BSON answers are `teseladb-rest`'s
//! (`Op::Sql`), run by the node's executor like every route: the statement is the `sql` command with the request's
//! credential, its first batch and its cursor, which `GET /v1/cursors/{id}` follows as rows. With
//! `Accept: application/vnd.apache.arrow.stream` the answer is the Arrow stream instead, sent in pieces as the
//! statement's cursor gives its batches: the schema with the first batch, one batch for each `getMore`, and the end
//! marker after the last. A failure halfway ends the answer without the marker, which a client reads as a stream cut
//! short; a failure before the first batch is the route's problem.

use std::sync::atomic::{AtomicBool, Ordering};

use teseladb_bson::Document;
use teseladb_columns::ipc::{END_OF_STREAM, batch_messages, schema_message};
use teseladb_http::http1::Request;
use teseladb_http::server::Response;
use teseladb_rest::api::{Executor, header};
use teseladb_rest::commands::Shape;
use teseladb_rest::media::{ARROW_STREAM, Format, decode, request_format, wants_arrow};
use teseladb_rest::routes::BASE;

use super::ports::{Column, Cursor, Started, columnar_batch, columnar_schema, started};
use crate::rest_executor::NodeExecutor;

/// Whether `request` asks `POST /v1/sql` for the Arrow stream.
#[must_use]
pub fn wants_columnar_stream(request: &Request) -> bool {
    let path = request.target.split('?').next().unwrap_or_default();
    request.method == "POST"
        && path.strip_prefix(BASE) == Some("/sql")
        && wants_arrow(header(request, "Accept"))
}

/// The encapsulated messages of the rows of `columns`: the schema first when `with_schema`.
fn encoded(columns: &[Column], rows: &[Document], with_schema: bool) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    if with_schema {
        let schema = columnar_schema(columns);
        schema_message(&schema).map_err(|e| e.to_string())?.encapsulate(&mut out);
    }
    if !rows.is_empty() {
        let batch = columnar_batch(columns, rows).map_err(|e| e.to_string())?;
        for m in batch_messages(&batch).map_err(|e| e.to_string())? {
            m.encapsulate(&mut out);
        }
    }
    Ok(out)
}

/// A statement whose answer is the Arrow stream: its columns, its cursor and the piece of its first batch.
pub struct ArrowStream {
    columns: Vec<Column>,
    cursor: Cursor,
    first: Vec<u8>,
}

/// Runs the statement of `request` for the Arrow stream: the head of the answer, and the stream of its rows; the
/// answer of a request that does not run.
pub fn open(exec: &mut NodeExecutor, request: &Request) -> (Response, Option<ArrowStream>) {
    let problem = |e: teseladb_wire::error::CommandError| {
        let reply = e.to_document();
        (teseladb_rest::api::answer(reply, &Shape::Plain, Format::Relaxed, None), None)
    };
    let body = if request.body.is_empty() {
        Ok(Document::new())
    } else {
        request_format(header(request, "Content-Type")).and_then(|f| decode(&request.body, f))
    };
    let body = match body {
        Ok(b) => b,
        Err(e) => {
            let bad = teseladb_wire::error::CommandError::new(
                teseladb_wire::error::BAD_VALUE,
                format!("the body does not read: {e:?}"),
            );
            return problem(bad);
        }
    };
    if let Err(e) = teseladb_rest::commands::check_session_fields(&body) {
        return problem(e);
    }
    let built = match teseladb_rest::commands::sql(&body) {
        Ok(b) => b,
        Err(e) => return problem(e),
    };
    let reply = exec.run(&built.db, built.command);
    let Started { columns, cursor } = match started(&built.db, &reply) {
        Ok(s) => s,
        Err(_) => {
            let answer = teseladb_rest::api::answer(reply, &Shape::Plain, Format::Relaxed, None);
            return (answer, None);
        }
    };
    let mut cursor = cursor;
    let rows = cursor.take_buffered();
    let first = match encoded(&columns, &rows, true) {
        Ok(f) => f,
        Err(e) => {
            cursor.close(exec);
            let failed = teseladb_wire::error::CommandError::new(
                teseladb_wire::error::INTERNAL_ERROR,
                format!("the rows do not write as Arrow: {e}"),
            );
            return problem(failed);
        }
    };
    let headers = vec![
        ("Content-Type".to_owned(), ARROW_STREAM.to_owned()),
        ("Cache-Control".to_owned(), "no-store".to_owned()),
    ];
    let head = Response { status: 200, headers, body: Vec::new() };
    (head, Some(ArrowStream { columns, cursor, first }))
}

impl ArrowStream {
    /// The body in pieces: the schema with the first batch, then a batch for each `getMore`, and the end marker. A
    /// client that leaves gets its cursor killed at the next piece.
    #[must_use]
    pub fn into_pieces(self, mut exec: NodeExecutor) -> crate::http_listener::Pieces {
        let ArrowStream { columns, mut cursor, first } = self;
        let mut pending = first;
        let mut done = false;
        Box::new(move |cancelled: &AtomicBool| {
            if !pending.is_empty() {
                return Some(std::mem::take(&mut pending));
            }
            loop {
                if done {
                    return None;
                }
                if cancelled.load(Ordering::Relaxed) {
                    cursor.close(&mut exec);
                    done = true;
                    return None;
                }
                match cursor.next_batch(&mut exec) {
                    Ok(rows) if rows.is_empty() && !cursor.is_open() => {
                        done = true;
                        return Some(END_OF_STREAM.to_vec());
                    }
                    Ok(rows) if rows.is_empty() => {}
                    Ok(rows) => match encoded(&columns, &rows, false) {
                        Ok(piece) => return Some(piece),
                        Err(_) => {
                            // Cut without the marker: the client sees a stream that ended short.
                            cursor.close(&mut exec);
                            done = true;
                            return None;
                        }
                    },
                    Err(_) => {
                        done = true;
                        return None;
                    }
                }
            }
        })
    }
}
