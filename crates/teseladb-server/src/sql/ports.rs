//! What the ports of the SQL share (025 FR-070, FR-073, FR-076, FR-077): a statement that arrives by the port of the
//! BI tools, by `POST /v1/sql` or by Flight SQL runs as the `sql` command of the drivers' port, through the node's
//! executor of the wire protocol ([`teseladb_rest::api::Executor`]) with the connection's user. So the three ports
//! share with the drivers' one its authorization, the sessions of `teseladb-sql` (by the `lsid` each port gives its
//! connection), its cursors, the tenant's limits and its errors (FR-079), and none of them runs a statement its own way.
//!
//! This module turns the command's reply into what each port speaks: the columns and the BSON rows into the values of
//! the BI protocol ([`bi_value`]) and into Arrow batches ([`arrow_batch`]), and a failed reply into a SQLSTATE
//! ([`Failure::sqlstate`]) or a status of gRPC ([`Failure::grpc`]).

mod arrow;
mod bi;

use std::collections::VecDeque;
use std::rc::Rc;

use teseladb_bson::{Decimal, Decimal128, Document, RawDoc, Value};
use teseladb_columns::array::{
    ArrayRef, BinaryArray, BooleanArray, Date32Array, Decimal128Array, FixedSizeBinaryArray,
    Float64Array, Int64Array, RecordBatch, RecordBatchOptions, StringArray,
    TimestampMicrosecondArray,
};
use teseladb_columns::datatypes::{DataType, Field, Schema, SchemaRef, TimeUnit};
use teseladb_http::grpc::Code;
use teseladb_rest::api::Executor;
use teseladb_sqlwire::types::{ColumnType, Value as BiValue};

pub use arrow::{arrow_batch, arrow_type, columns_schema};
#[cfg(test)]
use bi::decimal_text;
pub use bi::{bi_type, bi_value, bi_value_of, bson_param};

/// The database of the names without one when a connection names none: `admin`, where no table of a user lives, so
/// an unqualified name of such a connection is not found.
pub const NO_DATABASE: &str = "admin";
/// The collection the cursors of statements go under, after their database.
pub const CURSOR_COLLECTION: &str = teseladb_wire::commands::sql::CURSOR_COLLECTION;
/// The rows each `getMore` of a port asks for.
pub const NEXT_BATCH: i64 = 1_024;
const MS_PER_DAY: i64 = 86_400_000;

/// A column of a statement's answer, as the command gives it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Column {
    /// Its name, made unique by the command (`_2`, `_3`…).
    pub name: String,
    /// The text of its type, as the command gives it (`Int64`, `Decimal128(15, 2)`).
    pub type_text: String,
}

impl Column {
    /// Its type, read from its text; a text that does not read is taken as text.
    #[must_use]
    pub fn data_type(&self) -> DataType {
        self.type_text.parse().unwrap_or(DataType::Utf8)
    }
}

/// Why a statement failed: the command's error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    /// Its code.
    pub code: i32,
    /// Its message.
    pub message: String,
    /// The SQLSTATE the command gave with it, if any.
    pub sql_state: Option<String>,
    /// Its labels (`RetryableError`).
    pub labels: Vec<String>,
}

/// The codes of the errors of `contracts/sql-command.md` this module tells apart.
mod code {
    pub const BAD_VALUE: i32 = 2;
    pub const FAILED_TO_PARSE: i32 = 9;
    pub const UNAUTHORIZED: i32 = 13;
    pub const TYPE_MISMATCH: i32 = 14;
    pub const AUTHENTICATION_FAILED: i32 = 18;
    pub const NAMESPACE_NOT_FOUND: i32 = 26;
    pub const CURSOR_NOT_FOUND: i32 = 43;
    pub const MAX_TIME_MS_EXPIRED: i32 = 50;
    pub const COMMAND_NOT_FOUND: i32 = 59;
    pub const COMMAND_NOT_SUPPORTED: i32 = 115;
    pub const EXCEEDED_MEMORY_LIMIT: i32 = 146;
    pub const SNAPSHOT_TOO_OLD: i32 = 239;
    pub const NOT_IN_TRANSACTION: i32 = 263;
    pub const DATA_CORRUPTION: i32 = 347;
    pub const RATE_LIMIT: i32 = 462;
    pub const BSON_TOO_LARGE: i32 = 10_334;
    pub const INTERRUPTED: i32 = 11_601;
    pub const OUT_OF_DISK: i32 = 14_031;
}

/// The SQLSTATEs of `contracts/sql-command.md` that the command may name in `sqlState`, kept as static texts.
const KNOWN_STATES: [&str; 22] = [
    "42601", "54001", "42P01", "42703", "42804", "22012", "22003", "0A000", "42501", "25001",
    "57014", "72000", "54000", "53200", "53100", "53300", "40001", "XX001", "28P01", "22023",
    "22000", "XX000",
];
/// The label of an error worth retrying.
const RETRYABLE: &str = "RetryableError";

