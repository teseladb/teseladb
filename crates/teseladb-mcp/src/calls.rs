//! `tools/call` of the `sql` tool (FR-021, FR-024, FR-025): a statement that only reads runs on the [`Executor`] with the
//! role of the request, and its rows are read within the rows, bytes and time of `mcpOptions`.

use teseladb_bson::{Document, RawDoc, Value as Bson, extjson};
use teseladb_json::{Number, Object, Value, parse, to_string};
use teseladb_rest::api::Executor;
use teseladb_rest::statement::{self, Ask};

use crate::tools::{BYTES, DATABASE, PARAMETERS, STATEMENT};

/// `appliedLimits` when `mcpOptions.maxRows` cut the rows.
pub const LIMIT_CONFIG_ROWS: &str = "config.maxRowsPerQuery";
/// `appliedLimits` when `mcpOptions.maxBytes` cut them.
pub const LIMIT_CONFIG_BYTES: &str = "config.maxBytesPerQuery";
/// `appliedLimits` when the call's smaller `responseBytesLimit` cut them.
pub const LIMIT_TOOL_BYTES: &str = "tool.responseBytesLimit";

/// The limits of a call (`mcpOptions`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Rows a result holds.
    pub max_rows: u64,
    /// Bytes a result holds.
    pub max_bytes: u64,
    /// How long the statement may take, in milliseconds.
    pub max_time_ms: u64,
}

/// What a call answers.
#[derive(Clone, Debug, PartialEq)]
pub struct Output {
    /// The summary.
    pub summary: String,
    /// The rows, as JSON, for the untrusted block.
    pub data: String,
    /// `structuredContent`.
    pub structured: Object,
}

/// A failed call's message.
pub type Failure = String;

/// The values of `$1`, `$2`…, given in Extended JSON.
fn parameters(given: &Value) -> Result<Vec<Option<String>>, Failure> {
    let text = to_string(given).map_err(|e| format!("{e:?}"))?;
    let mut d = extjson::parse(&format!("{{\"v\":{text}}}")).map_err(|e| e.to_string())?;
    let Some(Bson::Array(values)) = d.remove("v") else {
        return Err(format!("{PARAMETERS} must be an array"));
    };
    statement::values(&values).map_err(|e| e.errmsg)
}

/// A row in JSON, with the size of its text.
fn json_row(names: &[String], values: Vec<Bson>) -> Result<(Value, usize), Failure> {
    let broken = |e: &dyn std::fmt::Debug| format!("a row cannot be written: {e:?}");
    let row = names.iter().zip(values).fold(Document::new(), |d, (name, v)| d.with(name, v));
    let bytes = row.to_bytes().map_err(|e| broken(&e))?;
    let text = extjson::to_relaxed(RawDoc::from_bytes(&bytes).map_err(|e| broken(&e))?);
    let row = parse(text.as_bytes()).map_err(|e| broken(&e))?;
    Ok((row, text.len()))
}

/// The rows a call read.
struct Read {
    /// The name and the type of each column.
    columns: Vec<(String, String)>,
    rows: Vec<Value>,
    applied: Option<&'static str>,
}

