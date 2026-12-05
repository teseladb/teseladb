//! The Flight SQL service of the node as a state machine without I/O (025 FR-076): the server gives it the method
//! and the messages of a gRPC call and sends what it answers; the statements run in a [`FlightEngine`].
//!
//! A query's ticket carries its text, so any node can serve it. Prepared statements are the connection's, by a
//! handle the service gives, with the values `DoPut` binds to their parameters. Writes (`CommandStatementUpdate`,
//! a `DoPut` of a write or of an ingestion) are refused: the SQL of the node only reads.

use std::rc::Rc;
use teseladb_columns::hash_table::HashMap;

use teseladb_columns::array::{
    Array, BinaryArray, BooleanArray, Date32Array, Date64Array, Decimal128Array,
    FixedSizeBinaryArray, FixedSizeListArray, Float32Array, Float64Array, Int8Array, Int16Array,
    Int32Array, Int64Array, LargeBinaryArray, LargeListArray, LargeStringArray, ListArray,
    RecordBatch, StringArray, StringViewArray, TimestampMicrosecondArray,
    TimestampMillisecondArray, TimestampNanosecondArray, TimestampSecondArray, UInt8Array,
    UInt16Array, UInt32Array, UInt64Array,
};
use teseladb_columns::ipc::{
    CONTINUATION, END_OF_STREAM, EncodedMessage, StreamItem, StreamReader, batch_messages,
    schema_message,
};
use teseladb_columns::schema::{DataType, Field, Schema, SchemaRef};
use teseladb_http::grpc::{Code, Status};

use super::catalog::{self, check_patterns};
pub use super::catalog::{MAX_PATTERN, PATTERN_ESCAPE, like};
use super::messages::{
    Action, CANCEL_STATUS_CANCELLED, CancelFlightInfoRequest, Command, DESCRIPTOR_CMD, FlightData,
    FlightDescriptor, FlightEndpoint, FlightInfo, Handshake, PollInfo, Ticket, cancel_result,
    put_result, schema_result,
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
    /// The schema of the `count` parameters of a statement: `$1`, `$2`… of the types its plan infers, text where it
    /// cannot. By default all text.
    fn parameter_schema(&mut self, sql: &str, count: usize) -> Result<SchemaRef, Status> {
        let _ = sql;
        Ok(Rc::new(text_parameters(count)))
    }
    /// Runs a statement with the values of its parameters: the schema of its rows, as its cursor gives it, and its
    /// batches.
    fn run(&mut self, sql: &str, parameters: &[Value]) -> Result<(SchemaRef, Batches), Status>;
    /// The name of the node's one catalog.
    fn catalog(&self) -> String;
    /// The databases the user can list.
    fn schemas(&mut self) -> Vec<String>;
    /// The tables the user can list in the databases `schema` keeps that `table` keeps (it is given each table
    /// with no columns), each described with its columns only when `columns` is true: describing a table plans a
    /// statement on it, which a listing of names does not need.
    fn tables(
        &mut self,
        schema: &dyn Fn(&str) -> bool,
        table: &dyn Fn(&TableEntry) -> bool,
        columns: bool,
    ) -> Vec<TableEntry>;
    /// The information the service gives of itself, by the identifiers of Flight SQL.
    fn info(&self) -> Vec<(u32, InfoValue)>;
}

/// The actions the service takes.
pub const ACTION_CREATE_PREPARED: &str = "CreatePreparedStatement";
/// See [`ACTION_CREATE_PREPARED`].
pub const ACTION_CLOSE_PREPARED: &str = "ClosePreparedStatement";
/// See [`ACTION_CREATE_PREPARED`]: cancels the work of a flight, which on the node is the `DoGet` of its ticket.
pub const ACTION_CANCEL: &str = "CancelFlightInfo";
/// The deprecated alias of [`ACTION_CANCEL`], which clients before Flight SQL 13 send: same effect, its body and
/// result each a command in its `Any` (`CANCEL_RESULT_CANCELLED`).
pub const ACTION_CANCEL_QUERY: &str = "CancelQuery";