impl Failure {
    /// The failure of `reply`, or `None` when it has `ok: 1`.
    #[must_use]
    pub fn of(reply: &Document) -> Option<Failure> {
        if is_ok(reply) {
            return None;
        }
        let code = match reply.get("code") {
            Some(Value::Int32(c)) => *c,
            Some(Value::Int64(c)) => i32::try_from(*c).unwrap_or(0),
            Some(Value::Double(c)) => *c as i32,
            _ => 0,
        };
        let text = |k: &str| match reply.get(k) {
            Some(Value::String(s)) => Some(s.clone()),
            _ => None,
        };
        let labels = match reply.get("errorLabels") {
            Some(Value::Array(l)) => l
                .iter()
                .filter_map(|v| match v {
                    Value::String(s) => Some(s.clone()),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        };
        Some(Failure {
            code,
            message: text("errmsg").unwrap_or_default(),
            sql_state: text("sqlState"),
            labels,
        })
    }

    /// Whether it is an error worth retrying as a conflict (`RetryableError`): a tenant past its limits carries that
    /// label too, for the drivers' backpressure, but the ports answer it as a limit (53300, `RESOURCE_EXHAUSTED`).
    fn is_retryable_conflict(&self) -> bool {
        self.code != code::RATE_LIMIT && self.labels.iter().any(|l| l == RETRYABLE)
    }

    /// The SQLSTATE the port of the BI tools gives it (`contracts/sql-command.md`, "Errores"): the one the command
    /// named, else the one of its code.
    #[must_use]
    pub fn sqlstate(&self) -> &'static str {
        if let Some(named) = self.sql_state.as_deref()
            && let Some(known) = KNOWN_STATES.iter().find(|s| **s == named)
        {
            return known;
        }
        if self.is_retryable_conflict() {
            return "40001";
        }
        match self.code {
            code::FAILED_TO_PARSE if self.message.contains("nest") => "54001",
            code::FAILED_TO_PARSE => "42601",
            code::NAMESPACE_NOT_FOUND => "42P01",
            code::BAD_VALUE if self.message.contains("ivision by zero") => "22012",
            code::BAD_VALUE if self.message.contains("verflow") => "22003",
            code::BAD_VALUE if self.message.contains("olumn") || self.message.contains("field") => {
                "42703"
            }
            code::BAD_VALUE => "22023",
            code::TYPE_MISMATCH => "42804",
            code::COMMAND_NOT_SUPPORTED | code::COMMAND_NOT_FOUND => "0A000",
            code::UNAUTHORIZED => "42501",
            code::AUTHENTICATION_FAILED => "28P01",
            code::NOT_IN_TRANSACTION => "25001",
            code::MAX_TIME_MS_EXPIRED | code::INTERRUPTED => "57014",
            code::SNAPSHOT_TOO_OLD => "72000",
            code::BSON_TOO_LARGE => "54000",
            code::EXCEEDED_MEMORY_LIMIT => "53200",
            code::OUT_OF_DISK => "53100",
            code::RATE_LIMIT => "53300",
            code::DATA_CORRUPTION => "XX001",
            _ => "XX000",
        }
    }

    /// The status of gRPC Flight SQL gives it (the contract of the HTTP and Flight SQL ports).
    #[must_use]
    pub fn grpc(&self) -> Code {
        if self.is_retryable_conflict() {
            return Code::Unavailable;
        }
        match self.code {
            code::FAILED_TO_PARSE | code::BAD_VALUE | code::TYPE_MISMATCH => Code::InvalidArgument,
            code::NAMESPACE_NOT_FOUND | code::CURSOR_NOT_FOUND => Code::NotFound,
            code::UNAUTHORIZED => Code::PermissionDenied,
            code::AUTHENTICATION_FAILED => Code::Unauthenticated,
            code::MAX_TIME_MS_EXPIRED => Code::DeadlineExceeded,
            code::INTERRUPTED => Code::Cancelled,
            code::RATE_LIMIT
            | code::EXCEEDED_MEMORY_LIMIT
            | code::OUT_OF_DISK
            | code::BSON_TOO_LARGE => Code::ResourceExhausted,
            code::COMMAND_NOT_SUPPORTED | code::COMMAND_NOT_FOUND | code::NOT_IN_TRANSACTION => {
                Code::Unimplemented
            }
            code::DATA_CORRUPTION => Code::DataLoss,
            _ => Code::Internal,
        }
    }
}

fn is_ok(reply: &Document) -> bool {
    match reply.get("ok") {
        Some(Value::Double(x)) => *x == 1.0,
        Some(Value::Int32(x)) => *x == 1,
        Some(Value::Int64(x)) => *x == 1,
        Some(Value::Boolean(b)) => *b,
        _ => false,
    }
}

/// The `sql` command of a port: the text, the values of `$1`, `$2`…, the rows of the first batch and the logical
/// session of the port's connection, whose variables `SET` and `SHOW` change and read (FR-077).
#[must_use]
pub fn command(
    text: &str,
    parameters: Vec<Value>,
    first_batch: Option<i64>,
    lsid: Option<[u8; 16]>,
) -> Document {
    let mut c = Document::new().with("sql", text);
    if !parameters.is_empty() {
        c.push("parameters", Value::Array(parameters));
    }
    if let Some(b) = first_batch {
        c.push("batchSize", b);
    }
    if let Some(id) = lsid {
        let id = Value::Binary { subtype: 4, bytes: id.to_vec() };
        c.push("lsid", Document::new().with("id", id));
    }
    c
}

/// A statement that ran: its columns and the cursor of its rows.
#[derive(Debug)]
pub struct Started {
    /// The columns, in order.
    pub columns: Vec<Column>,
    /// The rows.
    pub cursor: Cursor,
}

/// The rows of a statement: those of the batch in hand, then those of each `getMore`.
#[derive(Debug)]
pub struct Cursor {
    db: String,
    id: i64,
    buffered: VecDeque<Value>,
    batch: i64,
    /// The `maxTimeMS` of the next `getMore`: the time the statement has left, when it has a limit.
    max_time_ms: Option<u64>,
    /// The logical session the cursor was opened in (`lsid`), which its `getMore` and `killCursors` name.
    lsid: Option<Document>,
}

/// The cursor's id and batch of `reply` (`firstBatch` or `nextBatch`).
fn cursor_of(reply: &Document, field: &str) -> (i64, Vec<Value>) {
    let Some(Value::Document(cursor)) = reply.get("cursor") else { return (0, Vec::new()) };
    let id = match cursor.get("id") {
        Some(Value::Int64(id)) => *id,
        Some(Value::Int32(id)) => i64::from(*id),
        _ => 0,
    };
    let rows = match cursor.get(field) {
        Some(Value::Array(rows)) => rows.clone(),
        _ => Vec::new(),
    };
    (id, rows)
}

/// The columns of the reply of the `sql` command.
fn columns_of(reply: &Document) -> Vec<Column> {
    let Some(Value::Array(columns)) = reply.get("columns") else { return Vec::new() };
    columns
        .iter()
        .filter_map(Value::as_document)
        .map(|c| {
            let text = |k: &str| match c.get(k) {
                Some(Value::String(s)) => s.clone(),
                _ => String::new(),
            };
            Column { name: text("name"), type_text: text("type") }
        })
        .collect()
}

/// Runs `command` (made with [`command`]) on database `db` with `exec`'s user. A command run in a logical session
/// opens its cursor in that session, and the cursor's `getMore` and `killCursors` carry it: without it the node
/// refuses them (the cursor belongs to a session the request does not name).
///
/// # Errors
///
/// The command's failure.
pub fn start(exec: &mut dyn Executor, db: &str, command: Document) -> Result<Started, Failure> {
    let lsid = match command.get("lsid") {
        Some(Value::Document(lsid)) => Some(lsid.clone()),
        _ => None,
    };
    let reply = exec.run(db, command);
    started(db, &reply).map(|s| Started { cursor: s.cursor.in_session(lsid), ..s })
}

/// What the reply of the `sql` command on database `db` gave.
///
/// # Errors
///
/// The command's failure.
pub fn started(db: &str, reply: &Document) -> Result<Started, Failure> {
    if let Some(f) = Failure::of(reply) {
        return Err(f);
    }
    let (id, rows) = cursor_of(reply, "firstBatch");
    let cursor = Cursor::new(db, id, rows);
    Ok(Started { columns: columns_of(reply), cursor })
}

impl Cursor {
    /// A cursor of the rows of `batch` and then of cursor `id` of database `db`.
    #[must_use]
    pub fn new(db: &str, id: i64, batch: Vec<Value>) -> Cursor {
        Cursor {
            db: db.to_owned(),
            id,
            buffered: batch.into(),
            batch: NEXT_BATCH,
            max_time_ms: None,
            lsid: None,
        }
    }

