//! The Flight SQL service of the node as a state machine without I/O (025 FR-076): the server gives it the method
//! and the messages of a gRPC call and sends what it answers; the statements run in a [`FlightEngine`].
//!
//! A query's ticket carries its text, so any node can serve it. Prepared statements are the connection's, by a
//! handle the service gives, with the values `DoPut` binds to their parameters. Writes (`CommandStatementUpdate`,
//! a `DoPut` of a write or of an ingestion) are refused: the SQL of the node only reads.

use std::rc::Rc;
use teseladb_columns::hash_table::HashMap;

use teseladb_columns::array::{
    Array, ArrayRef, BinaryArray, BooleanArray, Date32Array, Date64Array, Decimal128Array,
    FixedSizeBinaryArray, Float32Array, Float64Array, Int8Array, Int16Array, Int32Array,
    Int64Array, LargeBinaryArray, LargeStringArray, RecordBatch, StringArray, StringViewArray,
    TimestampMicrosecondArray, TimestampMillisecondArray, TimestampNanosecondArray,
    TimestampSecondArray, UInt8Array, UInt16Array, UInt32Array, UInt64Array, UnionArray,
    make_array, new_empty_array,
};
use teseladb_columns::buffer::ScalarBuffer;
use teseladb_columns::ipc::{
    CONTINUATION, END_OF_STREAM, EncodedMessage, StreamItem, StreamReader, batch_messages,
    schema_message,
};
use teseladb_columns::schema::{DataType, Field, Schema, SchemaRef, UnionFields, UnionMode};
use teseladb_http::grpc::{Code, Status};

use super::messages::{
    Action, CANCEL_STATUS_CANCELLED, CancelFlightInfoRequest, Command, DESCRIPTOR_CMD, FlightData,
    FlightDescriptor, FlightEndpoint, FlightInfo, Handshake, Ticket, cancel_result, put_result,
    schema_result,
};
use crate::types::Value;

/// The rows of a statement, batch by batch.
pub type Batches = Box<dyn Iterator<Item = Result<RecordBatch, Status>>>;

/// A table as the catalog lists it.
#[derive(Clone, Debug)]
pub struct TableEntry {
    /// The database it is in, a schema of Flight SQL.
    pub schema: String,
    /// Its name.
    pub name: String,
    /// `TABLE` or `VIEW`.
    pub kind: String,
    /// Its columns.
    pub columns: SchemaRef,
}

/// A value of the service's own information.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InfoValue {
    /// Text.
    Text(String),
    /// A boolean.
    Bool(bool),
    /// An integer.
    Int(i64),
    /// A 32-bit integer: an enumeration of Flight SQL or a bit mask of them (`int32_bitmask`).
    Int32(i32),
}

/// The node, as Flight SQL sees it.
pub trait FlightEngine {
    /// The columns a statement gives, without running it; its parameters are taken as NULL.
    fn describe(&mut self, sql: &str) -> Result<SchemaRef, Status>;
    /// How many parameters (`$1`, `$2`…) a statement takes, refused past what the node takes.
    fn parameters(&self, sql: &str) -> Result<usize, Status>;
    /// Runs a statement with the values of its parameters: the schema of its rows, as its cursor gives it, and its
    /// batches.
    fn run(&mut self, sql: &str, parameters: &[Value]) -> Result<(SchemaRef, Batches), Status>;
    /// The name of the node's one catalog.
    fn catalog(&self) -> String;
    /// The databases the user can list.
    fn schemas(&mut self) -> Vec<String>;
    /// The tables the user can list.
    fn tables(&mut self) -> Vec<TableEntry>;
    /// The information the service gives of itself, by the identifiers of Flight SQL.
    fn info(&self) -> Vec<(u32, InfoValue)>;
}

/// The actions the service takes.
pub const ACTION_CREATE_PREPARED: &str = "CreatePreparedStatement";
/// See [`ACTION_CREATE_PREPARED`].
pub const ACTION_CLOSE_PREPARED: &str = "ClosePreparedStatement";
/// See [`ACTION_CREATE_PREPARED`]: cancels the work of a flight, which on the node is the `DoGet` of its ticket.
pub const ACTION_CANCEL: &str = "CancelFlightInfo";
/// The kinds of tables.
const TABLE_TYPES: [&str; 2] = ["TABLE", "VIEW"];