/// What a call answers.
pub enum Answer {
    /// Messages, then the status `OK`.
    Messages(Vec<Vec<u8>>),
    /// A stream of `FlightData`, taken message by message so that a large result is not held whole.
    Stream(FlightStream),
    /// `CancelFlightInfo`: the server stops each `DoGet` of the connection whose ticket is among `tickets` and that
    /// the same user of the same tenant signed in (a ticket carries guessable text), then sends `reply` with the
    /// status `OK`. A statement runs only while its `DoGet` streams, so once those stop the flight's work is done:
    /// the reply says `CANCELLED` whether one was running or not, which is what Flight SQL's `CancelStatus` asks
    /// of a cancellation that is complete, and tells nothing of other users' statements.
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

pub(super) fn internal(e: impl std::fmt::Display) -> Status {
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

/// The schema of `count` parameters of unknown type: `$1`, `$2`… as text, as the BI port announces a parameter whose
/// type the client did not give; `DoPut` takes each value with the type it comes with.
#[must_use]
pub fn text_parameters(count: usize) -> Schema {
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
        // A decimal array always carries its scale in its type.
        let scale = u8::try_from(a.scale())
            .map_err(|_| invalid("a decimal parameter of negative scale"))?;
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
    if let Some(items) = numbers_at(column, row) {
        return items;
    }
    Err(invalid(format!("a parameter of type {:?} is not taken", column.data_type())))
}

/// The value of a list of numbers at `row`, a vector parameter (026 FR-050, FR-059: a vector comes as a list of fixed
/// size of Float32, as a vector column goes out): the list of its numbers, a NULL component kept. `None` for a column
/// that is no list of numbers.
fn numbers_at(column: &dyn Array, row: usize) -> Option<Result<Value, Status>> {
    let items = match column.data_type() {
        DataType::FixedSizeList(element, _) if element.data_type().is_numeric() => {
            column.as_any().downcast_ref::<FixedSizeListArray>()?.value(row)
        }
        DataType::List(element) if element.data_type().is_numeric() => {
            column.as_any().downcast_ref::<ListArray>()?.value(row)
        }
        DataType::LargeList(element) if element.data_type().is_numeric() => {
            column.as_any().downcast_ref::<LargeListArray>()?.value(row)
        }
        _ => return None,
    };
    Some(
        (0..items.len())
            .map(|i| parameter_value(items.as_ref(), i))
            .collect::<Result<_, _>>()
            .map(Value::List),
    )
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
pub(super) fn schema_bytes(schema: &Schema) -> Result<Vec<u8>, Status> {
    let mut out = Vec::new();
    schema_message(schema).map_err(internal)?.encapsulate(&mut out);
    Ok(out)
}

fn one_batch(batch: RecordBatch) -> FlightStream {
    FlightStream::new(batch.schema(), Box::new(std::iter::once(Ok(batch))))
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
            "PollFlightInfo" => {
                // A statement plans at once and runs in its `DoGet`: the first poll gives the whole flight, complete
                // (no descriptor to poll again), with its progress done.
                let descriptor =
                    FlightDescriptor::decode(only_one(messages)?).map_err(decode_error)?;
                let info = self.flight_info(descriptor, engine)?;
                let poll = PollInfo { info, flight_descriptor: None, progress: Some(1.0) };
                Ok(Answer::Messages(vec![poll.encode()]))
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
            // A command of the catalog has a fixed schema: nothing is listed until the ticket's `DoGet`. Any other
            // command (one of an action, a ticket's, an unknown one) is not served as a flight.
            _ => {
                check_patterns(&command)?;
                let schema = catalog::schema(&command).ok_or_else(|| {
                    Status::new(Code::Unimplemented, "a command the node does not serve")
                })?;
                (Rc::new(schema), command.clone())
            }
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
            _ => Ok(one_batch(catalog::batch(command, engine)?)),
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
        if action.kind == ACTION_CANCEL_QUERY {
            // The deprecated alias: the `FlightInfo` as bytes inside a command in its `Any`, the result in one too.
            let Command::CancelQueryRequest { info } =
                Command::from_any(&action.body).map_err(decode_error)?
            else {
                return Err(invalid("CancelQuery takes an ActionCancelQueryRequest"));
            };
            let info = FlightInfo::decode(&info).map_err(decode_error)?;
            let tickets = info.endpoints.into_iter().map(|e| e.ticket.ticket).collect();
            let result = Command::CancelQueryResult { result: CANCEL_STATUS_CANCELLED };
            let reply = vec![Action::result(&result.to_any())];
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
                // The `?` of the JDBC drivers are the node's `$1`, `$2`… in order.
                let query = super::placeholders::numbered(&query).into_owned();
                let held: usize = self.prepared.values().map(Prepared::bytes).sum();
                if self.prepared.len() >= MAX_PREPARED
                    || held.saturating_add(query.len()) > MAX_PREPARED_BYTES
                {
                    return Err(too_many_prepared());
                }
                let count = engine.parameters(&query)?;
                let schema = engine.describe(&query)?;
                // No parameters, no schema of them: the field stays empty, as for a statement that takes none.
                let parameter_schema = if count == 0 {
                    Vec::new()
                } else {
                    schema_bytes(engine.parameter_schema(&query, count)?.as_ref())?
                };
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
