//! The messages of Flight (`Flight.proto`) and of Flight SQL (`FlightSql.proto`) the node speaks (025 FR-076), each
//! written and read with [`proto`](super::proto). A Flight SQL command travels inside a `google.protobuf.Any`
//! whose type names it; [`Command`] reads and writes that wrapping.

use super::proto::{DecodeError, Reader, Writer};

/// The prefix of the type of every Flight SQL command inside its `Any`.
pub const TYPE_PREFIX: &str = "type.googleapis.com/arrow.flight.protocol.sql.";

/// The kinds of a descriptor.
pub const DESCRIPTOR_CMD: u64 = 2;
/// A descriptor by path.
pub const DESCRIPTOR_PATH: u64 = 1;

fn fields<'a>(
    bytes: &'a [u8],
    mut each: impl FnMut(u32, super::proto::Value<'a>) -> Result<(), DecodeError>,
) -> Result<(), DecodeError> {
    let mut r = Reader::new(bytes);
    while let Some((field, value)) = r.next_field()? {
        each(field, value)?;
    }
    Ok(())
}

/// What a flight is: a command, or a path.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FlightDescriptor {
    /// `CMD` (2) or `PATH` (1).
    pub kind: u64,
    /// The command: a Flight SQL [`Command`] in its `Any`.
    pub cmd: Vec<u8>,
    /// The path.
    pub path: Vec<String>,
}

impl FlightDescriptor {
    /// A descriptor of a command.
    pub fn of_command(command: &Command) -> FlightDescriptor {
        FlightDescriptor { kind: DESCRIPTOR_CMD, cmd: command.to_any(), path: Vec::new() }
    }

    /// Its bytes.
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::default();
        w.uint(1, self.kind).bytes(2, &self.cmd);
        for p in &self.path {
            w.present_bytes(3, p.as_bytes());
        }
        w.out
    }

    /// Reads one.
    pub fn decode(bytes: &[u8]) -> Result<FlightDescriptor, DecodeError> {
        let mut d = FlightDescriptor::default();
        fields(bytes, |f, v| {
            match f {
                1 => d.kind = v.uint()?,
                2 => d.cmd = v.bytes()?.to_vec(),
                3 => d.path.push(v.str()?.to_owned()),
                _ => {}
            }
            Ok(())
        })?;
        Ok(d)
    }
}

/// What `DoGet` is given to fetch a stream: here a [`Command`] in its `Any`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ticket {
    /// Its bytes.
    pub ticket: Vec<u8>,
}

impl Ticket {
    /// Its bytes.
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::default();
        w.bytes(1, &self.ticket);
        w.out
    }

    /// Reads one.
    pub fn decode(bytes: &[u8]) -> Result<Ticket, DecodeError> {
        let mut t = Ticket::default();
        fields(bytes, |f, v| {
            if f == 1 {
                t.ticket = v.bytes()?.to_vec();
            }
            Ok(())
        })?;
        Ok(t)
    }
}

/// Where and how a part of a flight is fetched; with no locations, from the service that answered.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FlightEndpoint {
    /// The ticket of `DoGet`.
    pub ticket: Ticket,
    /// Other services that have it, by URI.
    pub locations: Vec<String>,
}

impl FlightEndpoint {
    fn encode(&self) -> Vec<u8> {
        let mut w = Writer::default();
        w.message(1, &self.ticket.encode());
        for l in &self.locations {
            let mut loc = Writer::default();
            loc.str(1, l);
            w.message(2, &loc.out);
        }
        w.out
    }

    fn decode(bytes: &[u8]) -> Result<FlightEndpoint, DecodeError> {
        let mut e = FlightEndpoint::default();
        fields(bytes, |f, v| {
            match f {
                1 => e.ticket = Ticket::decode(v.bytes()?)?,
                2 => {
                    let mut uri = String::new();
                    fields(v.bytes()?, |f, v| {
                        if f == 1 {
                            uri = v.str()?.to_owned();
                        }
                        Ok(())
                    })?;
                    e.locations.push(uri);
                }
                _ => {}
            }
            Ok(())
        })?;
        Ok(e)
    }
}

/// What a flight holds: its schema and where to fetch it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FlightInfo {
    /// The schema, as the exchange format's schema message.
    pub schema: Vec<u8>,
    /// What was asked.
    pub descriptor: Option<FlightDescriptor>,
    /// Where to fetch it.
    pub endpoints: Vec<FlightEndpoint>,
    /// The rows, -1 when unknown.
    pub total_records: i64,
    /// The bytes, -1 when unknown.
    pub total_bytes: i64,
    /// Whether the endpoints are in the order of the rows.
    pub ordered: bool,
}