/// What a call answers.
pub enum Answer {
    /// Messages, then the status `OK`.
    Messages(Vec<Vec<u8>>),
    /// A stream of `FlightData`, taken message by message so that a large result is not held whole.
    Stream(FlightStream),
    /// `CancelFlightInfo`: the server stops each `DoGet` of the connection whose ticket is among `tickets`, then
    /// sends `reply` with the status `OK`. A statement runs only while its `DoGet` streams, so once those stop the
    /// flight's work is done: the reply says `CANCELLED` whether one was running or not.
    Cancel {
        /// The tickets of the flight's endpoints.
        tickets: Vec<Vec<u8>>,
        /// The `Result` with the `CancelFlightInfoResult`.
        reply: Vec<Vec<u8>>,
    },
}

/// The `FlightData` messages of a result: its schema, then the messages of each batch.
pub struct FlightStream {
    schema: Option<SchemaRef>,
    batches: Batches,
    queued: std::vec::IntoIter<EncodedMessage>,
}

fn flight_data(message: EncodedMessage) -> Vec<u8> {
    FlightData {
        descriptor: None,
        data_header: message.metadata,
        app_metadata: Vec::new(),
        data_body: message.body,
    }
    .encode()
}

fn internal(e: impl std::fmt::Display) -> Status {
    Status::new(Code::Internal, e.to_string())
}

impl FlightStream {
    fn new(schema: SchemaRef, batches: Batches) -> FlightStream {
        FlightStream { schema: Some(schema), batches, queued: Vec::new().into_iter() }
    }

    /// The next message, an error that ends the stream with its status, or `None` at its end.
    pub fn next_message(&mut self) -> Option<Result<Vec<u8>, Status>> {
        if let Some(schema) = self.schema.take() {
            return Some(schema_message(&schema).map(flight_data).map_err(internal));
        }
        loop {
            if let Some(message) = self.queued.next() {
                return Some(Ok(flight_data(message)));
            }
            match self.batches.next()? {
                Err(status) => return Some(Err(status)),
                Ok(batch) => match batch_messages(&batch) {
                    Ok(messages) => self.queued = messages.into_iter(),
                    Err(e) => return Some(Err(internal(e))),
                },
            }
        }
    }
}

/// The most prepared statements a connection keeps open: a client that never closes them is refused more instead of
/// growing the node's memory.
pub const MAX_PREPARED: usize = 1_000;
/// The most bytes of text the prepared statements of a connection hold together.
pub const MAX_PREPARED_BYTES: usize = 64 << 20;
/// The most bytes of a pattern of `LIKE` of a catalog command: matching costs the pattern's length times each
/// name's, for every name of the catalog.
pub const MAX_PATTERN: usize = 1_024;

/// Refuses a catalog command whose patterns pass [`MAX_PATTERN`].
fn check_patterns(command: &Command) -> Result<(), Status> {
    let patterns = match command {
        Command::GetDbSchemas { pattern, .. } => [pattern.as_deref(), None],
        Command::GetTables { schema_pattern, table_pattern, .. } => {
            [schema_pattern.as_deref(), table_pattern.as_deref()]
        }
        _ => [None, None],
    };
    if patterns.iter().flatten().any(|p| p.len() > MAX_PATTERN) {
        return Err(Status::new(
            Code::InvalidArgument,
            format!("a pattern has {MAX_PATTERN} bytes at most"),
        ));
    }
    Ok(())
}

/// A prepared statement: its text and the values `DoPut` bound to its parameters.
struct Prepared {
    sql: String,
    parameters: Vec<Value>,
}

/// The bytes a value holds, as counted against [`MAX_PREPARED_BYTES`].
fn weight(value: &Value) -> usize {
    std::mem::size_of::<Value>()
        + match value {
            Value::Utf8(s) | Value::Json(s) => s.len(),
            Value::Binary(b) => b.len(),
            Value::List(items) => items.iter().map(weight).sum(),
            _ => 0,
        }
}

impl Prepared {
    fn bytes(&self) -> usize {
        self.sql.len() + self.parameters.iter().map(weight).sum::<usize>()
    }
}

/// The prepared statements of a connection.
#[derive(Default)]
pub struct FlightService {
    prepared: HashMap<Vec<u8>, Prepared>,
    next_handle: u64,
}

fn too_many_prepared() -> Status {
    Status::new(
        Code::ResourceExhausted,
        format!(
            "a connection keeps {MAX_PREPARED} prepared statements and {MAX_PREPARED_BYTES} bytes of their \
             text and parameters at most: close some first"
        ),
    )
}

