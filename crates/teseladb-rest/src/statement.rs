//! What `POST /v1/sql` and the `sql` tool ask of a session of SQL, and its answer as they read it (036 FR-013): the
//! parameters as texts whose types the statement decides, and the values of the rows from their texts. Whoever has the
//! sessions runs the statement.

use std::fmt::Write;
use std::rc::Rc;

use teseladb_bson::{Document, RawDoc, Value, extjson};
use teseladb_columns::array::{
    ArrayRef, BooleanArray, Float64Array, Int64Array, RecordBatch, RecordBatchOptions, StringArray,
};
use teseladb_columns::datatypes::{DataType, Field, Schema};
use teseladb_columns::ipc;
use teseladb_wire::commands::sql::{ARROW_BYTES, ARROW_FIELD, CURSOR_COLLECTION, SQL};
use teseladb_wire::error::{
    BAD_VALUE, COMMAND_NOT_SUPPORTED, CURSOR_NOT_FOUND, Code, CommandError, DUPLICATE_KEY,
    FAILED_TO_PARSE, INTERNAL_ERROR, INTERRUPTED, MAX_TIME_MS_EXPIRED, NAMESPACE_NOT_FOUND,
    RETRYABLE_WRITE_ERROR, TYPE_MISMATCH, UNAUTHORIZED, WRITE_CONFLICT,
};

/// The field of a statement that may not write.
pub const READ_ONLY_FIELD: &str = "readOnly";
/// The rows of a first batch, and of the next ones, when nobody says how many.
const BATCH: usize = 101;
const NEXT_BATCH: usize = 1_000;
/// The rows of a batch in Arrow.
const ARROW_ROWS: usize = 4_096;

const BOOL: u32 = 16;
const INT8: u32 = 20;
const INT2: u32 = 21;
const INT4: u32 = 23;
const OID: u32 = 26;
const FLOAT4: u32 = 700;
const FLOAT8: u32 = 701;

/// A statement to run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ask {
    /// Its text.
    pub text: String,
    /// Its parameters.
    pub values: Vec<Option<String>>,
    /// The rows of its first batch.
    pub batch: usize,
    /// How long it may take, in milliseconds.
    pub limit: Option<u64>,
    /// Whether it may only read.
    pub read_only: bool,
    /// Whether its rows are asked for in Arrow.
    pub arrow: bool,
}

/// An order about a statement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Order {
    /// To run one.
    Run(Ask),
    /// The next rows of a cursor, about as many.
    More(i64, usize),
    /// To leave some cursors.
    Kill(Vec<i64>),
}

fn count(v: &Value) -> Option<u64> {
    match v {
        Value::Int32(n) => u64::try_from(*n).ok(),
        Value::Int64(n) => u64::try_from(*n).ok(),
        // What does not fit in a cursor is any number of rows.
        Value::Double(x) if x.is_finite() && x.fract() == 0.0 && *x >= 0.0 => Some(*x as u64),
        _ => None,
    }
}

fn counted(command: &Document, field: &str) -> Result<Option<u64>, CommandError> {
    let Some(v) = command.get(field) else { return Ok(None) };
    let text = || format!("{field} must be an integer of zero or more");
    count(v).map(Some).ok_or_else(|| CommandError::new(BAD_VALUE, text()))
}

fn number(v: &Value) -> Option<i64> {
    match v {
        Value::Int32(n) => Some((*n).into()),
        Value::Int64(n) => Some(*n),
        _ => None,
    }
}

fn is_cursors(v: Option<&Value>) -> bool {
    matches!(v, Some(Value::String(name)) if name == CURSOR_COLLECTION)
}