impl FlightInfo {
    /// Its bytes.
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::default();
        w.bytes(1, &self.schema);
        if let Some(d) = &self.descriptor {
            w.message(2, &d.encode());
        }
        for e in &self.endpoints {
            w.message(3, &e.encode());
        }
        w.int(4, self.total_records).int(5, self.total_bytes).bool(6, self.ordered);
        w.out
    }

    /// Reads one.
    pub fn decode(bytes: &[u8]) -> Result<FlightInfo, DecodeError> {
        let mut i = FlightInfo::default();
        fields(bytes, |f, v| {
            match f {
                1 => i.schema = v.bytes()?.to_vec(),
                2 => i.descriptor = Some(FlightDescriptor::decode(v.bytes()?)?),
                3 => i.endpoints.push(FlightEndpoint::decode(v.bytes()?)?),
                4 => i.total_records = v.int()?,
                5 => i.total_bytes = v.int()?,
                6 => i.ordered = v.uint()? != 0,
                _ => {}
            }
            Ok(())
        })?;
        Ok(i)
    }
}

/// A message of a stream: the metadata of one message of the exchange format and its body.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FlightData {
    /// What the stream is, on its first message of `DoPut` and `DoExchange`.
    pub descriptor: Option<FlightDescriptor>,
    /// The metadata of the message of the exchange format, without its marker and length.
    pub data_header: Vec<u8>,
    /// Data of the application.
    pub app_metadata: Vec<u8>,
    /// The body of that message.
    pub data_body: Vec<u8>,
}

impl FlightData {
    /// Its bytes.
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::default();
        if let Some(d) = &self.descriptor {
            w.message(1, &d.encode());
        }
        w.bytes(2, &self.data_header).bytes(3, &self.app_metadata).bytes(1000, &self.data_body);
        w.out
    }

    /// Reads one.
    pub fn decode(bytes: &[u8]) -> Result<FlightData, DecodeError> {
        let mut d = FlightData::default();
        fields(bytes, |f, v| {
            match f {
                1 => d.descriptor = Some(FlightDescriptor::decode(v.bytes()?)?),
                2 => d.data_header = v.bytes()?.to_vec(),
                3 => d.app_metadata = v.bytes()?.to_vec(),
                1000 => d.data_body = v.bytes()?.to_vec(),
                _ => {}
            }
            Ok(())
        })?;
        Ok(d)
    }
}

/// An action of `DoAction`, or the result of one (`Result` has its body only).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Action {
    /// Its type; empty for a result.
    pub kind: String,
    /// Its body.
    pub body: Vec<u8>,
}

impl Action {
    /// Its bytes as an action.
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::default();
        w.str(1, &self.kind).bytes(2, &self.body);
        w.out
    }

    /// Reads an action.
    pub fn decode(bytes: &[u8]) -> Result<Action, DecodeError> {
        let mut a = Action::default();
        fields(bytes, |f, v| {
            match f {
                1 => a.kind = v.str()?.to_owned(),
                2 => a.body = v.bytes()?.to_vec(),
                _ => {}
            }
            Ok(())
        })?;
        Ok(a)
    }

    /// The bytes of a result with `body`.
    pub fn result(body: &[u8]) -> Vec<u8> {
        let mut w = Writer::default();
        w.bytes(1, body);
        w.out
    }

    /// The body of a result.
    pub fn decode_result(bytes: &[u8]) -> Result<Vec<u8>, DecodeError> {
        let mut body = Vec::new();
        fields(bytes, |f, v| {
            if f == 1 {
                body = v.bytes()?.to_vec();
            }
            Ok(())
        })?;
        Ok(body)
    }
}

/// What `PollFlightInfo` answers: the flight, the descriptor to poll again with while it is not complete, and how
/// far it got (0 to 1).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PollInfo {
    /// The flight as far as it is known.
    pub info: FlightInfo,
    /// The descriptor of the next poll; `None` once the flight is complete.
    pub flight_descriptor: Option<FlightDescriptor>,
    /// How far it got.
    pub progress: Option<f64>,
}