    /// The cursor, opened in logical session `lsid` (`None`: in none).
    #[must_use]
    pub fn in_session(self, lsid: Option<Document>) -> Cursor {
        Cursor { lsid, ..self }
    }

    /// `request` naming the cursor's logical session, if it has one.
    fn named(&self, request: Document) -> Document {
        match &self.lsid {
            Some(lsid) => request.with("lsid", lsid.clone()),
            None => request,
        }
    }

    /// The time, in milliseconds, the statement has left for its next `getMore`; `None` for no limit.
    pub fn set_max_time_ms(&mut self, ms: Option<u64>) {
        self.max_time_ms = ms;
    }

    /// The cursor, asking for `batch` documents in each `getMore`.
    #[must_use]
    pub fn with_batch(self, batch: i64) -> Cursor {
        Cursor { batch, ..self }
    }

    /// The first document in hand, left there.
    #[must_use]
    pub fn first_buffered(&self) -> Option<&Document> {
        self.buffered.front().and_then(Value::as_document)
    }

    /// Whether rows may still come from the node.
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.id != 0
    }

    /// The rows in hand, taken, without asking the node for more.
    pub fn take_buffered(&mut self) -> Vec<Document> {
        self.buffered
            .drain(..)
            .filter_map(|v| match v {
                Value::Document(d) => Some(d),
                _ => None,
            })
            .collect()
    }

    /// The cursor's public id on the node (0 once it ended).
    #[must_use]
    pub fn id(&self) -> i64 {
        self.id
    }

    /// The next row, asking the node for the next batch when the one in hand ended; `None` at the end.
    pub fn next_row(&mut self, exec: &mut dyn Executor) -> Option<Result<Document, Failure>> {
        loop {
            match self.buffered.pop_front() {
                Some(Value::Document(d)) => return Some(Ok(d)),
                Some(_) => continue,
                None => {}
            }
            if self.id == 0 {
                return None;
            }
            match self.more(exec) {
                Ok(()) => {}
                Err(f) => return Some(Err(f)),
            }
        }
    }

    /// The next batch of the node, in hand; an empty batch at the end.
    ///
    /// # Errors
    ///
    /// The failure of the `getMore`, which ends the cursor.
    pub fn next_batch(&mut self, exec: &mut dyn Executor) -> Result<Vec<Document>, Failure> {
        if self.buffered.is_empty() && self.id != 0 {
            self.more(exec)?;
        }
        Ok(self.take_buffered())
    }

    fn more(&mut self, exec: &mut dyn Executor) -> Result<(), Failure> {
        let mut get_more = Document::new()
            .with("getMore", self.id)
            .with("collection", CURSOR_COLLECTION)
            .with("batchSize", self.batch);
        if let Some(ms) = self.max_time_ms {
            get_more.push("maxTimeMS", i64::try_from(ms.max(1)).unwrap_or(i64::MAX));
        }
        let reply = exec.run(&self.db, self.named(get_more));
        if let Some(f) = Failure::of(&reply) {
            self.id = 0;
            return Err(f);
        }
        let (id, rows) = cursor_of(&reply, "nextBatch");
        self.id = id;
        self.buffered = rows.into();
        Ok(())
    }