/// The schema of the parameters of a statement that takes `count`: `$1`, `$2`… The node does not know their types
/// before they come, so each is announced as text, as the BI port announces a parameter whose type the client did
/// not give; `DoPut` takes each value with the type it comes with.
fn parameter_schema(count: usize) -> Schema {
    Schema::new(
        (1..=count).map(|i| Field::new(format!("${i}"), DataType::Utf8, true)).collect::<Vec<_>>(),
    )
}

fn invalid(message: impl Into<String>) -> Status {
    Status::new(Code::InvalidArgument, message)
}

/// The batches of the parameters a `DoPut` sends: its `FlightData` read back as a stream of the exchange format.
/// A client sends each message's metadata as the format writes it, which need not be padded to 8 bytes as a stream
/// has it: the reader gets it padded.
fn parameter_batches(data: &[FlightData]) -> Result<Vec<RecordBatch>, Status> {
    let mut reader = StreamReader::default();
    for d in data.iter().filter(|d| !d.data_header.is_empty()) {
        let padded = d.data_header.len().next_multiple_of(8);
        let len = i32::try_from(padded).map_err(|_| invalid("a parameter message too large"))?;
        reader.push(&CONTINUATION.to_le_bytes());
        reader.push(&len.to_le_bytes());
        reader.push(&d.data_header);
        reader.push(&vec![0; padded - d.data_header.len()]);
        reader.push(&d.data_body);
    }
    reader.push(&END_OF_STREAM);
    let mut batches = Vec::new();
    loop {
        match reader.next_item().map_err(|e| invalid(e.to_string()))? {
            Some(StreamItem::Schema(_)) => {}
            Some(StreamItem::Batch(batch)) => batches.push(batch),
            Some(StreamItem::End) => return Ok(batches),
            None => return Err(invalid("a parameter message cut short")),
        }
    }
}

/// The value of `column` at `row` as a parameter: integers as Int64, floats as Float64, text, bytes (twelve of a
/// fixed size as an ObjectId, the node's type of them), decimals, dates and instants.
fn parameter_value(column: &dyn Array, row: usize) -> Result<Value, Status> {
    if column.is_null(row) {
        return Ok(Value::Null);
    }
    let any = column.as_any();
    macro_rules! int {
        ($($kind:ty),*) => {
            $(if let Some(a) = any.downcast_ref::<$kind>() {
                return Ok(Value::Int64(i64::from(a.value(row))));
            })*
        };
    }
    int!(Int8Array, Int16Array, Int32Array, Int64Array, UInt8Array, UInt16Array, UInt32Array);
    if let Some(a) = any.downcast_ref::<UInt64Array>() {
        return i64::try_from(a.value(row))
            .map(Value::Int64)
            .map_err(|_| invalid("a parameter past the largest integer"));
    }
    if let Some(a) = any.downcast_ref::<Float32Array>() {
        return Ok(Value::Float64(f64::from(a.value(row))));
    }
    if let Some(a) = any.downcast_ref::<Float64Array>() {
        return Ok(Value::Float64(a.value(row)));
    }
    if let Some(a) = any.downcast_ref::<BooleanArray>() {
        return Ok(Value::Bool(a.value(row)));
    }
    if let Some(a) = any.downcast_ref::<StringArray>() {
        return Ok(Value::Utf8(a.value(row).to_owned()));
    }
    if let Some(a) = any.downcast_ref::<LargeStringArray>() {
        return Ok(Value::Utf8(a.value(row).to_owned()));
    }
    if let Some(a) = any.downcast_ref::<StringViewArray>() {
        return Ok(Value::Utf8(a.value(row).to_owned()));
    }
    if let Some(a) = any.downcast_ref::<BinaryArray>() {
        return Ok(Value::Binary(a.value(row).to_vec()));
    }
    if let Some(a) = any.downcast_ref::<LargeBinaryArray>() {
        return Ok(Value::Binary(a.value(row).to_vec()));
    }
    if let Some(a) = any.downcast_ref::<FixedSizeBinaryArray>() {
        let bytes = a.value(row);
        return Ok(<[u8; 12]>::try_from(bytes)
            .map_or_else(|_| Value::Binary(bytes.to_vec()), Value::ObjectId));
    }
    if let Some(a) = any.downcast_ref::<Decimal128Array>() {
        let DataType::Decimal128(_, scale) = column.data_type() else {
            return Err(invalid("a decimal parameter without its scale"));
        };
        let scale =
            u8::try_from(*scale).map_err(|_| invalid("a decimal parameter of negative scale"))?;
        return Ok(Value::Decimal { unscaled: a.value(row), scale });
    }
    if let Some(a) = any.downcast_ref::<Date32Array>() {
        return Ok(Value::Date(a.value(row)));
    }
    if let Some(a) = any.downcast_ref::<Date64Array>() {
        return Ok(Value::Timestamp(a.value(row).saturating_mul(1_000)));
    }
    if let Some(a) = any.downcast_ref::<TimestampSecondArray>() {
        return Ok(Value::Timestamp(a.value(row).saturating_mul(1_000_000)));
    }
    if let Some(a) = any.downcast_ref::<TimestampMillisecondArray>() {
        return Ok(Value::Timestamp(a.value(row).saturating_mul(1_000)));
    }
    if let Some(a) = any.downcast_ref::<TimestampMicrosecondArray>() {
        return Ok(Value::Timestamp(a.value(row)));
    }
    if let Some(a) = any.downcast_ref::<TimestampNanosecondArray>() {
        return Ok(Value::Timestamp(a.value(row).div_euclid(1_000)));
    }
    Err(invalid(format!("a parameter of type {:?} is not taken", column.data_type())))
}

