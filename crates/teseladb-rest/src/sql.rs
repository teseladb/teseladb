//! `POST /v1/sql` (036 FR-013): the statement of a body, and its rows as an Arrow stream in pieces.

use std::rc::Rc;

use teseladb_bson::{Document, Value};
use teseladb_columns::array::{
    ArrayRef, BooleanArray, Float64Array, Int64Array, RecordBatch, RecordBatchOptions, StringArray,
};
use teseladb_columns::error::ArrowError;
use teseladb_columns::ipc::{END_OF_STREAM, StreamWriter};
use teseladb_columns::schema::{DataType, Field, Schema, SchemaRef};

use crate::api::Executor;
use crate::error::{BAD_VALUE, CommandError, FAILED_TO_PARSE, INTERNAL_ERROR, TYPE_MISMATCH};
use crate::statement::{Ask, BATCH, Batch, Column, Kind, values};

/// The database of a statement whose body names none.
pub const DEFAULT_DATABASE: &str = teseladb_names::rel::PRODUCT_LOWER;

/// The fields of a body.
pub const BODY_FIELDS: [&str; 5] = ["sql", "parameters", "database", "batchSize", "maxTimeMS"];

/// The rows of a batch in Arrow.
const ARROW_ROWS: usize = 4_096;

fn bad(why: impl Into<String>) -> CommandError {
    CommandError::new(BAD_VALUE, why)
}

/// The integer of zero or more in a field, if it is there.
fn count(body: &Document, field: &str) -> Result<Option<u64>, CommandError> {
    let read = |v: &Value| match v {
        Value::Int32(n) => u64::try_from(*n).ok(),
        Value::Int64(n) => u64::try_from(*n).ok(),
        // What does not fit is any number of rows, or any time.
        Value::Double(x) if x.is_finite() && x.fract() == 0.0 && *x >= 0.0 => Some(*x as u64),
        _ => None,
    };
    let Some(v) = body.get(field) else { return Ok(None) };
    read(v).map(Some).ok_or_else(|| bad(format!("{field} must be an integer of zero or more")))
}

/// The database and the statement of a body.
///
/// # Errors
///
/// `FailedToParse` without `sql`, `TypeMismatch` for an `sql` that is no text or `parameters` that are no array, and
/// `BadValue` for the others.
pub fn statement(body: &Document) -> Result<(String, Ask), CommandError> {
    let text = match body.get("sql") {
        Some(Value::String(text)) => text.clone(),
        Some(_) => {
            return Err(CommandError::new(TYPE_MISMATCH, "sql must be the text of a statement"));
        }
        None => return Err(CommandError::new(FAILED_TO_PARSE, "sql is required")),
    };
    if let Some((k, _)) = body.iter().find(|(k, _)| !BODY_FIELDS.contains(k)) {
        return Err(bad(format!("POST /v1/sql takes no field {k}")));
    }
    let database = match body.get("database") {
        None => DEFAULT_DATABASE.to_owned(),
        Some(Value::String(name)) if !name.is_empty() => name.clone(),
        Some(_) => return Err(bad("database must be a name")),
    };
    let values = match body.get("parameters") {
        None => Vec::new(),
        Some(Value::Array(given)) => values(given)?,
        Some(_) => return Err(CommandError::new(TYPE_MISMATCH, "parameters must be an array")),
    };
    let batch = count(body, "batchSize")?;
    let batch = batch.map_or(BATCH, |n| usize::try_from(n).unwrap_or(usize::MAX));
    // A limit of 0 is none.
    let limit = count(body, "maxTimeMS")?.filter(|n| *n > 0);
    Ok((database, Ask { text, values, batch, limit, read_only: false }))
}

fn schema(batch: &Batch) -> SchemaRef {
    let field = |(name, c): (String, &Column)| {
        let kind = match Kind::of(c.kind) {
            Kind::Boolean => DataType::Boolean,
            Kind::Integer => DataType::Int64,
            Kind::Float => DataType::Float64,
            Kind::Text => DataType::Utf8,
        };
        Field::new(name, kind, true)
    };
    let fields = batch.names().into_iter().zip(&batch.columns).map(field);
    Rc::new(Schema::new(fields.collect::<Vec<_>>()))
}