impl Order {
    /// The order of a command, or `None` for one that is not about a statement.
    ///
    /// # Errors
    ///
    /// Fields of another type, and a parameter that has no text.
    pub fn read(command: &Document) -> Result<Option<Order>, CommandError> {
        let batch = |other: usize| {
            let given = counted(command, "batchSize")?;
            Ok::<_, CommandError>(given.map_or(other, |n| usize::try_from(n).unwrap_or(usize::MAX)))
        };
        let Some((name, value)) = command.iter().next() else { return Ok(None) };
        Ok(Some(match name {
            SQL => {
                let Value::String(text) = value else {
                    let text = "sql must be the text of a statement";
                    return Err(CommandError::new(TYPE_MISMATCH, text));
                };
                let values = match command.get("parameters") {
                    None => Vec::new(),
                    Some(Value::Array(values)) => {
                        values.iter().map(param).collect::<Result<_, _>>()?
                    }
                    Some(_) => {
                        let text = "parameters must be an array";
                        return Err(CommandError::new(TYPE_MISMATCH, text));
                    }
                };
                let is_on = |field| matches!(command.get(field), Some(Value::Boolean(true)));
                let arrow = is_on(ARROW_FIELD);
                Order::Run(Ask {
                    text: text.clone(),
                    values,
                    batch: if arrow { ARROW_ROWS } else { batch(BATCH)? },
                    limit: counted(command, "maxTimeMS")?.filter(|n| *n > 0),
                    read_only: is_on(READ_ONLY_FIELD),
                    arrow,
                })
            }
            "getMore" if is_cursors(command.get("collection")) => {
                let id = number(value).unwrap_or(0);
                // None asked for is as many as there are.
                Order::More(id, Some(batch(NEXT_BATCH)?).filter(|n| *n > 0).unwrap_or(NEXT_BATCH))
            }
            "killCursors" if is_cursors(Some(value)) => {
                let ids = match command.get("cursors") {
                    Some(Value::Array(ids)) => ids.iter().filter_map(number).collect(),
                    _ => Vec::new(),
                };
                Order::Kill(ids)
            }
            _ => return Ok(None),
        }))
    }
}

/// The text inside of the only field of a value in Extended JSON, as the one of `{"$oid": "…"}`.
fn inner(value: &Value) -> Option<String> {
    let bytes = Document::new().with("v", value.clone()).to_bytes().ok()?;
    let text = extjson::to_relaxed(RawDoc::from_bytes(&bytes).ok()?);
    let (_, rest) = text.strip_prefix("{\"v\":{\"$")?.split_once("\":\"")?;
    rest.strip_suffix("\"}}").map(str::to_owned)
}

/// The text of a parameter; the statement says of which type it is.
fn param(value: &Value) -> Result<Option<String>, CommandError> {
    Ok(Some(match value {
        Value::Null | Value::Undefined => return Ok(None),
        Value::String(text) | Value::Symbol(text) => text.clone(),
        Value::Boolean(on) => on.to_string(),
        Value::Int32(n) => n.to_string(),
        Value::Int64(n) => n.to_string(),
        Value::Double(x) if x.is_nan() => "NaN".to_owned(),
        Value::Double(x) if x.is_infinite() => {
            if *x > 0.0 { "Infinity" } else { "-Infinity" }.to_owned()
        }
        Value::Double(x) => x.to_string(),
        Value::Binary { bytes, .. } => {
            let mut out = "\\x".to_owned();
            for b in bytes {
                let _ = write!(out, "{b:02x}");
            }
            out
        }
        Value::Document(d) => {
            let bytes = d.to_bytes().map_err(|e| {
                CommandError::new(BAD_VALUE, format!("a parameter cannot be written: {e:?}"))
            })?;
            let raw = RawDoc::from_bytes(&bytes).map_err(|e| {
                CommandError::new(BAD_VALUE, format!("a parameter cannot be written: {e:?}"))
            })?;
            extjson::to_relaxed(raw)
        }
        Value::Array(items) => array(items)?,
        other => inner(other).ok_or_else(|| {
            CommandError::new(BAD_VALUE, "a parameter is of a type that has no text")
        })?,
    }))
}

/// An array as SQL writes it.
fn array(items: &[Value]) -> Result<String, CommandError> {
    let mut out = "{".to_owned();
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        match (item, param(item)?) {
            (_, None) => out.push_str("NULL"),
            (Value::Array(_), Some(text)) => out.push_str(&text),
            (_, Some(text)) => {
                out.push('"');
                for c in text.chars() {
                    if matches!(c, '"' | '\\') {
                        out.push('\\');
                    }
                    out.push(c);
                }
                out.push('"');
            }
        }
    }
    out.push('}');
    Ok(out)
}