fn decode_error(e: super::proto::DecodeError) -> Status {
    Status::new(Code::InvalidArgument, e.to_string())
}

fn only_one(messages: &[Vec<u8>]) -> Result<&[u8], Status> {
    match messages {
        [one] => Ok(one),
        _ => Err(Status::new(Code::InvalidArgument, "the method takes one message")),
    }
}

fn read_only() -> Status {
    Status::new(Code::Unimplemented, "the SQL of the node only reads")
}

/// The schema of a message as `FlightInfo` and `SchemaResult` carry it: the stream's form of its message.
fn schema_bytes(schema: &Schema) -> Result<Vec<u8>, Status> {
    let mut out = Vec::new();
    schema_message(schema).map_err(internal)?.encapsulate(&mut out);
    Ok(out)
}

/// The character that makes the next one of a pattern match itself, which the port announces as its
/// `SQL_SEARCH_STRING_ESCAPE`: the drivers of BI tools escape the `_` of a name they look up exactly with it.
pub const PATTERN_ESCAPE: char = '\\';

/// A part of a pattern of `LIKE`.
enum Part {
    /// `%`: any run.
    Any,
    /// `_`: one character.
    One,
    /// A character that matches itself.
    Char(char),
}

/// Whether `name` matches a pattern of `LIKE`: `%` any run, `_` one character, and [`PATTERN_ESCAPE`] before a
/// character makes it match itself (a last escape alone matches itself).
pub fn like(pattern: &str, name: &str) -> bool {
    let mut parts = Vec::new();
    let mut chars = pattern.chars();
    while let Some(c) = chars.next() {
        parts.push(match c {
            '%' => Part::Any,
            '_' => Part::One,
            PATTERN_ESCAPE => Part::Char(chars.next().unwrap_or(PATTERN_ESCAPE)),
            c => Part::Char(c),
        });
    }
    let n: Vec<char> = name.chars().collect();
    // Dynamic programming over (pattern position, name position).
    let mut row = vec![false; n.len() + 1];
    row[0] = true;
    for part in &parts {
        let mut next = vec![false; n.len() + 1];
        match part {
            Part::Any => {
                let mut any = false;
                for j in 0..=n.len() {
                    any = any || row[j];
                    next[j] = any;
                }
            }
            Part::One | Part::Char(_) => {
                for j in 1..=n.len() {
                    let fits = match part {
                        Part::Char(c) => *c == n[j - 1],
                        Part::One | Part::Any => true,
                    };
                    next[j] = row[j - 1] && fits;
                }
            }
        }
        row = next;
    }
    row[n.len()]
}

fn text(values: Vec<Option<String>>) -> ArrayRef {
    Rc::new(StringArray::from(values))
}

fn batch(fields: Vec<Field>, columns: Vec<ArrayRef>) -> Result<RecordBatch, Status> {
    RecordBatch::try_new(Rc::new(Schema::new(fields)), columns).map_err(internal)
}