/// The rows of a batch in Arrow.
fn in_arrow(schema: &SchemaRef, batch: &Batch) -> Result<RecordBatch, ArrowError> {
    let column = |(at, c): (usize, &Column)| -> ArrayRef {
        let texts = batch.rows.iter().map(|row| {
            let text = row.get(at)?.as_deref()?;
            Some(String::from_utf8_lossy(text))
        });
        match Kind::of(c.kind) {
            Kind::Boolean => Rc::new(texts.map(|t| t.map(|t| t == "t")).collect::<BooleanArray>()),
            Kind::Integer => Rc::new(texts.map(|t| t?.parse().ok()).collect::<Int64Array>()),
            Kind::Float => Rc::new(texts.map(|t| t?.parse().ok()).collect::<Float64Array>()),
            Kind::Text => {
                Rc::new(texts.map(|t| t.map(|t| t.into_owned())).collect::<StringArray>())
            }
        }
    };
    let columns = batch.columns.iter().enumerate().map(column).collect();
    let options = RecordBatchOptions::new().with_row_count(Some(batch.rows.len()));
    RecordBatch::try_new_with_options(schema.clone(), columns, &options)
}

/// The rows of a statement as an Arrow stream, in pieces: the schema with the first rows, the next rows as they are read,
/// and the end marker after the last. An error halfway ends it without the marker, so its client sees a stream that was cut.
/// It goes from thread to thread with the answer it belongs to.
pub struct ArrowRows {
    columns: Vec<Column>,
    /// The piece that waits to go.
    piece: Vec<u8>,
    /// The cursor of the rows left, or 0.
    cursor: i64,
    is_over: bool,
}

/// A piece of a stream: the rows of a batch, after the schema if it is the first.
fn piece(batch: &Batch, is_first: bool) -> Result<Vec<u8>, CommandError> {
    let written = || {
        let (schema, mut out) = (schema(batch), Vec::new());
        let mut writer = StreamWriter::try_new(schema.clone(), &mut out)?;
        if !is_first {
            out.clear();
        }
        if !batch.rows.is_empty() {
            writer.write(&in_arrow(&schema, batch)?, &mut out)?;
        }
        Ok(out)
    };
    written().map_err(|why: ArrowError| {
        CommandError::new(INTERNAL_ERROR, format!("the rows do not write as Arrow: {why}"))
    })
}

impl ArrowRows {
    /// Runs a statement for its rows in Arrow.
    ///
    /// # Errors
    ///
    /// The one of the statement, or rows that do not write.
    pub fn start<E: Executor + ?Sized>(
        exec: &mut E,
        database: &str,
        ask: Ask,
    ) -> Result<ArrowRows, CommandError> {
        let batch = exec.run(database, Ask { batch: ARROW_ROWS, ..ask })?;
        let first = piece(&batch, true);
        if first.is_err() && batch.cursor != 0 {
            let _ = exec.kill(batch.cursor);
        }
        let (columns, cursor) = (batch.columns, batch.cursor);
        first.map(|piece| ArrowRows { columns, piece, cursor, is_over: false })
    }

    /// The next piece, or `None` after the last.
    ///
    /// # Errors
    ///
    /// Why the stream is cut here.
    pub fn next<E: Executor + ?Sized>(
        &mut self,
        exec: &mut E,
    ) -> Result<Option<Vec<u8>>, CommandError> {
        loop {
            if !self.piece.is_empty() {
                return Ok(Some(std::mem::take(&mut self.piece)));
            }
            if self.is_over {
                return Ok(None);
            }
            if self.cursor == 0 {
                self.is_over = true;
                return Ok(Some(END_OF_STREAM.to_vec()));
            }
            let read = exec.next(self.cursor, ARROW_ROWS);
            let written = match read {
                Ok(batch) => {
                    self.cursor = batch.cursor;
                    piece(&Batch { columns: self.columns.clone(), ..batch }, false)
                }
                Err(e) => {
                    self.cursor = 0;
                    Err(e)
                }
            };
            match written {
                Ok(piece) => self.piece = piece,
                Err(e) => {
                    self.leave(exec);
                    return Err(e);
                }
            }
        }
    }

    /// Nobody reads the rows left.
    pub fn leave<E: Executor + ?Sized>(&mut self, exec: &mut E) {
        self.is_over = true;
        self.piece.clear();
        let cursor = std::mem::take(&mut self.cursor);
        if cursor != 0 {
            // It may be over already.
            let _ = exec.kill(cursor);
        }
    }
}