impl PollInfo {
    /// Its bytes.
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::default();
        w.message(1, &self.info.encode());
        if let Some(d) = &self.flight_descriptor {
            w.message(2, &d.encode());
        }
        if let Some(p) = self.progress {
            w.present_double(3, p);
        }
        w.out
    }

    /// Reads one.
    pub fn decode(bytes: &[u8]) -> Result<PollInfo, DecodeError> {
        let mut p = PollInfo::default();
        fields(bytes, |f, v| {
            match (f, v) {
                (1, v) => p.info = FlightInfo::decode(v.bytes()?)?,
                (2, v) => p.flight_descriptor = Some(FlightDescriptor::decode(v.bytes()?)?),
                (3, super::proto::Value::Fixed(bits)) => p.progress = Some(f64::from_bits(bits)),
                (3, _) => return Err(DecodeError("a progress that is not a double")),
                _ => {}
            }
            Ok(())
        })?;
        Ok(p)
    }
}

/// The status of `CancelFlightInfoResult` that says the cancellation is done.
pub const CANCEL_STATUS_CANCELLED: u64 = 1;

/// The body of the action `CancelFlightInfo`: the flight whose work to cancel, as `GetFlightInfo` gave it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CancelFlightInfoRequest {
    /// The flight.
    pub info: FlightInfo,
}

impl CancelFlightInfoRequest {
    /// Its bytes.
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::default();
        w.message(1, &self.info.encode());
        w.out
    }

    /// Reads one.
    pub fn decode(bytes: &[u8]) -> Result<CancelFlightInfoRequest, DecodeError> {
        let mut r = CancelFlightInfoRequest::default();
        fields(bytes, |f, v| {
            if f == 1 {
                r.info = FlightInfo::decode(v.bytes()?)?;
            }
            Ok(())
        })?;
        Ok(r)
    }
}

/// The bytes of `CancelFlightInfoResult` with `status` (a `CancelStatus`).
pub fn cancel_result(status: u64) -> Vec<u8> {
    let mut w = Writer::default();
    w.uint(1, status);
    w.out
}

/// The status of a `CancelFlightInfoResult`.
pub fn decode_cancel_result(bytes: &[u8]) -> Result<u64, DecodeError> {
    let mut status = 0;
    fields(bytes, |f, v| {
        if f == 1 {
            status = v.uint()?;
        }
        Ok(())
    })?;
    Ok(status)
}

/// The `PutResult` of a `DoPut` that bound the parameters of a prepared statement: its `app_metadata` is a
/// `DoPutPreparedStatementResult` with the statement's handle, which stays the same on the node.
pub fn put_result(handle: &[u8]) -> Vec<u8> {
    let mut result = Writer::default();
    result.present_bytes(1, handle);
    let mut w = Writer::default();
    w.bytes(1, &result.out);
    w.out
}

/// The handle of the `DoPutPreparedStatementResult` of a `PutResult`, if it has one.
pub fn decode_put_result(bytes: &[u8]) -> Result<Option<Vec<u8>>, DecodeError> {
    let mut metadata: &[u8] = &[];
    fields(bytes, |f, v| {
        if f == 1 {
            metadata = v.bytes()?;
        }
        Ok(())
    })?;
    let mut handle = None;
    fields(metadata, |f, v| {
        if f == 1 {
            handle = Some(v.bytes()?.to_vec());
        }
        Ok(())
    })?;
    Ok(handle)
}

/// The schema of a flight, alone (`SchemaResult`).
pub fn schema_result(schema: &[u8]) -> Vec<u8> {
    let mut w = Writer::default();
    w.bytes(1, schema);
    w.out
}

/// A message of `Handshake`: its version and its payload.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Handshake {
    /// The version of the protocol.
    pub protocol_version: u64,
    /// The payload.
    pub payload: Vec<u8>,
}

impl Handshake {
    /// Its bytes.
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::default();
        w.uint(1, self.protocol_version).bytes(2, &self.payload);
        w.out
    }

    /// Reads one.
    pub fn decode(bytes: &[u8]) -> Result<Handshake, DecodeError> {
        let mut h = Handshake::default();
        fields(bytes, |f, v| {
            match f {
                1 => h.protocol_version = v.uint()?,
                2 => h.payload = v.bytes()?.to_vec(),
                _ => {}
            }
            Ok(())
        })?;
        Ok(h)
    }
}

/// A table a command of keys names: its catalog and schema when given, and its name.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TableRef {
    /// The catalog; `None` does not narrow.
    pub catalog: Option<String>,
    /// The schema; `None` does not narrow.
    pub db_schema: Option<String>,
    /// The table.
    pub table: String,
}

