//! A request from its route to its answer (036 FR-013), with whoever has the sessions of SQL as an [`Executor`].

use teseladb_bson::{Document, Value};
use teseladb_http::http1::Request;
use teseladb_http::server::Response;

use crate::error::{BAD_VALUE, CommandError};
use crate::media::{
    ARROW_STREAM, Format, MediaError, decode, encode, request_format, response_format, wants_arrow,
};
use crate::problem::{PROBLEM_JSON, http_problem, problem};
use crate::routes::{Miss, Op, find, query_params};
use crate::sql::{self, ArrowRows};
use crate::statement::{Ask, Batch, NEXT_BATCH, no_cursor};
use crate::{cursors, openapi};

/// What runs the statements of a request, as the role that sent it.
pub trait Executor {
    /// Runs a statement in a database: its first rows, and the number of its cursor if more are left.
    ///
    /// # Errors
    ///
    /// The one of the statement, or of the node.
    fn run(&mut self, database: &str, ask: Ask) -> Result<Batch, CommandError>;
    /// The next rows of a cursor of this node, `rows` at most.
    ///
    /// # Errors
    ///
    /// The one of the statement, or that this role has no such cursor.
    fn next(&mut self, id: i64, rows: usize) -> Result<Batch, CommandError>;
    /// Leaves a cursor of this node, and its statement with it.
    ///
    /// # Errors
    ///
    /// This role has no such cursor.
    fn kill(&mut self, id: i64) -> Result<(), CommandError>;
    /// The number of this node, which is in those of the cursors it opens.
    fn node(&self) -> u64;
    /// The answer of another node to a request about a cursor of it; `None` when it does not answer.
    fn forward(&mut self, node: u64, request: &Request) -> Option<Response>;
}

/// The answer to a request.
pub enum Answer {
    /// Whole.
    Whole(Response),
    /// The status and the fields, and the rows in Arrow, which go as the statement gives them.
    Rows(Response, Box<ArrowRows>),
}

impl Answer {
    /// Its status.
    #[must_use]
    pub fn status(&self) -> u16 {
        match self {
            Answer::Whole(r) | Answer::Rows(r, _) => r.status,
        }
    }
}

/// Field `name` of `req`, case-insensitively.
#[must_use]
pub fn header<'a>(req: &'a Request, name: &str) -> Option<&'a str> {
    req.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
}

fn response(status: u16, doc: &Document, format: Format, media_type: &str) -> Response {
    match encode(doc, format) {
        Ok(body) => Response {
            status,
            headers: vec![("Content-Type".to_owned(), media_type.to_owned())],
            body,
        },
        Err(_) => Response::problem(500),
    }
}

fn http_error(status: u16) -> Response {
    response(status, &http_problem(status), Format::Relaxed, PROBLEM_JSON)
}

/// The problem of an error, in JSON unless the client asked for BSON.
pub fn error_response(e: &CommandError, format: Format) -> Response {
    let (status, d) = problem(e);
    match format {
        Format::Bson => response(status, &d, format, format.media_type()),
        Format::Relaxed | Format::Canonical => response(status, &d, Format::Relaxed, PROBLEM_JSON),
    }
}

fn media_error(e: &MediaError) -> Response {
    match e {
        MediaError::BadBody(why) => {
            error_response(&CommandError::new(BAD_VALUE, why.as_str()), Format::Relaxed)
        }
        other => http_error(other.status()),
    }
}

fn answered(done: Result<Document, CommandError>, format: Format) -> Response {
    match done {
        Ok(d) => response(200, &d, format, format.media_type()),
        Err(e) => error_response(&e, format),
    }
}

/// The answer to `req`.
pub fn handle<E: Executor + ?Sized>(req: &Request, exec: &mut E) -> Answer {
    let (path, query) = req.target.split_once('?').unwrap_or((req.target.as_str(), ""));
    let (route, id) = match find(&req.method, path) {
        Ok(found) => found,
        Err(Miss::NotFound) => return Answer::Whole(http_error(404)),
        Err(Miss::Method(routes)) => {
            let mut r = http_error(405);
            let allow: Vec<&str> = routes.iter().map(|r| r.method).collect();
            r.headers.push(("Allow".to_owned(), allow.join(", ")));
            return Answer::Whole(r);
        }
    };
    let accept = header(req, "Accept");
    if route.op == Op::Sql && wants_arrow(accept) {
        return in_arrow(req, exec);
    }
    let format = match response_format(accept) {
        Ok(format) => format,
        Err(e) => return Answer::Whole(media_error(&e)),
    };
    Answer::Whole(match route.op {
        Op::Sql => match read_body(req) {
            Ok(body) => answered(run(&body, exec), format),
            Err(e) => media_error(&e),
        },
        Op::NextRows | Op::CloseCursor => of_cursor(req, (route.op, &id, query), exec, format),
        Op::OpenApi => {
            let body = openapi::document().into_bytes();
            let headers = vec![("Content-Type".to_owned(), "application/json".to_owned())];
            Response { status: 200, headers, body }
        }
    })
}