    /// Ends the cursor on the node if it is still open (`killCursors`), and drops the rows in hand.
    pub fn close(&mut self, exec: &mut dyn Executor) {
        self.buffered.clear();
        if self.id != 0 {
            let kill = Document::new()
                .with("killCursors", CURSOR_COLLECTION)
                .with("cursors", Value::Array(vec![Value::Int64(self.id)]));
            // A cursor the kill did not end ends at the cursors' idle timeout; the log says why it stayed.
            let reply = exec.run(&self.db, self.named(kill));
            if !is_ok(&reply) {
                let why = match reply.get("errmsg") {
                    Some(Value::String(m)) => m.clone(),
                    _ => "no message".to_owned(),
                };
                crate::log::defer_failure(
                    crate::log::Level::Warn,
                    "The cursor of a statement of a SQL port was not killed",
                    &why,
                );
            }
            self.id = 0;
        }
    }
}

/// The documents each `getMore` of a cursor asked for as Arrow takes: each carries the messages of a batch of the
/// statement, at most 8 MiB, under the 16 MiB of an answer.
pub const ARROW_NEXT_BATCH: i64 = 2;
/// The documents of the first batch of a cursor asked for as Arrow: the schema's message and the first batch's.
pub const ARROW_FIRST_BATCH: i64 = 2;

/// The `sql` command of a port that reads the statement's batches as the messages of the Arrow stream (FR-074,
/// FR-076): [`command`] with `arrow: true`, whose cursor gives the schema's message and then the messages of each
/// batch as the statement makes them, with its types and the unique names of `columns`.
#[must_use]
pub fn arrow_command(
    text: &str,
    parameters: Vec<Value>,
    first_batch: Option<i64>,
    lsid: Option<[u8; 16]>,
) -> Document {
    command(text, parameters, first_batch, lsid)
        .with(teseladb_wire::commands::sql::ARROW_FIELD, true)
}

/// The bytes of the Arrow messages of `documents`, a cursor's batch asked for as Arrow, joined as the stream has them.
#[must_use]
pub fn arrow_bytes(documents: &[Document]) -> Vec<u8> {
    let mut out = Vec::new();
    for d in documents {
        if let Some(bytes) = teseladb_wire::commands::sql::arrow_bytes(d) {
            out.extend_from_slice(bytes);
        }
    }
    out
}

/// A reader of the Arrow messages of a cursor: the schema, then each batch as it was made.
#[derive(Default)]
pub struct ArrowRows {
    reader: teseladb_columns::ipc::StreamReader,
    schema: Option<SchemaRef>,
}

impl std::fmt::Debug for ArrowRows {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ArrowRows").field("schema", &self.schema).finish_non_exhaustive()
    }
}

impl ArrowRows {
    /// The batches of `documents`, after the schema's message when it comes first.
    ///
    /// # Errors
    ///
    /// The reader's error for messages that do not read.
    pub fn read(
        &mut self,
        documents: &[Document],
    ) -> Result<Vec<RecordBatch>, teseladb_columns::error::ArrowError> {
        use teseladb_columns::ipc::StreamItem;
        self.reader.push(&arrow_bytes(documents));
        let mut batches = Vec::new();
        while let Some(item) = self.reader.next_item()? {
            match item {
                StreamItem::Schema(schema) => self.schema = Some(schema),
                StreamItem::Batch(batch) => batches.push(batch),
                StreamItem::End => break,
            }
        }
        Ok(batches)
    }

    /// The schema, once its message was read.
    #[must_use]
    pub fn schema(&self) -> Option<&SchemaRef> {
        self.schema.as_ref()
    }
}

/// The schema of a cursor asked for as Arrow, from the message its first document carries.
///
/// # Errors
///
/// The reader's error, or an empty schema's absence when the cursor has no document.
pub fn arrow_schema_of(cursor: &Cursor) -> Result<SchemaRef, teseladb_columns::error::ArrowError> {
    let mut rows = ArrowRows::default();
    if let Some(first) = cursor.first_buffered() {
        rows.read(std::slice::from_ref(first))?;
    }
    rows.schema.ok_or_else(|| {
        teseladb_columns::error::ArrowError::IpcError("the cursor gave no schema".to_owned())
    })
}

/// The values of a row in the order of `columns`: the command writes a key per column, in their order.
#[must_use]
pub fn row_values<'a>(row: &'a Document, columns: &[Column]) -> Vec<&'a Value> {
    const NULL: &Value = &Value::Null;
    columns.iter().map(|c| row.get(&c.name).unwrap_or(NULL)).collect()
}

/// The highest `$n` of a statement's text outside its quotes and comments: how many parameters it takes.
#[must_use]
pub fn parameter_count(text: &str) -> usize {
    let b = text.as_bytes();
    let (mut i, mut most) = (0, 0usize);
    while i < b.len() {
        match b[i] {
            q @ (b'\'' | b'"') => {
                i += 1;
                while i < b.len() && b[i] != q {
                    i += 1;
                }
            }
            b'-' if b.get(i + 1) == Some(&b'-') => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') {
                    i += 1;
                }
                i += 1;
            }
            b'$' => {
                let start = i + 1;
                let mut end = start;
                while end < b.len() && b[end].is_ascii_digit() {
                    end += 1;
                }
                if let Some(n) = text.get(start..end).and_then(|d| d.parse::<usize>().ok()) {
                    most = most.max(n);
                }
                i = end.max(i + 1) - 1;
            }
            _ => {}
        }
        i += 1;
    }
    most
}