/// A command of Flight SQL, or an action's body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// A query to plan: `GetFlightInfo` gives its schema and its ticket.
    StatementQuery {
        /// Its text.
        query: String,
    },
    /// The ticket of a planned query.
    TicketStatementQuery {
        /// What the node gave as its handle.
        handle: Vec<u8>,
    },
    /// A prepared statement to run.
    PreparedStatementQuery {
        /// Its handle.
        handle: Vec<u8>,
    },
    /// The catalogs: the node has one, its own.
    GetCatalogs,
    /// The schemas: the databases of the tenant.
    GetDbSchemas {
        /// The catalog, when given.
        catalog: Option<String>,
        /// A pattern of names, with `%` and `_`.
        pattern: Option<String>,
    },
    /// The tables.
    GetTables {
        /// The catalog, when given.
        catalog: Option<String>,
        /// A pattern of schema names.
        schema_pattern: Option<String>,
        /// A pattern of table names.
        table_pattern: Option<String>,
        /// The kinds of tables wanted; none is all.
        table_types: Vec<String>,
        /// Whether each table comes with its schema.
        include_schema: bool,
    },
    /// The kinds of tables.
    GetTableTypes,
    /// The primary key of a table.
    GetPrimaryKeys(TableRef),
    /// The foreign keys that reference a table's primary key.
    GetExportedKeys(TableRef),
    /// The foreign keys of a table.
    GetImportedKeys(TableRef),
    /// The foreign keys of one table that reference another's primary key.
    GetCrossReference {
        /// The table of the primary key.
        pk: TableRef,
        /// The table of the foreign key.
        fk: TableRef,
    },
    /// The data types the service takes, all or one of `data_type` (an `XdbcDataType`).
    GetXdbcTypeInfo {
        /// The data type asked for.
        data_type: Option<i32>,
    },
    /// What the service says of itself.
    GetSqlInfo {
        /// The identifiers asked; none is all.
        info: Vec<u32>,
    },
    /// A write: refused.
    StatementUpdate {
        /// Its text.
        query: String,
    },
    /// A prepared write: refused.
    PreparedStatementUpdate {
        /// Its handle.
        handle: Vec<u8>,
    },
    /// The action that prepares a statement.
    CreatePreparedStatementRequest {
        /// Its text.
        query: String,
    },
    /// What that action gives.
    CreatePreparedStatementResult {
        /// The handle.
        handle: Vec<u8>,
        /// The schema of its rows, as a schema message.
        dataset_schema: Vec<u8>,
        /// The schema of its parameters.
        parameter_schema: Vec<u8>,
    },
    /// The action that closes a prepared statement.
    ClosePreparedStatementRequest {
        /// Its handle.
        handle: Vec<u8>,
    },
    /// The body of the deprecated action `CancelQuery`: the bytes of the `FlightInfo` whose work to cancel.
    CancelQueryRequest {
        /// The `FlightInfo`, encoded.
        info: Vec<u8>,
    },
    /// What `CancelQuery` gives: a `CancelResult` (1 is cancelled).
    CancelQueryResult {
        /// The result.
        result: u64,
    },
    /// A command the node does not know, by its type.
    Other(String),
}

impl Command {
    fn name(&self) -> &str {
        match self {
            Command::StatementQuery { .. } => "CommandStatementQuery",
            Command::TicketStatementQuery { .. } => "TicketStatementQuery",
            Command::PreparedStatementQuery { .. } => "CommandPreparedStatementQuery",
            Command::GetCatalogs => "CommandGetCatalogs",
            Command::GetDbSchemas { .. } => "CommandGetDbSchemas",
            Command::GetTables { .. } => "CommandGetTables",
            Command::GetTableTypes => "CommandGetTableTypes",
            Command::GetSqlInfo { .. } => "CommandGetSqlInfo",
            Command::GetPrimaryKeys(_) => "CommandGetPrimaryKeys",
            Command::GetExportedKeys(_) => "CommandGetExportedKeys",
            Command::GetImportedKeys(_) => "CommandGetImportedKeys",
            Command::GetCrossReference { .. } => "CommandGetCrossReference",
            Command::GetXdbcTypeInfo { .. } => "CommandGetXdbcTypeInfo",
            Command::StatementUpdate { .. } => "CommandStatementUpdate",
            Command::PreparedStatementUpdate { .. } => "CommandPreparedStatementUpdate",
            Command::CreatePreparedStatementRequest { .. } => {
                "ActionCreatePreparedStatementRequest"
            }
            Command::CreatePreparedStatementResult { .. } => "ActionCreatePreparedStatementResult",
            Command::ClosePreparedStatementRequest { .. } => "ActionClosePreparedStatementRequest",
            Command::CancelQueryRequest { .. } => "ActionCancelQueryRequest",
            Command::CancelQueryResult { .. } => "ActionCancelQueryResult",
            Command::Other(name) => name,
        }
    }

