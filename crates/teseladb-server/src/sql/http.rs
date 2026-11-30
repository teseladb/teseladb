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

use teseladb_bson::{Document, Value};
use teseladb_columns::ipc::END_OF_STREAM;
use teseladb_http::http1::Request;
use teseladb_http::server::Response;
use teseladb_rest::api::{Executor, header};
use teseladb_rest::commands::Shape;
use teseladb_rest::media::{ARROW_STREAM, Format, decode, request_format, wants_arrow};
use teseladb_rest::routes::BASE;
use teseladb_wire::commands::sql::ARROW_FIELD;

use super::ports::{
    ARROW_FIRST_BATCH, ARROW_NEXT_BATCH, ArrowRows, Cursor, Started, arrow_bytes, started,
};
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
    let (db, command) = match arrow_command(&body) {
        Ok(b) => b,
        Err(e) => return problem(e),
    };
    let reply = exec.run(&db, command);
    let Started { cursor, .. } = match started(&db, &reply) {
        Ok(s) => s,
        Err(_) => {
            let answer = teseladb_rest::api::answer(reply, &Shape::Plain, Format::Relaxed, None);
            return (answer, None);
        }
    };
    let mut cursor = cursor.with_batch(ARROW_NEXT_BATCH);
    let first = arrow_bytes(&cursor.take_buffered());
    let headers = vec![
        ("Content-Type".to_owned(), ARROW_STREAM.to_owned()),
        ("Cache-Control".to_owned(), "no-store".to_owned()),
    ];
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
                    // Cut without the marker: the client sees a stream that ended short.
                    Err(_) => {
                        done = true;
                        return None;
                    }
                }
            }
        })
    }
}

/// The command's error of a port's failure, with its code, its name and its SQLSTATE.
fn command_error_of(f: super::ports::Failure) -> teseladb_wire::error::CommandError {
    let code = teseladb_wire::error::code(f.code).unwrap_or(teseladb_wire::error::INTERNAL_ERROR);
    let mut e = teseladb_wire::error::CommandError::new(code, f.message);
    if let Some(state) = f.sql_state {
        e.extra.insert("sqlState", Value::from(state));
    }
    e
}

impl NodeExecutor {
    /// The batches of the statement of `command` on database `db` for the Arrow reply of `teseladb-rest`
    /// ([`teseladb_rest::api::Executor::sql_batches`], FR-074): its cursor asked for Arrow and read whole, its batches
    /// as the statement made them. The node's own path streams them ([`open`]); this one serves the whole answers of
    /// the route.
    ///
    /// # Errors
    ///
    /// The statement's error, before any batch.
    pub fn sql_arrow_batches(
        &mut self,
        db: &str,
        command: Document,
    ) -> Result<teseladb_rest::sql::SqlBatches, teseladb_wire::error::CommandError> {
        let reply = self.run(db, as_arrow(&command));
        let operation_time = reply.get("operationTime").cloned();
        let Started { cursor, .. } = started(db, &reply).map_err(command_error_of)?;
        let mut cursor = cursor.with_batch(ARROW_NEXT_BATCH);
        let mut rows = ArrowRows::default();
        let unreadable = |e: teseladb_columns::error::ArrowError| {
            teseladb_wire::error::CommandError::new(
                teseladb_wire::error::INTERNAL_ERROR,
                e.to_string(),
            )
        };
        // A first batch that does not read ends here: its cursor, and the statement it holds, go with it.
        let mut batches = match rows.read(&cursor.take_buffered()) {
            Ok(batches) => batches,
            Err(e) => {
                cursor.close(&mut *self);
                return Err(unreadable(e));
            }
        };
        let Some(schema) = rows.schema().cloned() else {
            cursor.close(&mut *self);
            return Err(teseladb_wire::error::CommandError::new(
                teseladb_wire::error::INTERNAL_ERROR,
                "the statement gave no schema",
            ));
        };
        let mut failure = None;
        while cursor.is_open() {
            match cursor.next_batch(&mut *self) {
                Ok(documents) => match rows.read(&documents) {
                    Ok(more) => batches.extend(more),
                    Err(e) => {
                        failure = Some(unreadable(e));
                        cursor.close(&mut *self);
                    }
                },
                // The failed `getMore` ended the cursor.
                Err(f) => failure = Some(command_error_of(f)),
            }
        }
        let items: Vec<Result<teseladb_columns::array::RecordBatch, _>> =
            batches.into_iter().map(Ok).chain(failure.map(Err)).collect();
        Ok(teseladb_rest::sql::SqlBatches {
            schema,
            batches: Box::new(items.into_iter()),
            operation_time,
        })
    }
}
