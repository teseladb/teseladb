//! The Flight SQL service of the node as a state machine without I/O (025 FR-076): the server gives it the method
//! and the messages of a gRPC call and sends what it answers; the statements run in a [`FlightEngine`].
//!
//! A query's ticket carries its text, so any node can serve it. Prepared statements are the connection's, by a
//! handle the service gives. Writes (`CommandStatementUpdate`, `DoPut`) are refused: the SQL of the node only reads.

use std::rc::Rc;
use teseladb_columns::hash_table::HashMap;

use teseladb_columns::array::{
    ArrayRef, BinaryArray, RecordBatch, StringArray, UInt32Array, UnionArray, make_array,
    new_empty_array,
};
use teseladb_columns::buffer::ScalarBuffer;
use teseladb_columns::ipc::{EncodedMessage, batch_messages, schema_message};
use teseladb_columns::schema::{DataType, Field, Schema, SchemaRef, UnionFields, UnionMode};
use teseladb_http::grpc::{Code, Status};

use super::messages::{
    Action, CANCEL_STATUS_CANCELLED, CancelFlightInfoRequest, Command, FlightData,
    FlightDescriptor, FlightEndpoint, FlightInfo, Handshake, Ticket, cancel_result, schema_result,
};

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
}

/// The node, as Flight SQL sees it.
pub trait FlightEngine {
    /// The columns a statement gives, without running it.
    fn describe(&mut self, sql: &str) -> Result<SchemaRef, Status>;
    /// Runs a statement.
    fn run(&mut self, sql: &str) -> Result<Batches, Status>;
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

/// The prepared statements of a connection.
#[derive(Default)]
pub struct FlightService {
    prepared: HashMap<Vec<u8>, String>,
    next_handle: u64,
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

/// Whether `name` matches a pattern of `LIKE`: `%` any run, `_` one character.
pub fn like(pattern: &str, name: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let n: Vec<char> = name.chars().collect();
    // Dynamic programming over (pattern position, name position).
    let mut row = vec![false; n.len() + 1];
    row[0] = true;
    for c in &p {
        let mut next = vec![false; n.len() + 1];
        if *c == '%' {
            let mut any = false;
            for j in 0..=n.len() {
                any = any || row[j];
                next[j] = any;
            }
        } else {
            for j in 1..=n.len() {
                next[j] = row[j - 1] && (*c == '_' || *c == n[j - 1]);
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
            "DoPut" | "DoExchange" => Err(read_only()),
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
        self.prepared
            .get(handle)
            .cloned()
            .ok_or_else(|| Status::new(Code::NotFound, "no prepared statement with that handle"))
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
                Ok(FlightStream::new(engine.describe(sql)?, engine.run(sql)?))
            }
            Command::PreparedStatementQuery { handle } => {
                let sql = self.prepared_sql(handle)?;
                Ok(FlightStream::new(engine.describe(&sql)?, engine.run(&sql)?))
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
                    };
                    type_ids.push(id);
                    offsets.push(i32::try_from(at).map_err(internal)?);
                }
                let fields = info_union_fields();
                let mut children: Vec<ArrayRef> = vec![
                    Rc::new(StringArray::from(texts)),
                    Rc::new(teseladb_columns::array::BooleanArray::from(bools)),
                    Rc::new(teseladb_columns::array::Int64Array::from(ints)),
                ];
                for (_, f) in fields.iter().skip(3) {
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
    fn action(
        &mut self,
        action: &Action,
        engine: &mut dyn FlightEngine,
    ) -> Result<Answer, Status> {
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
                let held: usize = self.prepared.values().map(String::len).sum();
                if self.prepared.len() >= MAX_PREPARED
                    || held.saturating_add(query.len()) > MAX_PREPARED_BYTES
                {
                    return Err(Status::new(
                        Code::ResourceExhausted,
                        format!(
                            "a connection keeps {MAX_PREPARED} prepared statements and \
                             {MAX_PREPARED_BYTES} bytes of their text at most: close some first"
                        ),
                    ));
                }
                let schema = engine.describe(&query)?;
                self.next_handle += 1;
                let handle = format!("p{}", self.next_handle).into_bytes();
                self.prepared.insert(handle.clone(), query);
                let result = Command::CreatePreparedStatementResult {
                    handle,
                    dataset_schema: schema_bytes(&schema)?,
                    parameter_schema: Vec::new(),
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