    /// The command's own bytes, without its `Any`.
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::default();
        let opt = |w: &mut Writer, field, v: &Option<String>| {
            if let Some(s) = v {
                w.present_bytes(field, s.as_bytes());
            }
        };
        match self {
            Command::StatementQuery { query }
            | Command::StatementUpdate { query }
            | Command::CreatePreparedStatementRequest { query } => {
                w.str(1, query);
            }
            Command::TicketStatementQuery { handle }
            | Command::PreparedStatementQuery { handle }
            | Command::PreparedStatementUpdate { handle }
            | Command::ClosePreparedStatementRequest { handle } => {
                w.bytes(1, handle);
            }
            Command::GetCatalogs | Command::GetTableTypes | Command::Other(_) => {}
            Command::GetDbSchemas { catalog, pattern } => {
                opt(&mut w, 1, catalog);
                opt(&mut w, 2, pattern);
            }
            Command::GetTables {
                catalog,
                schema_pattern,
                table_pattern,
                table_types,
                include_schema,
            } => {
                opt(&mut w, 1, catalog);
                opt(&mut w, 2, schema_pattern);
                opt(&mut w, 3, table_pattern);
                for t in table_types {
                    w.present_bytes(4, t.as_bytes());
                }
                w.bool(5, *include_schema);
            }
            Command::GetSqlInfo { info } => {
                // Packed, as proto3 writes a repeated number: a zero element must be written too.
                w.packed_uints(1, info.iter().map(|i| u64::from(*i)));
            }
            Command::GetPrimaryKeys(t)
            | Command::GetExportedKeys(t)
            | Command::GetImportedKeys(t) => {
                opt(&mut w, 1, &t.catalog);
                opt(&mut w, 2, &t.db_schema);
                w.str(3, &t.table);
            }
            Command::GetCrossReference { pk, fk } => {
                opt(&mut w, 1, &pk.catalog);
                opt(&mut w, 2, &pk.db_schema);
                w.str(3, &pk.table);
                opt(&mut w, 4, &fk.catalog);
                opt(&mut w, 5, &fk.db_schema);
                w.str(6, &fk.table);
            }
            Command::GetXdbcTypeInfo { data_type } => {
                if let Some(t) = data_type {
                    // `optional int32`: written when set, even zero.
                    w.present_int(1, i64::from(*t));
                }
            }
            Command::CreatePreparedStatementResult { handle, dataset_schema, parameter_schema } => {
                w.bytes(1, handle).bytes(2, dataset_schema).bytes(3, parameter_schema);
            }
            Command::CancelQueryRequest { info } => {
                w.bytes(1, info);
            }
            Command::CancelQueryResult { result } => {
                w.uint(1, *result);
            }
        }
        w.out
    }

    /// The command in its `Any`.
    pub fn to_any(&self) -> Vec<u8> {
        let mut w = Writer::default();
        w.str(1, &format!("{TYPE_PREFIX}{}", self.name())).bytes(2, &self.encode());
        w.out
    }

    /// Reads a command from its `Any`.
    pub fn from_any(bytes: &[u8]) -> Result<Command, DecodeError> {
        let mut type_url = "";
        let mut value: &[u8] = &[];
        fields(bytes, |f, v| {
            match f {
                1 => type_url = v.str()?,
                2 => value = v.bytes()?,
                _ => {}
            }
            Ok(())
        })?;
        let name =
            type_url.strip_prefix(TYPE_PREFIX).ok_or(DecodeError("a command of another type"))?;
        Command::decode(name, value)
    }

    fn decode(name: &str, bytes: &[u8]) -> Result<Command, DecodeError> {
        let mut text = String::new();
        let mut handle = Vec::new();
        let mut opts: [Option<String>; 6] = Default::default();
        let mut data_type = None;
        let mut cancel_result = 0;
        let mut table_types = Vec::new();
        let mut include_schema = false;
        let mut info = Vec::new();
        let mut schemas = (Vec::new(), Vec::new());
        fields(bytes, |f, v| {
            match (name, f) {
                (
                    "CommandStatementQuery"
                    | "CommandStatementUpdate"
                    | "ActionCreatePreparedStatementRequest",
                    1,
                ) => text = v.str()?.to_owned(),
                (
                    "CommandGetDbSchemas"
                    | "CommandGetTables"
                    | "CommandGetPrimaryKeys"
                    | "CommandGetExportedKeys"
                    | "CommandGetImportedKeys",
                    1..=3,
                )
                | ("CommandGetCrossReference", 1..=6) => {
                    opts[f as usize - 1] = Some(v.str()?.to_owned());
                }
                ("ActionCancelQueryResult", 1) => cancel_result = v.uint()?,
                ("CommandGetXdbcTypeInfo", 1) => {
                    data_type =
                        Some(i32::try_from(v.int()?).map_err(|_| DecodeError("a data type"))?);
                }
                ("CommandGetTables", 4) => table_types.push(v.str()?.to_owned()),
                ("CommandGetTables", 5) => include_schema = v.uint()? != 0,
                ("CommandGetSqlInfo", 1) => match v {
                    // A repeated number is usually packed: its varints one after another in one field.
                    super::proto::Value::Bytes(packed) => {
                        for v in super::proto::packed_varints(packed)? {
                            info.push(u32::try_from(v).map_err(|_| DecodeError("an info id"))?);
                        }
                    }
                    other => info
                        .push(u32::try_from(other.uint()?).map_err(|_| DecodeError("an info id"))?),
                },
                ("ActionCreatePreparedStatementResult", 2) => schemas.0 = v.bytes()?.to_vec(),
                ("ActionCreatePreparedStatementResult", 3) => schemas.1 = v.bytes()?.to_vec(),
                (_, 1) => handle = v.bytes()?.to_vec(),
                _ => {}
            }
            Ok(())
        })?;
        let [a, b, c, d, e, g] = opts;
        let table_ref = |catalog, db_schema, table: Option<String>| TableRef {
            catalog,
            db_schema,
            table: table.unwrap_or_default(),
        };
        Ok(match name {
            "CommandGetPrimaryKeys" => Command::GetPrimaryKeys(table_ref(a, b, c)),
            "CommandGetExportedKeys" => Command::GetExportedKeys(table_ref(a, b, c)),
            "CommandGetImportedKeys" => Command::GetImportedKeys(table_ref(a, b, c)),
            "CommandGetCrossReference" => {
                Command::GetCrossReference { pk: table_ref(a, b, c), fk: table_ref(d, e, g) }
            }
            "CommandGetXdbcTypeInfo" => Command::GetXdbcTypeInfo { data_type },
            "ActionCancelQueryRequest" => Command::CancelQueryRequest { info: handle },
            "ActionCancelQueryResult" => Command::CancelQueryResult { result: cancel_result },
            "CommandStatementQuery" => Command::StatementQuery { query: text },
            "CommandStatementUpdate" => Command::StatementUpdate { query: text },
            "ActionCreatePreparedStatementRequest" => {
                Command::CreatePreparedStatementRequest { query: text }
            }
            "TicketStatementQuery" => Command::TicketStatementQuery { handle },
            "CommandPreparedStatementQuery" => Command::PreparedStatementQuery { handle },
            "CommandPreparedStatementUpdate" => Command::PreparedStatementUpdate { handle },
            "ActionClosePreparedStatementRequest" => {
                Command::ClosePreparedStatementRequest { handle }
            }
            "ActionCreatePreparedStatementResult" => Command::CreatePreparedStatementResult {
                handle,
                dataset_schema: schemas.0,
                parameter_schema: schemas.1,
            },
            "CommandGetCatalogs" => Command::GetCatalogs,
            "CommandGetTableTypes" => Command::GetTableTypes,
            "CommandGetDbSchemas" => Command::GetDbSchemas { catalog: a, pattern: b },
            "CommandGetTables" => Command::GetTables {
                catalog: a,
                schema_pattern: b,
                table_pattern: c,
                table_types,
                include_schema,
            },
            "CommandGetSqlInfo" => Command::GetSqlInfo { info },
            other => Command::Other(other.to_owned()),
        })
    }
}