/// A column of the answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Column {
    /// Its name.
    pub name: String,
    /// The number of its type.
    pub kind: u32,
    /// The name of its type.
    pub type_name: String,
}

/// The values of a row, each as a text.
pub type Row = Vec<Option<Vec<u8>>>;

/// What the answers of a statement keep between batches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shape {
    columns: Vec<Column>,
    arrow: bool,
    /// Whether the message of the schema went.
    has_schema: bool,
}

/// The value of a text: a number or a boolean when it is one, and the text itself for any other type.
fn value(kind: u32, text: &[u8]) -> Value {
    let text = String::from_utf8_lossy(text);
    let known = match kind {
        BOOL => Some(Value::Boolean(text == "t")),
        INT2 | INT4 => text.parse().ok().map(Value::Int32),
        INT8 | OID => text.parse().ok().map(Value::Int64),
        FLOAT4 | FLOAT8 => text.parse().ok().map(Value::Double),
        _ => None,
    };
    known.unwrap_or_else(|| Value::String(text.into_owned()))
}

impl Shape {
    /// The shape of an answer with some columns. Those of a name that is there already get `_2`, `_3`… after it, as
    /// each row is a document.
    #[must_use]
    pub fn new(columns: Vec<Column>, arrow: bool) -> Shape {
        let mut names: Vec<String> = Vec::with_capacity(columns.len());
        for column in &columns {
            let mut name = column.name.clone();
            let mut nth = 1;
            while names.contains(&name) {
                nth += 1;
                name = format!("{}_{nth}", column.name);
            }
            names.push(name);
        }
        let named = columns.into_iter().zip(names);
        let columns = named.map(|(c, name)| Column { name, ..c }).collect();
        Shape { columns, arrow, has_schema: false }
    }

    /// The first answer: the columns and the first rows, with the cursor of the others or 0.
    ///
    /// # Errors
    ///
    /// Rows that cannot be written in Arrow.
    pub fn first(&mut self, rows: &[Row], cursor: i64) -> Result<Document, CommandError> {
        let column = |c: &Column| {
            let of = Document::new().with("name", c.name.as_str());
            Value::Document(of.with("type", c.type_name.as_str()))
        };
        let columns: Vec<Value> = self.columns.iter().map(column).collect();
        let reply = Document::new().with("columns", Value::Array(columns));
        self.with_cursor(reply, "firstBatch", rows, cursor)
    }

    /// The answer with the next rows.
    ///
    /// # Errors
    ///
    /// Rows that cannot be written in Arrow.
    pub fn next(&mut self, rows: &[Row], cursor: i64) -> Result<Document, CommandError> {
        self.with_cursor(Document::new(), "nextBatch", rows, cursor)
    }

    fn with_cursor(
        &mut self,
        reply: Document,
        batch: &str,
        rows: &[Row],
        cursor: i64,
    ) -> Result<Document, CommandError> {
        let documents = if self.arrow {
            self.arrow(rows).map_err(|e| {
                CommandError::new(INTERNAL_ERROR, format!("the rows do not write as Arrow: {e}"))
            })?
        } else {
            rows.iter().map(|row| self.document(row)).collect()
        };
        let cursor = Document::new()
            .with("id", Value::Int64(cursor))
            .with("ns", namespace())
            .with(batch, Value::Array(documents.into_iter().map(Value::Document).collect()));
        Ok(reply.with("cursor", cursor).with("ok", 1.0))
    }

    fn document(&self, row: &Row) -> Document {
        let mut out = Document::new();
        for (column, text) in self.columns.iter().zip(row) {
            let value = text.as_deref().map_or(Value::Null, |text| value(column.kind, text));
            out.push(column.name.as_str(), value);
        }
        out
    }

