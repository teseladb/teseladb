//! `POST /v1/sql` (025 FR-073, FR-074, the contract of the HTTP and Flight SQL ports): the `sql` command of a body, its first batch
//! as `{columns, rows, cursor}` with each row an array in the order of the columns, the next batches of its cursor as
//! `{rows, cursor}`, and the reply in the Arrow stream, in pieces, from the batches the node gives
//! ([`crate::api::Executor::sql_batches`]).

use teseladb_bson::{Document, Value};
use teseladb_columns::array::RecordBatch;
use teseladb_columns::schema::SchemaRef;
use teseladb_wire::commands::sql::SQL;
use teseladb_wire::error::{
    BAD_VALUE, CommandError, FAILED_TO_PARSE, INTERNAL_ERROR, TYPE_MISMATCH,
};

use crate::commands::check_session_fields;
use crate::cursors::public_id;
use crate::media::{ArrowReply, MediaError};

/// The database of the names without one when the body gives none.
pub const DEFAULT_DATABASE: &str = teseladb_names::rel::PRODUCT_LOWER;

/// The fields a body may hold; any other is refused.
pub const BODY_FIELDS: [&str; 7] =
    ["sql", "parameters", "database", "batchSize", "maxTimeMS", "readConcern", "readPreference"];

fn bad(msg: impl Into<String>) -> CommandError {
    CommandError::new(BAD_VALUE, msg)
}

/// Whether `v` is an integer of zero or more.
fn is_count(v: &Value) -> bool {
    match v {
        Value::Int32(n) => *n >= 0,
        Value::Int64(n) => *n >= 0,
        Value::Double(x) => x.is_finite() && x.fract() == 0.0 && *x >= 0.0,
        _ => false,
    }
}

/// The database and the `sql` command of `body`: `sql` first, then `parameters`, `batchSize`, `maxTimeMS`,
/// `readConcern` and `readPreference` (as `$readPreference`), each checked as the contract says.
///
/// # Errors
///
/// `CommandNotSupported` for a field of a session, `FailedToParse` without `sql`, `TypeMismatch` for an `sql` that is
/// not text or `parameters` that are not an array (as the command answers them), `BadValue` for the other fields.
pub fn command(body: &Document) -> Result<(String, Document), CommandError> {
    check_session_fields(body)?;
    let mut command = match body.get("sql") {
        Some(Value::String(text)) => Document::new().with(SQL, text.as_str()),
        Some(_) => {
            return Err(CommandError::new(TYPE_MISMATCH, "sql must be the text of a statement"));
        }
        None => return Err(CommandError::new(FAILED_TO_PARSE, "sql is required")),
    };
    if let Some((k, _)) = body.iter().find(|(k, _)| !BODY_FIELDS.contains(k)) {
        return Err(bad(format!("POST /v1/sql takes no field {k}")));
    }
    let db = match body.get("database") {
        None => DEFAULT_DATABASE.to_owned(),
        Some(Value::String(db)) if !db.is_empty() => db.clone(),
        Some(_) => return Err(bad("database must be a name")),
    };
    match body.get("parameters") {
        None => {}
        Some(v @ Value::Array(_)) => command.push("parameters", v.clone()),
        Some(_) => return Err(CommandError::new(TYPE_MISMATCH, "parameters must be an array")),
    }
    match body.get("batchSize") {
        None => {}
        Some(v) if is_count(v) => command.push("batchSize", v.clone()),
        Some(_) => return Err(bad("batchSize must be an integer of zero or more")),
    }
    if let Some(v) = body.get("maxTimeMS") {
        // The command checks it as it checks it from a driver.
        command.push("maxTimeMS", v.clone());
    }
    for (field, name) in [("readConcern", "readConcern"), ("readPreference", "$readPreference")] {
        match body.get(field) {
            None => {}
            Some(v @ Value::Document(_)) => command.push(name, v.clone()),
            Some(_) => return Err(bad(format!("{field} must be a document"))),
        }
    }
    Ok((db, command))
}

/// The id of the cursor of a reply of the command or of its `getMore`; 0 without one.
fn cursor_id(cursor: Option<&Document>) -> i64 {
    match cursor.and_then(|c| c.get("id")) {
        Some(Value::Int64(id)) => *id,
        Some(Value::Int32(id)) => i64::from(*id),
        _ => 0,
    }
}