/// The text of a statement without its trailing `;` and blanks.
#[must_use]
pub fn trimmed(text: &str) -> &str {
    text.trim_end_matches(|c: char| c == ';' || c.is_whitespace())
}

/// Whether the statement gives rows of a query: its first word, past blanks, comments and `(`, is `SELECT`, `WITH`,
/// `VALUES` or `TABLE`.
#[must_use]
pub fn is_query(text: &str) -> bool {
    let mut rest = text;
    loop {
        rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == '(');
        if let Some(after) = rest.strip_prefix("--") {
            rest = after.split_once('\n').map_or("", |(_, r)| r);
        } else if let Some(after) = rest.strip_prefix("/*") {
            rest = after.split_once("*/").map_or("", |(_, r)| r);
        } else {
            break;
        }
    }
    let word: String = rest.chars().take_while(char::is_ascii_alphabetic).collect();
    ["select", "with", "values", "table"].iter().any(|w| word.eq_ignore_ascii_case(w))
}

/// A statement that gives the columns of query `text` and no row, so that a port can describe a query without
/// running it: the planner makes a limit of zero rows an empty relation with the query's schema.
#[must_use]
pub fn describe_text(text: &str) -> String {
    format!("SELECT * FROM (\n{}\n) AS described LIMIT 0", trimmed(text))
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;
    use teseladb_columns::array::Array;

    fn col(name: &str, ty: &str) -> Column {
        Column { name: name.to_owned(), type_text: ty.to_owned() }
    }

    #[test]
    fn times_and_durations_are_announced_with_their_protocol_types_in_microseconds() {
        let time_ns = col("t", "Time64(Nanosecond)").data_type();
        assert_eq!(bi_type(&time_ns), ColumnType::Time);
        assert_eq!(bi_type(&col("t", "Time32(Second)").data_type()), ColumnType::Time);
        let duration_ms = col("d", "Duration(Millisecond)").data_type();
        assert_eq!(bi_type(&duration_ms), ColumnType::Interval);
        // The command writes these scalars as the text of their count.
        let noon = Value::String("43200000000000".into());
        assert_eq!(bi_value_of(&noon, &time_ns, &ColumnType::Time), BiValue::Time(43_200_000_000));
        let secs = col("t", "Time32(Second)").data_type();
        assert_eq!(
            bi_value_of(&Value::Int64(60), &secs, &ColumnType::Time),
            BiValue::Time(60_000_000)
        );
        assert_eq!(
            bi_value_of(&Value::String("1500".into()), &duration_ms, &ColumnType::Interval),
            BiValue::Interval { months: 0, days: 0, micros: 1_500_000 }
        );
        // Not a count: NULL (DV-111).
        let wrong = Value::String("soon".into());
        assert_eq!(bi_value_of(&wrong, &time_ns, &ColumnType::Time), BiValue::Null);
        // A parameter of time goes as its text.
        assert_eq!(bson_param(&BiValue::Time(43_200_500_000)), Value::String("12:00:00.5".into()));
    }

    #[test]
    fn an_interval_column_is_announced_as_an_interval_with_its_parts() {
        let ty = bi_type(&col("i", "Interval(MonthDayNano)").data_type());
        assert_eq!(ty, ColumnType::Interval);
        let written = Value::Document(
            Document::new()
                .with("months", 14_i64)
                .with("days", 3_i64)
                .with("nanos", 1_500_000_999_i64),
        );
        assert_eq!(
            bi_value(&written, &ty),
            BiValue::Interval { months: 14, days: 3, micros: 1_500_000 }
        );
        // A parameter goes as text the statement casts.
        let param = bson_param(&BiValue::Interval { months: 1, days: -2, micros: 5 });
        assert_eq!(param, Value::String("1 mons -2 days 5 microseconds".into()));
    }

    #[test]
    fn a_failed_reply_gives_the_sqlstate_and_the_grpc_status_of_the_contract() {
        let reply = |code: i32, msg: &str| {
            Document::new().with("ok", 0.0).with("errmsg", msg).with("code", code)
        };
        let f = Failure::of(&reply(26, "table 'shop.x' not found")).unwrap();
        assert_eq!((f.sqlstate(), f.grpc()), ("42P01", Code::NotFound));
        let f = Failure::of(&reply(9, "syntax")).unwrap();
        assert_eq!((f.sqlstate(), f.grpc()), ("42601", Code::InvalidArgument));
        let f = Failure::of(&reply(59, "no such command: 'sql'")).unwrap();
        assert_eq!((f.sqlstate(), f.grpc()), ("0A000", Code::Unimplemented));
        let f = Failure::of(&reply(13, "not authorized")).unwrap();
        assert_eq!((f.sqlstate(), f.grpc()), ("42501", Code::PermissionDenied));
        let f = Failure::of(&reply(50, "time")).unwrap();
        assert_eq!((f.sqlstate(), f.grpc()), ("57014", Code::DeadlineExceeded));
        let named = reply(115, "out of scope").with("sqlState", "0A000");
        assert_eq!(Failure::of(&named).unwrap().sqlstate(), "0A000");
        let retry =
            reply(6, "gone").with("errorLabels", Value::Array(vec![Value::from("RetryableError")]));
        let f = Failure::of(&retry).unwrap();
        assert_eq!((f.sqlstate(), f.grpc()), ("40001", Code::Unavailable));
        assert!(Failure::of(&Document::new().with("ok", 1.0)).is_none());
    }

    /// A tenant past its limits gets 462 with the labels the drivers retry (`RetryableError` among them); the BI port
    /// and Flight SQL still answer it as a limit, 53300 and `RESOURCE_EXHAUSTED`, not as a conflict to retry.
    #[test]
    fn a_tenant_past_its_limit_is_answered_as_a_limit_though_its_error_is_retryable() {
        let labels = vec![Value::from("SystemOverloadedError"), Value::from("RetryableError")];
        let reply = Document::new()
            .with("ok", 0.0)
            .with("errmsg", "the tenant is over its limit of commands per second on this node")
            .with("code", code::RATE_LIMIT)
            .with("errorLabels", Value::Array(labels));
        let f = Failure::of(&reply).unwrap();
        assert_eq!((f.sqlstate(), f.grpc()), ("53300", Code::ResourceExhausted));
    }

    /// A `SET` of a value with a NUL is refused by the session's variables; through the SQL command the BI port
    /// gives it `22023`, and its message carries no NUL.
    #[test]
    fn a_session_variable_with_a_nul_character_is_refused_as_an_invalid_parameter_value() {
        let refused =
            teseladb_sql::vars::Vars::default().set("application_name", "a\0b").unwrap_err();
        let error = teseladb_wire::commands::sql::command_error(&refused.into());
        let reply = Document::new()
            .with("ok", 0.0)
            .with("errmsg", error.errmsg.clone())
            .with("code", error.code.code);
        let f = Failure::of(&reply).unwrap();
        assert_eq!(f.sqlstate(), "22023", "{}", f.message);
        assert!(!f.message.contains('\0'), "{:?}", f.message);
    }

    #[test]
    fn the_command_of_a_port_carries_its_parameters_batch_and_session() {
        let c = command("SELECT $1", vec![Value::Int64(3)], Some(0), Some([7; 16]));
        assert_eq!(c.get("sql"), Some(&Value::from("SELECT $1")));
        assert_eq!(c.get("parameters"), Some(&Value::Array(vec![Value::Int64(3)])));
        assert_eq!(c.get("batchSize"), Some(&Value::Int64(0)));
        let lsid = c.get("lsid").and_then(Value::as_document).unwrap();
        assert_eq!(lsid.get("id"), Some(&Value::Binary { subtype: 4, bytes: vec![7; 16] }));
        let bare = command("SHOW ALL", Vec::new(), None, None);
        assert_eq!(bare.len(), 1);
    }

    /// An executor that answers each command with the next of its replies and keeps what it was asked.
    struct Scripted {
        replies: VecDeque<Document>,
        asked: Vec<Document>,
    }

    impl Executor for Scripted {
        fn run(&mut self, _db: &str, command: Document) -> Document {
            self.asked.push(command);
            self.replies.pop_front().unwrap_or_else(|| Document::new().with("ok", 1.0))
        }
        fn node(&self) -> u64 {
            1
        }
        fn cursor_ns(&mut self, _id: i64) -> Option<String> {
            None
        }
        fn object_id(&mut self) -> [u8; 12] {
            [0; 12]
        }
        fn forward(
            &mut self,
            _node: u64,
            _request: &teseladb_http::http1::Request,
        ) -> Option<teseladb_http::server::Response> {
            None
        }
        fn random(&mut self, out: &mut [u8]) {
            out.fill(0);
        }
        fn now_ms(&self) -> u64 {
            0
        }
        fn principal(&self) -> String {
            String::new()
        }
        fn run_internal(&mut self, db: &str, command: Document) -> Document {
            self.run(db, command)
        }
    }

    /// The reply of the `sql` command or of a `getMore`: cursor `id` with `rows` under `field`.
    fn cursor_reply(field: &str, id: i64, rows: Vec<Value>) -> Document {
        let cursor = Document::new().with("id", id).with(field, Value::Array(rows));
        Document::new().with("cursor", cursor).with("ok", 1.0)
    }

    /// A statement run in the connection's logical session opens its cursor there: its `getMore` and its
    /// `killCursors` name that session, or the node refuses them (a user's cursor of a session read without one).
    #[test]
    fn the_cursor_of_a_statement_run_in_a_session_reads_and_ends_in_that_session() {
        let row = || Value::Document(Document::new().with("a", 1));
        let mut exec = Scripted {
            replies: VecDeque::from([
                cursor_reply("firstBatch", 7, vec![row()]),
                cursor_reply("nextBatch", 7, vec![row()]),
            ]),
            asked: Vec::new(),
        };
        let mut started =
            start(&mut exec, "shop", command("SELECT a FROM t", Vec::new(), None, Some([9; 16])))
                .unwrap();
        assert!(started.cursor.next_row(&mut exec).is_some_and(|r| r.is_ok()));
        assert!(started.cursor.next_row(&mut exec).is_some_and(|r| r.is_ok()), "{:?}", exec.asked);
        started.cursor.close(&mut exec);
        let session = Document::new().with("id", Value::Binary { subtype: 4, bytes: vec![9; 16] });
        let lsid_of = |d: &Document| d.get("lsid").cloned();
        assert_eq!(exec.asked.len(), 3, "{:?}", exec.asked);
        assert!(exec.asked[1].get("getMore").is_some(), "{:?}", exec.asked[1]);
        assert!(exec.asked[2].get("killCursors").is_some(), "{:?}", exec.asked[2]);
        for asked in &exec.asked {
            assert_eq!(lsid_of(asked), Some(Value::Document(session.clone())), "{asked:?}");
        }
        // A statement run in no session reads its cursor in none.
        let mut exec = Scripted {
            replies: VecDeque::from([
                cursor_reply("firstBatch", 8, Vec::new()),
                cursor_reply("nextBatch", 0, vec![row()]),
            ]),
            asked: Vec::new(),
        };
        let mut started =
            start(&mut exec, "shop", command("SELECT a FROM t", Vec::new(), None, None)).unwrap();
        assert!(started.cursor.next_row(&mut exec).is_some_and(|r| r.is_ok()));
        assert!(exec.asked.iter().all(|d| d.get("lsid").is_none()), "{:?}", exec.asked);
    }

    #[test]
    fn parameters_are_counted_outside_quotes_and_comments() {
        assert_eq!(parameter_count("SELECT 1"), 0);
        assert_eq!(parameter_count("SELECT * FROM t WHERE a = $1 AND b > $3"), 3);
        assert_eq!(parameter_count("SELECT '$9', \"$8\" -- $7\n FROM t /* $6 */ WHERE x = $2"), 2);
        assert_eq!(parameter_count("SELECT $"), 0);
    }

    #[test]
    fn a_huge_parameter_number_is_counted_as_written_and_refused_before_anything_of_its_size_is_made()
     {
        // The count is the client's: the describe of the BI port checks it before making its types and its NULLs.
        let count = parameter_count("SELECT $4000000000");
        assert_eq!(count, 4_000_000_000);
        let refused = teseladb_sqlwire::connection::check_parameters(count).unwrap_err();
        assert_eq!(refused.code, "54000");
        assert!(teseladb_sqlwire::connection::check_parameters(32_767).is_ok());
    }

    #[test]
    fn the_description_of_a_statement_with_repeated_aliases_names_its_columns_as_its_rows() {
        // The BI port's `Describe` and Flight SQL's schema plan `describe_text` of the statement: its names are
        // those the rows come with (`contracts/sql-command.md`, the suffix of a repeated name).
        use teseladb_sql::catalog::StatementCatalog;
        use teseladb_sql::session::{Answer, Session};
        use teseladb_sql::vars::Vars;
        let mut session = Session::new(Vars::new(Vec::new()).expect("no start values"));
        let names = |session: &mut Session, sql: &str| -> Vec<String> {
            let statement = session.analyse(sql).expect("analysed").remove(0);
            match session.run(&statement, &StatementCatalog::new("shop"), &[]).expect(sql) {
                Answer::Plan(plan) => {
                    plan.schema().fields().iter().map(|f| f.name().clone()).collect()
                }
                other => panic!("{other:?}"),
            }
        };
        let sql = "SELECT 1 AS n, 2 AS n, 3 AS m";
        let described = names(&mut session, &describe_text(sql));
        assert_eq!(described, ["n", "n_2", "m"]);
        assert_eq!(described, names(&mut session, sql), "the rows' names");
    }

    #[test]
    fn a_query_is_described_by_a_limit_of_zero_rows() {
        assert!(is_query("  -- a comment\n (SELECT 1)"));
        assert!(is_query("with t as (select 1) select * from t"));
        assert!(!is_query("SHOW ALL"));
        assert!(!is_query("SET TimeZone = 'UTC'"));
        assert_eq!(
            describe_text("SELECT 1 ; \n"),
            "SELECT * FROM (\nSELECT 1\n) AS described LIMIT 0"
        );
    }

    #[test]
    fn each_column_type_is_announced_as_the_contract_says() {
        let ty = |t: &str| bi_type(&col("c", t).data_type());
        assert_eq!(ty("Int64"), ColumnType::Int64);
        assert_eq!(ty("UInt32"), ColumnType::Int64);
        assert_eq!(ty("Float64"), ColumnType::Float64);
        assert_eq!(ty("Decimal128(15, 2)"), ColumnType::Decimal { scale: 2 });
        assert_eq!(ty("Utf8"), ColumnType::Utf8);
        assert_eq!(ty("Date32"), ColumnType::Date);
        assert_eq!(ty("FixedSizeBinary(12)"), ColumnType::ObjectId);
        assert_eq!(ty("Binary"), ColumnType::Binary);
        assert_eq!(ty("not a type"), ColumnType::Utf8);
        let list = DataType::List(Rc::new(Field::new("item", DataType::Int64, true)));
        assert_eq!(bi_type(&list), ColumnType::List(Box::new(ColumnType::Int64)));
    }

    /// 026 FR-059: a vector column is announced as text and its value is `[v1,v2,…]`, from the BSON vector the
    /// `sql` command writes for it.
    #[test]
    fn a_vector_goes_to_the_bi_protocol_as_the_text_of_its_components() {
        use teseladb_sql::types::{
            VECTOR_FLOAT32, VECTOR_SUBTYPE, variable_vector_type, vector_type,
        };
        let (fixed, variable) = (vector_type(2), variable_vector_type());
        assert_eq!(bi_type(&fixed), ColumnType::Utf8);
        assert_eq!(bi_type(&variable), ColumnType::Utf8);
        let mut bytes = vec![VECTOR_FLOAT32, 0];
        for v in [1.5_f32, -2.0, 0.1] {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
        let bson = Value::Binary { subtype: VECTOR_SUBTYPE, bytes };
        let text = BiValue::Utf8("[1.5,-2,0.1]".to_owned());
        assert_eq!(bi_value_of(&bson, &variable, &ColumnType::Utf8), text);
        // A row with a NULL component comes as an array, which keeps its NULL.
        let holed = Value::Array(vec![Value::Double(1.0), Value::Null]);
        assert_eq!(
            bi_value_of(&holed, &fixed, &ColumnType::Utf8),
            BiValue::Utf8("[1,NULL]".to_owned())
        );
        assert_eq!(bi_value_of(&Value::Null, &fixed, &ColumnType::Utf8), BiValue::Null);
        // A list of other numbers keeps the protocol's array.
        let list = DataType::List(Rc::new(Field::new("item", DataType::Float64, true)));
        assert_eq!(bi_type(&list), ColumnType::List(Box::new(ColumnType::Float64)));
    }

    #[test]
    fn bson_values_fit_the_type_their_column_is_announced_as() {
        let d = Decimal128::from_parts(false, 12_345, -2).unwrap();
        assert_eq!(
            bi_value(&Value::Decimal128(d), &ColumnType::Decimal { scale: 2 }),
            BiValue::Decimal { unscaled: 12_345, scale: 2 }
        );
        assert_eq!(
            bi_value(&Value::Decimal128(d), &ColumnType::Decimal { scale: 3 }),
            BiValue::Decimal { unscaled: 123_450, scale: 3 }
        );
        assert_eq!(bi_value(&Value::Int32(4), &ColumnType::Float64), BiValue::Float64(4.0));
        assert_eq!(bi_value(&Value::Double(4.0), &ColumnType::Int64), BiValue::Int64(4));
        assert_eq!(
            bi_value(&Value::DateTime(MS_PER_DAY * 2 + 5), &ColumnType::Date),
            BiValue::Date(2)
        );
        assert_eq!(
            bi_value(&Value::DateTime(5), &ColumnType::Timestamp),
            BiValue::Timestamp(5_000)
        );
        assert_eq!(bi_value(&Value::Null, &ColumnType::Utf8), BiValue::Null);
        // A value that does not fit its column is NULL (DV-111), never its text under a type of fixed size.
        let text = Value::String("abc".into());
        for ty in [
            ColumnType::Boolean,
            ColumnType::Int64,
            ColumnType::Float64,
            ColumnType::Decimal { scale: 2 },
            ColumnType::Timestamp,
            ColumnType::Date,
            ColumnType::ObjectId,
            ColumnType::Binary,
            ColumnType::Interval,
            ColumnType::List(Box::new(ColumnType::Int64)),
        ] {
            assert_eq!(bi_value(&text, &ty), BiValue::Null, "{ty:?}");
        }
        let mixed = Value::Array(vec![Value::Int64(1), Value::String("two".into())]);
        assert_eq!(
            bi_value(&mixed, &ColumnType::List(Box::new(ColumnType::Int64))),
            BiValue::List(vec![BiValue::Int64(1), BiValue::Null])
        );
        // Text and documents take any value as their text.
        assert_eq!(bi_value(&Value::Int64(7), &ColumnType::Utf8), BiValue::Utf8("7".into()));
        assert_eq!(bi_value(&Value::Int64(7), &ColumnType::Struct), BiValue::Json("7".into()));
        let doc = Value::Document(Document::new().with("a", 1));
        assert_eq!(bi_value(&doc, &ColumnType::Struct), BiValue::Json("{\"a\":1}".to_owned()));
        let list = Value::Array(vec![Value::Int64(1), Value::Null]);
        assert_eq!(
            bi_value(&list, &ColumnType::List(Box::new(ColumnType::Int64))),
            BiValue::List(vec![BiValue::Int64(1), BiValue::Null])
        );
    }

    #[test]
    fn parameters_of_the_bi_protocol_become_the_bson_values_of_the_command() {
        assert_eq!(bson_param(&BiValue::Int64(3)), Value::Int64(3));
        assert_eq!(bson_param(&BiValue::Timestamp(5_999)), Value::DateTime(5));
        assert_eq!(bson_param(&BiValue::Date(1)), Value::DateTime(MS_PER_DAY));
        assert_eq!(
            bson_param(&BiValue::Decimal { unscaled: -125, scale: 2 }),
            Value::Decimal128(Decimal128::from_parts(true, 125, -2).unwrap())
        );
        assert_eq!(
            bson_param(&BiValue::Json("{\"a\": 1}".to_owned())),
            Value::Document(Document::new().with("a", 1))
        );
        assert_eq!(decimal_text(-5, 2), "-0.05");
        assert_eq!(decimal_text(12_345, 0), "12345");
    }

    #[test]
    fn rows_become_one_arrow_batch_of_the_ports_schema() {
        let columns = vec![
            col("n", "Int64"),
            col("t", "Decimal128(10, 2)"),
            col("at", "Timestamp(Microsecond, Some(\"UTC\"))"),
            col("doc", "Struct(\"a\": Int64)"),
        ];
        let d = Decimal128::from_parts(false, 150, -2).unwrap();
        let rows = vec![
            Document::new()
                .with("n", 1_i64)
                .with("t", Value::Decimal128(d))
                .with("at", Value::DateTime(3))
                .with("doc", Document::new().with("a", 1)),
            Document::new()
                .with("n", Value::Null)
                .with("t", Value::Null)
                .with("at", Value::Null)
                .with("doc", Value::Null),
        ];
        let batch = arrow_batch(&columns, &rows).unwrap();
        assert_eq!(batch.num_rows(), 2);
        assert_eq!(batch.schema().field(0).data_type(), &DataType::Int64);
        assert_eq!(batch.schema().field(1).data_type(), &DataType::Decimal128(10, 2));
        assert_eq!(batch.schema().field(3).data_type(), &DataType::Utf8);
        assert!(batch.column(0).is_null(1));
        assert!(!batch.column(3).is_null(0));
    }
}