    /// The messages of some rows, after the one of the schema the first time.
    fn arrow(
        &mut self,
        rows: &[Row],
    ) -> Result<Vec<Document>, teseladb_columns::error::ArrowError> {
        let field = |c: &Column| {
            let kind = match c.kind {
                BOOL => DataType::Boolean,
                INT2 | INT4 | INT8 | OID => DataType::Int64,
                FLOAT4 | FLOAT8 => DataType::Float64,
                _ => DataType::Utf8,
            };
            Field::new(c.name.as_str(), kind, true)
        };
        let schema = Rc::new(Schema::new(self.columns.iter().map(field).collect::<Vec<_>>()));
        let document =
            |bytes| Document::new().with(ARROW_BYTES, Value::Binary { subtype: 0, bytes });
        let mut out = Vec::new();
        if !std::mem::replace(&mut self.has_schema, true) {
            let mut bytes = Vec::new();
            ipc::schema_message(&schema)?.encapsulate(&mut bytes);
            out.push(document(bytes));
        }
        if rows.is_empty() {
            return Ok(out);
        }
        let texts = |at: usize| {
            let text = move |row: &Row| {
                let text = row.get(at)?.as_deref()?;
                Some(String::from_utf8_lossy(text).into_owned())
            };
            rows.iter().map(text)
        };
        let columns = self.columns.iter().enumerate().map(|(at, c)| -> ArrayRef {
            let texts = texts(at);
            match c.kind {
                BOOL => Rc::new(texts.map(|t| t.map(|t| t == "t")).collect::<BooleanArray>()),
                INT2 | INT4 | INT8 | OID => {
                    Rc::new(texts.map(|t| t?.parse().ok()).collect::<Int64Array>())
                }
                FLOAT4 | FLOAT8 => {
                    Rc::new(texts.map(|t| t?.parse().ok()).collect::<Float64Array>())
                }
                _ => Rc::new(texts.collect::<StringArray>()),
            }
        });
        let options = RecordBatchOptions::new().with_row_count(Some(rows.len()));
        let batch = RecordBatch::try_new_with_options(schema.clone(), columns.collect(), &options)?;
        let mut bytes = Vec::new();
        for message in ipc::batch_messages(&batch)? {
            message.encapsulate(&mut bytes);
        }
        out.push(document(bytes));
        Ok(out)
    }
}

/// The namespace of the cursors of the statements.
#[must_use]
pub fn namespace() -> String {
    format!("{SQL}.{CURSOR_COLLECTION}")
}

/// The answer to [`Order::Kill`].
#[must_use]
pub fn killed(gone: &[i64], missing: &[i64]) -> Document {
    let ids = |of: &[i64]| Value::Array(of.iter().map(|id| Value::Int64(*id)).collect());
    Document::new()
        .with("cursorsKilled", ids(gone))
        .with("cursorsNotFound", ids(missing))
        .with("cursorsAlive", ids(&[]))
        .with("cursorsUnknown", ids(&[]))
        .with("ok", 1.0)
}

/// The error of a cursor that is not there, or that is of another one.
#[must_use]
pub fn no_cursor(id: i64) -> CommandError {
    CommandError::new(CURSOR_NOT_FOUND, format!("cursor id {id} not found"))
}

/// What a session says of an error.
#[derive(Clone, Copy, Debug, Default)]
pub struct Wrong<'a> {
    /// Its code of five characters.
    pub state: &'a str,
    /// Its message.
    pub message: &'a str,
    /// The rest of what it says.
    pub detail: Option<&'a str>,
    /// What to do about it.
    pub hint: Option<&'a str>,
    /// Where it is in the statement, in characters from 1.
    pub position: Option<u32>,
}

/// The codes of a node that takes no session now, as it starts, stops or has too many. Nothing ran: another try may go
/// well.
const NOT_NOW: [&str; 2] = ["57P03", "53300"];

/// The code of a command for one of SQL.
fn code(state: &str) -> Code {
    match state {
        "42501" => UNAUTHORIZED,
        "42P01" | "3D000" | "3F000" => NAMESPACE_NOT_FOUND,
        "42804" => TYPE_MISMATCH,
        "23505" => DUPLICATE_KEY,
        "57014" => MAX_TIME_MS_EXPIRED,
        _ => match state.get(..2).unwrap_or_default() {
            "28" => UNAUTHORIZED,
            "42" => FAILED_TO_PARSE,
            "40" => WRITE_CONFLICT,
            "0A" => COMMAND_NOT_SUPPORTED,
            "57" | "53" => INTERRUPTED,
            "XX" | "58" | "08" => INTERNAL_ERROR,
            _ => BAD_VALUE,
        },
    }
}