fn one_batch(batch: RecordBatch) -> FlightStream {
    FlightStream::new(batch.schema(), Box::new(std::iter::once(Ok(batch))))
}

/// The types of the union of `CommandGetSqlInfo`'s values, as Flight SQL fixes them.
fn info_union_fields() -> UnionFields {
    let list = DataType::List(Rc::new(Field::new("item", DataType::Utf8, true)));
    let int_list = DataType::List(Rc::new(Field::new("item", DataType::Int32, true)));
    let entries = Field::new(
        "entries",
        DataType::Struct(
            vec![Field::new("key", DataType::Int32, false), Field::new("value", int_list, true)]
                .into(),
        ),
        false,
    );
    UnionFields::try_new(
        vec![0, 1, 2, 3, 4, 5],
        vec![
            Field::new("string_value", DataType::Utf8, false),
            Field::new("bool_value", DataType::Boolean, false),
            Field::new("bigint_value", DataType::Int64, false),
            Field::new("int32_bitmask", DataType::Int32, false),
            Field::new("string_list", list, false),
            Field::new("int32_to_int32_list_map", DataType::Map(Rc::new(entries), false), false),
        ],
    )
    .expect("the union of Flight SQL's information is valid")
}

impl FlightService {
    /// Answers a call of `method` with its messages.
    pub fn call(
        &mut self,
        method: &str,
        messages: &[Vec<u8>],
        engine: &mut dyn FlightEngine,
    ) -> Result<Answer, Status> {
        match method {
            "Handshake" => {
                let mut out = Vec::new();
                for m in messages {
                    let h = Handshake::decode(m).map_err(decode_error)?;
                    out.push(
                        Handshake { protocol_version: h.protocol_version, payload: h.payload }
                            .encode(),
                    );
                }
                Ok(Answer::Messages(out))
            }
            "GetFlightInfo" => {
                let descriptor =
                    FlightDescriptor::decode(only_one(messages)?).map_err(decode_error)?;
                Ok(Answer::Messages(vec![self.flight_info(descriptor, engine)?.encode()]))
            }
            "GetSchema" => {
                let descriptor =
                    FlightDescriptor::decode(only_one(messages)?).map_err(decode_error)?;
                let info = self.flight_info(descriptor, engine)?;
                Ok(Answer::Messages(vec![schema_result(&info.schema)]))
            }
            "DoGet" => {
                let ticket = Ticket::decode(only_one(messages)?).map_err(decode_error)?;
                let command = Command::from_any(&ticket.ticket).map_err(decode_error)?;
                Ok(Answer::Stream(self.stream(&command, engine)?))
            }
            "DoAction" => {
                let action = Action::decode(only_one(messages)?).map_err(decode_error)?;
                self.action(&action, engine)
            }
            "ListActions" => {
                let types = [
                    (
                        ACTION_CREATE_PREPARED,
                        "Prepares a statement: its handle and the schema of its rows.",
                    ),
                    (ACTION_CLOSE_PREPARED, "Closes a prepared statement."),
                    (ACTION_CANCEL, "Stops the streams of a flight's tickets on this connection."),
                ];
                let out = types
                    .iter()
                    .map(|(kind, description)| {
                        let mut w = super::proto::Writer::default();
                        w.str(1, kind).str(2, description);
                        w.out
                    })
                    .collect();
                Ok(Answer::Messages(out))
            }
            "DoPut" => self.put(messages, engine),
            "DoExchange" => Err(read_only()),
            other => {
                Err(Status::new(Code::Unimplemented, format!("the method {other} is not served")))
            }
        }
    }

    fn flight_info(
        &mut self,
        descriptor: FlightDescriptor,
        engine: &mut dyn FlightEngine,
    ) -> Result<FlightInfo, Status> {
        if descriptor.kind != super::messages::DESCRIPTOR_CMD {
            return Err(Status::new(Code::InvalidArgument, "a flight is asked for by its command"));
        }
        let command = Command::from_any(&descriptor.cmd).map_err(decode_error)?;
        let (schema, ticket) = match &command {
            Command::StatementQuery { query } => {
                let schema = engine.describe(query)?;
                (schema, Command::TicketStatementQuery { handle: query.as_bytes().to_vec() })
            }
            Command::PreparedStatementQuery { handle } => {
                let sql = self.prepared_sql(handle)?;
                (engine.describe(&sql)?, command.clone())
            }
            Command::StatementUpdate { .. } | Command::PreparedStatementUpdate { .. } => {
                return Err(read_only());
            }
            Command::GetCatalogs
            | Command::GetDbSchemas { .. }
            | Command::GetTables { .. }
            | Command::GetTableTypes
            | Command::GetSqlInfo { .. } => {
                (self.metadata(&command, engine)?.schema(), command.clone())
            }
            _ => return Err(Status::new(Code::Unimplemented, "a command the node does not serve")),
        };
        Ok(FlightInfo {
            schema: schema_bytes(&schema)?,
            descriptor: Some(descriptor),
            endpoints: vec![FlightEndpoint {
                ticket: Ticket { ticket: ticket.to_any() },
                locations: Vec::new(),
            }],
            total_records: -1,
            total_bytes: -1,
            ordered: false,
        })
    }