/// The rows of batch `key` of `cursor`, each document an array of its values: the command gives a key for each column
/// in their order.
fn rows(cursor: Option<&Document>, key: &str) -> Value {
    let Some(Value::Array(docs)) = cursor.and_then(|c| c.get(key)) else {
        return Value::Array(Vec::new());
    };
    Value::Array(
        docs.iter()
            .map(|row| match row {
                Value::Document(d) => Value::Array(d.iter().map(|(_, v)| v.clone()).collect()),
                other => other.clone(),
            })
            .collect(),
    )
}

/// The public id of a cursor that is still open, `null` once it is exhausted.
fn cursor_value(id: i64) -> Value {
    if id == 0 { Value::Null } else { Value::from(public_id(id)) }
}

/// The answer of `POST /v1/sql` from the reply of the command: `{columns, rows, cursor}`.
#[must_use]
pub fn first_answer(reply: &Document) -> Document {
    let cursor = reply.get("cursor").and_then(Value::as_document);
    let columns = reply.get("columns").cloned().unwrap_or_else(|| Value::Array(Vec::new()));
    Document::new()
        .with("columns", columns)
        .with("rows", rows(cursor, "firstBatch"))
        .with("cursor", cursor_value(cursor_id(cursor)))
}

/// The answer of `GET /v1/cursors/{id}` of a statement's cursor from the reply of its `getMore`: `{rows, cursor}`.
#[must_use]
pub fn next_answer(reply: &Document) -> Document {
    let cursor = reply.get("cursor").and_then(Value::as_document);
    Document::new()
        .with("rows", rows(cursor, "nextBatch"))
        .with("cursor", cursor_value(cursor_id(cursor)))
}

/// The batches of a statement, as the node runs it.
pub type Batches = Box<dyn Iterator<Item = Result<RecordBatch, CommandError>>>;

/// What the node gives for a statement asked for in the Arrow stream.
pub struct SqlBatches {
    /// The schema of its result: the names, made unique, and the types of its columns (`schema-catalog.md`).
    pub schema: SchemaRef,
    /// Its batches as they come; an error stops the reply halfway.
    pub batches: Batches,
    /// The statement's `operationTime` (a BSON `Timestamp`), for `TeselaDB-Operation-Time`.
    pub operation_time: Option<Value>,
}

/// The pieces of the Arrow reply: the schema, a piece for each batch as it comes, and the end marker after the last.
/// After an error nothing more comes, not even the marker, and [`ArrowPieces::failure`] says why.
pub struct ArrowPieces {
    reply: ArrowReply,
    batches: Batches,
    first: Vec<u8>,
    done: bool,
    failure: Option<CommandError>,
}

impl ArrowPieces {
    /// The pieces of a result of `schema` made of `batches`.
    ///
    /// # Errors
    ///
    /// [`MediaError::Arrow`] for a schema the exchange format does not write.
    pub fn new(schema: &SchemaRef, batches: Batches) -> Result<ArrowPieces, MediaError> {
        let mut reply = ArrowReply::start(schema)?;
        let first = reply.take();
        Ok(ArrowPieces { reply, batches, first, done: false, failure: None })
    }

    /// Why the reply stopped halfway, once it did: the server then closes the connection without ending the body.
    #[must_use]
    pub fn failure(&self) -> Option<&CommandError> {
        self.failure.as_ref()
    }

    fn fail(&mut self, error: CommandError) {
        self.reply.fail();
        self.done = true;
        self.failure = Some(error);
    }
}

impl Iterator for ArrowPieces {
    type Item = Vec<u8>;

    fn next(&mut self) -> Option<Vec<u8>> {
        if !self.first.is_empty() {
            return Some(std::mem::take(&mut self.first));
        }
        if self.done {
            return None;
        }
        match self.batches.next() {
            Some(Ok(batch)) => match self.reply.batch(&batch) {
                Ok(()) => Some(self.reply.take()),
                Err(MediaError::Arrow(e)) => {
                    self.fail(CommandError::new(INTERNAL_ERROR, e));
                    None
                }
                Err(e) => {
                    self.fail(CommandError::new(INTERNAL_ERROR, format!("{e:?}")));
                    None
                }
            },
            Some(Err(e)) => {
                self.fail(e);
                None
            }
            None => {
                self.reply.finish();
                self.done = true;
                Some(self.reply.take())
            }
        }
    }
}