impl From<Wrong<'_>> for CommandError {
    fn from(of: Wrong<'_>) -> CommandError {
        let mut e = CommandError::new(code(of.state), of.message);
        e.extra.push("sqlState", of.state);
        if NOT_NOW.contains(&of.state) {
            e = e.with_label(RETRYABLE_WRITE_ERROR);
        }
        for (name, text) in [("detail", of.detail), ("hint", of.hint)] {
            if let Some(text) = text {
                e.extra.push(name, text);
            }
        }
        if let Some(position) = of.position {
            e.extra.push("position", Value::Int64(position.into()));
        }
        e
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    fn d(json: &str) -> Document {
        extjson::parse(json).expect("a document")
    }

    fn run(json: &str) -> Ask {
        match Order::read(&d(json)) {
            Ok(Some(Order::Run(ask))) => ask,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_statement_has_its_parameters_as_texts() {
        let ask = run(
            r#"{"sql": "select $1", "parameters": [1, {"$numberLong": "9007199254740993"}, 1.5, true, null, "a",
                {"a": [1]}, ["x", null, "a\"b\\", [1]], {"$date": "2020-01-02T03:04:05Z"},
                {"$numberDecimal": "1.50"}, {"$binary": {"base64": "AP8=", "subType": "00"}},
                {"$numberDouble": "-Infinity"}, {"$oid": "0102030405060708090a0b0c"}]}"#,
        );
        let texts: Vec<_> = ask.values.iter().map(|v| v.as_deref()).collect();
        assert_eq!(
            texts,
            [
                Some("1"),
                Some("9007199254740993"),
                Some("1.5"),
                Some("true"),
                None,
                Some("a"),
                Some(r#"{"a":[1]}"#),
                Some(r#"{"x",NULL,"a\"b\\",{"1"}}"#),
                Some("2020-01-02T03:04:05Z"),
                Some("1.50"),
                Some("\\x00ff"),
                Some("-Infinity"),
                Some("0102030405060708090a0b0c"),
            ]
        );
        assert_eq!((ask.batch, ask.limit, ask.read_only, ask.arrow), (101, None, false, false));
        let ask = run(r#"{"sql": "x", "batchSize": 0, "maxTimeMS": 7, "readOnly": true}"#);
        assert_eq!((ask.batch, ask.limit, ask.read_only), (0, Some(7), true));
        for wrong in [
            r#"{"sql": 1}"#,
            r#"{"sql": "x", "parameters": 1}"#,
            r#"{"sql": "x", "maxTimeMS": -1}"#,
            r#"{"sql": "x", "parameters": [{"$minKey": 1}]}"#,
        ] {
            assert!(Order::read(&d(wrong)).is_err(), "{wrong}");
        }
    }

    #[test]
    fn a_node_that_takes_no_session_can_be_asked_again() {
        let status = |state| {
            let wrong = Wrong { state, message: "sorry", ..Wrong::default() };
            crate::problem::status(&CommandError::from(wrong))
        };
        assert_eq!(["57P03", "53300"].map(status), [503, 503]);
        assert_eq!(status("53200"), 400);
    }

    #[test]
    fn the_orders_about_cursors_are_those_of_statements() {
        let read = |json: &str| Order::read(&d(json)).expect("an order");
        assert_eq!(
            read(r#"{"getMore": {"$numberLong": "5"}, "collection": "$cmd.sql", "batchSize": 3}"#),
            Some(Order::More(5, 3))
        );
        assert_eq!(
            read(r#"{"killCursors": "$cmd.sql", "cursors": [{"$numberLong": "5"}]}"#),
            Some(Order::Kill(vec![5]))
        );
        for other in [
            r#"{"getMore": {"$numberLong": "5"}, "collection": "c"}"#,
            r#"{"killCursors": "c", "cursors": []}"#,
            r#"{"find": "c"}"#,
            "{}",
        ] {
            assert_eq!(read(other), None, "{other}");
        }
    }

    fn columns(of: &[(&str, u32)]) -> Vec<Column> {
        let one = |(name, kind): &(&str, u32)| Column {
            name: (*name).to_owned(),
            kind: *kind,
            type_name: format!("t{kind}"),
        };
        of.iter().map(one).collect()
    }

    fn rows() -> Vec<Row> {
        let text = |t: &str| Some(t.as_bytes().to_vec());
        vec![vec![text("7"), text("t"), text("1.5"), text("1.50")], vec![None, None, None, None]]
    }

    #[test]
    fn the_answers_have_the_columns_and_the_rows_with_their_values() {
        let of = columns(&[("a", INT4), ("a", BOOL), ("b", FLOAT8), ("a", 1_700)]);
        let mut shape = Shape::new(of, false);
        let first = shape.first(&rows(), 9).expect("an answer");
        let expected = r#"{"columns": [{"name": "a", "type": "t23"}, {"name": "a_2", "type": "t16"},
            {"name": "b", "type": "t701"}, {"name": "a_3", "type": "t1700"}],
            "cursor": {"id": {"$numberLong": "9"}, "ns": "sql.$cmd.sql", "firstBatch": [
              {"a": 7, "a_2": true, "b": 1.5, "a_3": "1.50"}, {"a": null, "a_2": null, "b": null, "a_3": null}]},
            "ok": 1.0}"#;
        assert_eq!(first, d(expected));
        let next = shape.next(&[], 0).expect("an answer");
        let cursor = r#"{"cursor": {"id": {"$numberLong": "0"}, "ns": "sql.$cmd.sql", "nextBatch": []}, "ok": 1.0}"#;
        assert_eq!(next, d(cursor));
    }

    #[test]
    fn the_rows_in_arrow_come_after_their_schema() {
        let of = columns(&[("a", INT4), ("b", BOOL), ("c", FLOAT8), ("d", 1_700)]);
        let mut shape = Shape::new(of, true);
        let first = shape.first(&rows(), 9).expect("an answer");
        let next = shape.next(&rows(), 0).expect("an answer");
        let mut reader = ipc::StreamReader::default();
        for (reply, field, count) in [(first, "firstBatch", 2), (next, "nextBatch", 1)] {
            let cursor = reply.get("cursor").and_then(Value::as_document).expect("a cursor");
            let Some(Value::Array(batch)) = cursor.get(field) else { panic!("{cursor:?}") };
            assert_eq!(batch.len(), count);
            for document in batch.iter().filter_map(Value::as_document) {
                let bytes = teseladb_wire::commands::sql::arrow_bytes(document);
                reader.push(bytes.expect("a message"));
            }
        }
        let mut sizes = Vec::new();
        while let Some(item) = reader.next_item().expect("a message") {
            match item {
                ipc::StreamItem::Schema(schema) => sizes.push((schema.fields().len(), 0)),
                ipc::StreamItem::Batch(b) => {
                    assert_eq!(b.column(0).null_count(), 1);
                    sizes.push((b.num_columns(), b.num_rows()));
                }
                ipc::StreamItem::End => break,
            }
        }
        assert_eq!(sizes, [(4, 0), (4, 2), (4, 2)]);
    }

    #[test]
    fn an_error_of_a_session_keeps_what_it_says() {
        let wrong = Wrong {
            state: "42P01",
            message: "relation \"t\" does not exist",
            position: Some(15),
            ..Wrong::default()
        };
        let e = CommandError::from(wrong);
        assert_eq!(e.code, NAMESPACE_NOT_FOUND);
        assert_eq!(e.extra, d(r#"{"sqlState": "42P01", "position": {"$numberLong": "15"}}"#));
        for (state, expected) in [
            ("28000", UNAUTHORIZED),
            ("42601", FAILED_TO_PARSE),
            ("40001", WRITE_CONFLICT),
            ("0A000", COMMAND_NOT_SUPPORTED),
            ("57014", MAX_TIME_MS_EXPIRED),
            ("22012", BAD_VALUE),
            ("XX000", INTERNAL_ERROR),
        ] {
            assert_eq!(code(state), expected, "{state}");
        }
    }
}