    fn prepared_sql(&self, handle: &[u8]) -> Result<String, Status> {
        self.statement(handle).map(|p| p.sql.clone())
    }

    fn statement(&self, handle: &[u8]) -> Result<&Prepared, Status> {
        self.prepared
            .get(handle)
            .ok_or_else(|| Status::new(Code::NotFound, "no prepared statement with that handle"))
    }

    /// `DoPut`: binds the values of the parameters of a prepared statement (`CommandPreparedStatementQuery` on the
    /// first message), which its next `GetFlightInfo` and `DoGet` run with; no rows unbind them. One set of values
    /// per execution: several rows are refused rather than run as several statements. A write is refused.
    fn put(
        &mut self,
        messages: &[Vec<u8>],
        engine: &mut dyn FlightEngine,
    ) -> Result<Answer, Status> {
        let data = messages
            .iter()
            .map(|m| FlightData::decode(m).map_err(decode_error))
            .collect::<Result<Vec<_>, _>>()?;
        let descriptor = data
            .first()
            .and_then(|d| d.descriptor.as_ref())
            .ok_or_else(|| invalid("the first message of DoPut names its command"))?;
        if descriptor.kind != DESCRIPTOR_CMD {
            return Err(invalid("DoPut names its command"));
        }
        let handle = match Command::from_any(&descriptor.cmd).map_err(decode_error)? {
            Command::PreparedStatementQuery { handle } => handle,
            Command::StatementUpdate { .. }
            | Command::PreparedStatementUpdate { .. }
            | Command::Other(_) => return Err(read_only()),
            _ => return Err(invalid("DoPut takes the parameters of a prepared statement")),
        };
        let count = engine.parameters(&self.statement(&handle)?.sql)?;
        let batches = parameter_batches(&data)?;
        let rows: usize = batches.iter().map(RecordBatch::num_rows).sum();
        let parameters = match batches.iter().find(|b| b.num_rows() > 0) {
            None => Vec::new(),
            Some(_) if rows > 1 => {
                return Err(invalid("one set of parameters per execution of a query"));
            }
            Some(batch) if batch.num_columns() != count => {
                return Err(invalid(format!(
                    "the statement takes {count} parameters, not {}",
                    batch.num_columns()
                )));
            }
            Some(batch) => batch
                .columns()
                .iter()
                .map(|c| parameter_value(c.as_ref(), 0))
                .collect::<Result<Vec<_>, _>>()?,
        };
        let others: usize =
            self.prepared.iter().filter(|(h, _)| **h != handle).map(|(_, p)| p.bytes()).sum();
        let prepared = self
            .prepared
            .get_mut(&handle)
            .ok_or_else(|| Status::new(Code::NotFound, "no prepared statement with that handle"))?;
        let new_bytes = prepared.sql.len() + parameters.iter().map(weight).sum::<usize>();
        if others.saturating_add(new_bytes) > MAX_PREPARED_BYTES {
            return Err(too_many_prepared());
        }
        prepared.parameters = parameters;
        Ok(Answer::Messages(vec![put_result(&handle)]))
    }

    fn stream(
        &mut self,
        command: &Command,
        engine: &mut dyn FlightEngine,
    ) -> Result<FlightStream, Status> {
        match command {
            Command::TicketStatementQuery { handle } => {
                let sql = std::str::from_utf8(handle).map_err(|_| {
                    Status::new(Code::InvalidArgument, "a ticket that is not a query")
                })?;
                // The stream's schema is the one its cursor gives: planned once, and the batches' own.
                let (schema, batches) = engine.run(sql, &[])?;
                Ok(FlightStream::new(schema, batches))
            }
            Command::PreparedStatementQuery { handle } => {
                let prepared = self.statement(handle)?;
                let (schema, batches) = engine.run(&prepared.sql, &prepared.parameters)?;
                Ok(FlightStream::new(schema, batches))
            }
            Command::StatementUpdate { .. } | Command::PreparedStatementUpdate { .. } => {
                Err(read_only())
            }
            _ => Ok(one_batch(self.metadata(command, engine)?)),
        }
    }

