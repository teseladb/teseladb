//! What a session of SQL is asked and answers (036 FR-013): the parameters as texts whose types the statement decides, and
//! the values of the rows from their texts. Whoever has the sessions runs the statement.

use std::fmt::Write;

use teseladb_bson::{Document, RawDoc, Value, extjson};

use crate::error::{
    BAD_VALUE, COMMAND_NOT_SUPPORTED, CURSOR_NOT_FOUND, Code, CommandError, DUPLICATE_KEY,
    FAILED_TO_PARSE, INTERNAL_ERROR, INTERRUPTED, MAX_TIME_MS_EXPIRED, NAMESPACE_NOT_FOUND,
    RETRYABLE_WRITE_ERROR, TYPE_MISMATCH, UNAUTHORIZED, WRITE_CONFLICT,
};

/// The rows of a first batch, and of the next ones, when nobody says how many.
pub const BATCH: usize = 101;
/// See [`BATCH`].
pub const NEXT_BATCH: usize = 1_000;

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
}

/// The text inside of the only field of a value in Extended JSON, as the one of `{"$oid": "…"}`.
fn inner(value: &Value) -> Option<String> {
    let bytes = Document::new().with("v", value.clone()).to_bytes().ok()?;
    let text = extjson::to_relaxed(RawDoc::from_bytes(&bytes).ok()?);
    let (_, rest) = text.strip_prefix("{\"v\":{\"$")?.split_once("\":\"")?;
    rest.strip_suffix("\"}}").map(str::to_owned)
}

/// The texts of some parameters.
///
/// # Errors
///
/// One is of a type that has no text.
pub fn values(given: &[Value]) -> Result<Vec<Option<String>>, CommandError> {
    given.iter().map(param).collect()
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

/// Some rows of a statement.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Batch {
    /// Its columns, which come with each batch.
    pub columns: Vec<Column>,
    /// The rows.
    pub rows: Vec<Row>,
    /// The number of the cursor of those left, or 0.
    pub cursor: i64,
}

/// The types that have a value of their own; the others are texts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Boolean,
    Integer,
    Float,
    Text,
}

impl Kind {
    pub(crate) fn of(number: u32) -> Kind {
        match number {
            BOOL => Kind::Boolean,
            INT2 | INT4 | INT8 | OID => Kind::Integer,
            FLOAT4 | FLOAT8 => Kind::Float,
            _ => Kind::Text,
        }
    }
}

/// The value of a text: a number or a boolean when it is one, and the text itself for any other type.
fn value(kind: u32, text: &[u8]) -> Value {
    let text = String::from_utf8_lossy(text);
    let known = match Kind::of(kind) {
        Kind::Boolean => Some(Value::Boolean(text == "t")),
        Kind::Integer if matches!(kind, INT2 | INT4) => text.parse().ok().map(Value::Int32),
        Kind::Integer => text.parse().ok().map(Value::Int64),
        Kind::Float => text.parse().ok().map(Value::Double),
        Kind::Text => None,
    };
    known.unwrap_or_else(|| Value::String(text.into_owned()))
}

impl Batch {
    /// The names of the columns. Those of a name that is there already get `_2`, `_3`… after it.
    #[must_use]
    pub fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = Vec::with_capacity(self.columns.len());
        for column in &self.columns {
            let mut name = column.name.clone();
            let mut nth = 1;
            while names.contains(&name) {
                nth += 1;
                name = format!("{}_{nth}", column.name);
            }
            names.push(name);
        }
        names
    }

    /// The values of the rows, in the order of the columns.
    #[must_use]
    pub fn values(&self) -> Vec<Vec<Value>> {
        let of = |(c, text): (&Column, &Option<Vec<u8>>)| {
            text.as_deref().map_or(Value::Null, |text| value(c.kind, text))
        };
        self.rows.iter().map(|row| self.columns.iter().zip(row).map(of).collect()).collect()
    }
}

/// The error of a cursor that is not there, or that is of another one.
#[must_use]
pub fn no_cursor(id: impl std::fmt::Display) -> CommandError {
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
        // The messages are those that the request asks for: it has fewer values than the statement, or more.
        "08P01" => BAD_VALUE,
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