/// Reads the rows of `ask` that fit in `max_rows` rows and `max_bytes` bytes of JSON, and leaves the cursor when there are
/// more. `on_batch` gets how many it has after each batch. Everything the tool asks of the [`Executor`] is here.
fn read<E: Executor + ?Sized>(
    exec: &mut E,
    database: &str,
    ask: Ask,
    (max_rows, max_bytes): (usize, (u64, &'static str)),
    on_batch: &mut dyn FnMut(u64),
) -> Result<Read, Failure> {
    let mut batch = exec.run(database, ask).map_err(|e| e.errmsg)?;
    let names = batch.names();
    let types = batch.columns.iter().map(|c| c.type_name.clone());
    let columns = names.iter().cloned().zip(types).collect();
    let mut found = Read { columns, rows: Vec::new(), applied: None };
    // The brackets of the array.
    let mut size = 2;
    loop {
        for values in batch.values() {
            if found.rows.len() == max_rows {
                found.applied = Some(LIMIT_CONFIG_ROWS);
                break;
            }
            let (row, len) = json_row(&names, values)?;
            // With its comma.
            let len = len + 1;
            if size + len as u64 > max_bytes.0 {
                found.applied = Some(max_bytes.1);
                break;
            }
            size += len as u64;
            found.rows.push(row);
        }
        on_batch(found.rows.len() as u64);
        if batch.cursor == 0 {
            return Ok(found);
        }
        if found.applied.is_some() {
            // The answer is whole either way, and a cursor that nobody reads ends by itself.
            let _ = exec.kill(batch.cursor);
            return Ok(found);
        }
        let left = max_rows - found.rows.len();
        batch = exec.next(batch.cursor, left.saturating_add(1)).map_err(|e| e.errmsg)?;
    }
}

/// The first words a statement of the `sql` tool may start with: it only reads (025 FR-075). The node refuses
/// the others too; the tool refuses them before sending anything.
const SQL_READS: &[&str] = &["select", "with", "explain", "show", "values", "table"];

/// The first word of a statement past its blanks and comments, read as the node's tokenizer reads them: `--` to the
/// end of the line, and `/* */` nested (`/* a /* b */ c */` is one comment). A comment that does not end leaves no
/// word, and so does anything else first (a non-ASCII blank, a `(`): the tool then refuses rather than guess.
fn first_sql_word(query: &str) -> String {
    let b = query.as_bytes();
    let mut i = 0;
    loop {
        while b.get(i).is_some_and(u8::is_ascii_whitespace) {
            i += 1;
        }
        if b[i..].starts_with(b"--") {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else if b[i..].starts_with(b"/*") {
            let mut depth = 1usize;
            i += 2;
            while i < b.len() && depth > 0 {
                if b[i..].starts_with(b"/*") {
                    depth += 1;
                    i += 2;
                } else if b[i..].starts_with(b"*/") {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            if depth > 0 {
                return String::new();
            }
        } else {
            break;
        }
    }
    // `i` is past ASCII bytes only, or just after a comment's ASCII end: a boundary of a character.
    query.get(i..).unwrap_or_default().chars().take_while(char::is_ascii_alphabetic).collect()
}

/// Refuses a statement of the `sql` tool that does not read, by its first word outside comments.
fn read_only_sql(query: &str) -> Result<(), Failure> {
    let word = first_sql_word(query);
    if SQL_READS.contains(&word.to_ascii_lowercase().as_str()) {
        Ok(())
    } else {
        Err(format!(
            "the sql tool only reads: a statement starts with {}",
            SQL_READS.iter().map(|w| w.to_ascii_uppercase()).collect::<Vec<_>>().join(", ")
        ))
    }
}

/// Runs the tool with `args`, already checked against its schema. `on_batch` gets how many rows it has after each batch, for
/// `notifications/progress` (FR-026).
///
/// # Errors
///
/// The message of a statement that does not read or that fails.
pub fn sql<E: Executor + ?Sized>(
    exec: &mut E,
    limits: Limits,
    args: &Object,
    on_batch: &mut dyn FnMut(u64),
) -> Result<Output, Failure> {
    let text = |name: &str| args.get(name).and_then(Value::as_str).unwrap_or_default();
    read_only_sql(text(STATEMENT))?;
    let max_rows = usize::try_from(limits.max_rows).unwrap_or(usize::MAX);
    let asked = args.get(BYTES).and_then(Value::as_u64).filter(|n| *n < limits.max_bytes);
    let max_bytes = asked.map_or((limits.max_bytes, LIMIT_CONFIG_BYTES), |n| (n, LIMIT_TOOL_BYTES));
    let ask = Ask {
        text: text(STATEMENT).to_owned(),
        values: args.get(PARAMETERS).map_or_else(|| Ok(Vec::new()), parameters)?,
        // One more than fit says whether there are more.
        batch: max_rows.saturating_add(1),
        limit: Some(limits.max_time_ms).filter(|n| *n > 0),
        // What starts as a read can still write, as a function does: its transaction does not let it.
        read_only: true,
    };
    let found = read(exec, text(DATABASE), ask, (max_rows, max_bytes), on_batch)?;
    let count = found.rows.len();
    let more = if found.applied.is_some() { " There are more that do not fit." } else { "" };
    let column = |(name, kind): (String, String)| {
        let mut o = Object::new();
        o.insert("name", name);
        o.insert("type", kind);
        Value::Object(o)
    };
    let rows = Value::Array(found.rows);
    let data = to_string(&rows).map_err(|e| format!("{e:?}"))?;
    let mut structured = Object::new();
    structured.insert("columns", Value::Array(found.columns.into_iter().map(column).collect()));
    structured.insert("rows", rows);
    structured.insert("count", Value::Number(Number::UInt(count as u64)));
    let applied = found.applied.into_iter().map(Value::from).collect();
    structured.insert("appliedLimits", Value::Array(applied));
    Ok(Output { summary: format!("Returning {count} rows.{more}"), data, structured })
}