    /// The batch of a command of the catalog.
    fn metadata(
        &mut self,
        command: &Command,
        engine: &mut dyn FlightEngine,
    ) -> Result<RecordBatch, Status> {
        check_patterns(command)?;
        let catalog = engine.catalog();
        let catalog_matches = |c: &Option<String>| c.as_deref().is_none_or(|c| c == catalog);
        match command {
            Command::GetCatalogs => batch(
                vec![Field::new("catalog_name", DataType::Utf8, false)],
                vec![text(vec![Some(catalog.clone())])],
            ),
            Command::GetTableTypes => batch(
                vec![Field::new("table_type", DataType::Utf8, false)],
                vec![text(TABLE_TYPES.iter().map(|t| Some((*t).to_owned())).collect())],
            ),
            Command::GetDbSchemas { catalog: c, pattern } => {
                let schemas: Vec<String> = if catalog_matches(c) {
                    engine
                        .schemas()
                        .into_iter()
                        .filter(|s| pattern.as_deref().is_none_or(|p| like(p, s)))
                        .collect()
                } else {
                    Vec::new()
                };
                batch(
                    vec![
                        Field::new("catalog_name", DataType::Utf8, true),
                        Field::new("db_schema_name", DataType::Utf8, false),
                    ],
                    vec![
                        text(vec![Some(catalog.clone()); schemas.len()]),
                        text(schemas.into_iter().map(Some).collect()),
                    ],
                )
            }
            Command::GetTables {
                catalog: c,
                schema_pattern,
                table_pattern,
                table_types,
                include_schema,
            } => {
                let tables: Vec<TableEntry> = if catalog_matches(c) {
                    engine
                        .tables()
                        .into_iter()
                        .filter(|t| schema_pattern.as_deref().is_none_or(|p| like(p, &t.schema)))
                        .filter(|t| table_pattern.as_deref().is_none_or(|p| like(p, &t.name)))
                        .filter(|t| table_types.is_empty() || table_types.contains(&t.kind))
                        .collect()
                } else {
                    Vec::new()
                };
                let mut fields = vec![
                    Field::new("catalog_name", DataType::Utf8, true),
                    Field::new("db_schema_name", DataType::Utf8, true),
                    Field::new("table_name", DataType::Utf8, false),
                    Field::new("table_type", DataType::Utf8, false),
                ];
                let mut columns = vec![
                    text(vec![Some(catalog.clone()); tables.len()]),
                    text(tables.iter().map(|t| Some(t.schema.clone())).collect()),
                    text(tables.iter().map(|t| Some(t.name.clone())).collect()),
                    text(tables.iter().map(|t| Some(t.kind.clone())).collect()),
                ];
                if *include_schema {
                    let schemas = tables
                        .iter()
                        .map(|t| schema_bytes(&t.columns))
                        .collect::<Result<Vec<_>, _>>()?;
                    fields.push(Field::new("table_schema", DataType::Binary, false));
                    columns.push(Rc::new(BinaryArray::from(
                        schemas.iter().map(Vec::as_slice).collect::<Vec<_>>(),
                    )));
                }
                batch(fields, columns)
            }
            Command::GetSqlInfo { info } => {
                let all = engine.info();
                let chosen: Vec<&(u32, InfoValue)> =
                    all.iter().filter(|(id, _)| info.is_empty() || info.contains(id)).collect();
                let mut type_ids = Vec::with_capacity(chosen.len());
                let mut offsets = Vec::with_capacity(chosen.len());
                let (mut texts, mut bools, mut ints) = (Vec::new(), Vec::new(), Vec::new());
                let mut int32s = Vec::new();
                for (_, value) in &chosen {
                    let (id, at) = match value {
                        InfoValue::Text(s) => {
                            texts.push(s.clone());
                            (0i8, texts.len() - 1)
                        }
                        InfoValue::Bool(b) => {
                            bools.push(*b);
                            (1, bools.len() - 1)
                        }
                        InfoValue::Int(i) => {
                            ints.push(*i);
                            (2, ints.len() - 1)
                        }
                        InfoValue::Int32(i) => {
                            int32s.push(*i);
                            (3, int32s.len() - 1)
                        }
                    };
                    type_ids.push(id);
                    offsets.push(i32::try_from(at).map_err(internal)?);
                }
                let fields = info_union_fields();
                let mut children: Vec<ArrayRef> = vec![
                    Rc::new(StringArray::from(texts)),
                    Rc::new(teseladb_columns::array::BooleanArray::from(bools)),
                    Rc::new(teseladb_columns::array::Int64Array::from(ints)),
                    Rc::new(Int32Array::from(int32s)),
                ];
                for (_, f) in fields.iter().skip(4) {
                    children.push(new_empty_array(f.data_type()));
                }
                let union = UnionArray::try_new(
                    fields.clone(),
                    ScalarBuffer::from(type_ids),
                    Some(ScalarBuffer::from(offsets)),
                    children,
                )
                .map_err(internal)?;
                batch(
                    vec![
                        Field::new("info_name", DataType::UInt32, false),
                        Field::new("value", DataType::Union(fields, UnionMode::Dense), false),
                    ],
                    vec![
                        Rc::new(UInt32Array::from(
                            chosen.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
                        )),
                        make_array(union.into()),
                    ],
                )
            }
            _ => Err(Status::new(Code::Unimplemented, "a command the node does not serve")),
        }
    }