/// The body of `req`, an empty document without one.
fn read_body(req: &Request) -> Result<Document, MediaError> {
    if req.body.is_empty() {
        return Ok(Document::new());
    }
    decode(&req.body, request_format(header(req, "Content-Type"))?)
}

fn run<E: Executor + ?Sized>(body: &Document, exec: &mut E) -> Result<Document, CommandError> {
    let (database, ask) = sql::statement(body)?;
    let batch = exec.run(&database, ask)?;
    let column = |(name, c): (String, &crate::statement::Column)| {
        Value::Document(Document::new().with("name", name).with("type", c.type_name.as_str()))
    };
    let columns: Vec<Value> = batch.names().into_iter().zip(&batch.columns).map(column).collect();
    Ok(rows(Document::new().with("columns", columns), &batch))
}

/// `answer` with the rows of a batch, each one an array in the order of the columns, and the cursor of those left.
fn rows(answer: Document, batch: &Batch) -> Document {
    let rows: Vec<Value> = batch.values().into_iter().map(Value::Array).collect();
    answer.with("rows", rows).with("cursor", cursor(batch.cursor))
}

fn cursor(id: i64) -> Value {
    cursors::public_id(id).map_or(Value::Null, Value::from)
}

fn in_arrow<E: Executor + ?Sized>(req: &Request, exec: &mut E) -> Answer {
    let started = read_body(req).map_err(|e| media_error(&e)).and_then(|body| {
        let started = sql::statement(&body)
            .and_then(|(database, ask)| ArrowRows::start(exec, &database, ask));
        started.map_err(|e| error_response(&e, Format::Relaxed))
    });
    match started {
        Ok(rows) => {
            let headers = vec![
                ("Content-Type".to_owned(), ARROW_STREAM.to_owned()),
                ("Cache-Control".to_owned(), "no-store".to_owned()),
            ];
            Answer::Rows(Response { status: 200, headers, body: Vec::new() }, Box::new(rows))
        }
        Err(r) => Answer::Whole(r),
    }
}

/// How many rows the query of a request for the next ones asks for.
fn next_batch(query: &str) -> Result<usize, CommandError> {
    let bad = |text: String| CommandError::new(BAD_VALUE, text);
    let mut rows = NEXT_BATCH;
    for (name, value) in query_params(query).map_err(|p| bad(format!("{p} does not read")))? {
        if name != "batchSize" {
            return Err(bad(format!("GET /v1/cursors takes no parameter {name}")));
        }
        let given = value.parse::<u64>();
        let given = given.map_err(|_| bad(format!("{name} must be an integer of zero or more")))?;
        // None asked for is as many as there are.
        rows = usize::try_from(given).ok().filter(|n| *n > 0).unwrap_or(NEXT_BATCH);
    }
    Ok(rows)
}

fn of_cursor<E: Executor + ?Sized>(
    req: &Request,
    (op, text, query): (Op, &str, &str),
    exec: &mut E,
    format: Format,
) -> Response {
    let mut read = || {
        let (node, id) = cursors::parse_id(text)?;
        if node != exec.node() {
            return exec.forward(node, req).ok_or_else(|| no_cursor(text)).map(Err);
        }
        if op == Op::CloseCursor {
            return exec.kill(id).map(|()| Ok(Document::new().with("cursor", Value::Null)));
        }
        let batch = exec.next(id, next_batch(query)?)?;
        Ok(Ok(rows(Document::new(), &batch)))
    };
    match read() {
        Ok(Err(of_another)) => of_another,
        Ok(Ok(done)) => answered(Ok(done), format),
        Err(e) => answered(Err(e), format),
    }
}