    /// An action, by its type first: a type the node does not take (`CloseSession`, the transactions, the old
    /// `CancelQuery`) is `UNIMPLEMENTED` whatever its body, as clients expect of an action not served (some send
    /// `CloseSession` when they disconnect and skip only that status); only a known type's body is read.
    fn action(&mut self, action: &Action, engine: &mut dyn FlightEngine) -> Result<Answer, Status> {
        if action.kind == ACTION_CANCEL {
            // Its body is the request itself, not a command in an `Any`.
            let request = CancelFlightInfoRequest::decode(&action.body).map_err(decode_error)?;
            let tickets = request.info.endpoints.into_iter().map(|e| e.ticket.ticket).collect();
            let reply = vec![Action::result(&cancel_result(CANCEL_STATUS_CANCELLED))];
            return Ok(Answer::Cancel { tickets, reply });
        }
        if ![ACTION_CREATE_PREPARED, ACTION_CLOSE_PREPARED].contains(&action.kind.as_str()) {
            return Err(Status::new(
                Code::Unimplemented,
                format!("the action {} is not served", action.kind),
            ));
        }
        self.prepared_action(action, engine).map(Answer::Messages)
    }

    /// The actions of prepared statements, whose body is a command in its `Any`.
    fn prepared_action(
        &mut self,
        action: &Action,
        engine: &mut dyn FlightEngine,
    ) -> Result<Vec<Vec<u8>>, Status> {
        let command = Command::from_any(&action.body).map_err(decode_error)?;
        match (action.kind.as_str(), command) {
            (ACTION_CREATE_PREPARED, Command::CreatePreparedStatementRequest { query }) => {
                let held: usize = self.prepared.values().map(Prepared::bytes).sum();
                if self.prepared.len() >= MAX_PREPARED
                    || held.saturating_add(query.len()) > MAX_PREPARED_BYTES
                {
                    return Err(too_many_prepared());
                }
                let count = engine.parameters(&query)?;
                let schema = engine.describe(&query)?;
                // No parameters, no schema of them: the field stays empty, as for a statement that takes none.
                let parameter_schema =
                    if count == 0 { Vec::new() } else { schema_bytes(&parameter_schema(count))? };
                self.next_handle += 1;
                let handle = format!("p{}", self.next_handle).into_bytes();
                self.prepared
                    .insert(handle.clone(), Prepared { sql: query, parameters: Vec::new() });
                let result = Command::CreatePreparedStatementResult {
                    handle,
                    dataset_schema: schema_bytes(&schema)?,
                    parameter_schema,
                };
                Ok(vec![Action::result(&result.to_any())])
            }
            (ACTION_CLOSE_PREPARED, Command::ClosePreparedStatementRequest { handle }) => {
                self.prepared.remove(&handle);
                Ok(Vec::new())
            }
            (kind, _) => Err(Status::new(
                Code::InvalidArgument,
                format!("the action {kind} with that body is not served"),
            )),
        }
    }
}
