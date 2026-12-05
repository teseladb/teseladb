//! The node's codec of Flight and Flight SQL and its service as a state machine (025 FR-076): each message read as
//! it is written, the schema and the stream of each command, prepared statements, and writes refused.

use std::rc::Rc;

use teseladb_columns::array::{Array, Int64Array, RecordBatch, StringArray, UnionArray};
use teseladb_columns::ipc::{StreamItem, StreamReader, schema_of_message};
use teseladb_columns::schema::{DataType, Field, Schema, SchemaRef};
use teseladb_http::grpc::{Code, Status};
use teseladb_sqlwire::flight::messages::{
    Action, Command, FlightData, FlightDescriptor, FlightInfo, Handshake, Ticket,
};
use teseladb_sqlwire::flight::service::{
    ACTION_CLOSE_PREPARED, ACTION_CREATE_PREPARED, Answer, Batches, FlightEngine, FlightService,
    InfoValue, MAX_PATTERN, MAX_PREPARED, MAX_PREPARED_BYTES, TableEntry, like,
};
use teseladb_sqlwire::types::Value;

fn rows_schema() -> SchemaRef {
    Rc::new(Schema::new(vec![
        Field::new("n", DataType::Int64, true),
        Field::new("s", DataType::Utf8, true),
    ]))
}

fn rows() -> RecordBatch {
    RecordBatch::try_new(
        rows_schema(),
        vec![
            Rc::new(Int64Array::from(vec![Some(1), None])),
            Rc::new(StringArray::from(vec![Some("año"), Some("b")])),
        ],
    )
    .expect("a batch")
}

#[derive(Default)]
struct Engine {
    ran: Vec<String>,
    /// The parameters each run had.
    ran_with: Vec<Vec<Value>>,
    /// The tables whose columns were described.
    described: Vec<String>,
    /// Whether its listing of tables ignores the filters it is given, and has one more `orders` in `sales`.
    careless: bool,
}

impl FlightEngine for Engine {
    fn describe(&mut self, sql: &str) -> Result<SchemaRef, Status> {
        if sql.starts_with("SELECT") {
            Ok(rows_schema())
        } else {
            Err(Status::new(Code::InvalidArgument, "syntax error"))
        }
    }

    fn parameters(&self, sql: &str) -> Result<usize, Status> {
        Ok(sql.matches('$').count())
    }

    fn run(&mut self, sql: &str, parameters: &[Value]) -> Result<(SchemaRef, Batches), Status> {
        self.ran.push(sql.to_owned());
        self.ran_with.push(parameters.to_vec());
        Ok((rows_schema(), Box::new(vec![Ok(rows()), Ok(rows().slice(1, 1))].into_iter())))
    }

    fn catalog(&self) -> String {
        "teseladb".into()
    }

    fn schemas(&mut self) -> Vec<String> {
        vec!["shop".into(), "sales".into()]
    }

    fn tables(
        &mut self,
        schema: &dyn Fn(&str) -> bool,
        table: &dyn Fn(&TableEntry) -> bool,
        columns: bool,
    ) -> Vec<TableEntry> {
        let all = [
            ("shop", "orders", "TABLE"),
            ("shop", "order_view", "VIEW"),
            ("sales", "leads", "TABLE"),
        ];
        if self.careless {
            let extra = [("sales", "orders", "TABLE")];
            return all
                .iter()
                .chain(extra.iter())
                .map(|(db, name, kind)| TableEntry {
                    schema: (*db).into(),
                    name: (*name).into(),
                    kind: (*kind).into(),
                    columns: rows_schema(),
                })
                .collect();
        }
        let mut out = Vec::new();
        for (db, name, kind) in all {
            if !schema(db) {
                continue;
            }
            let mut entry = TableEntry {
                schema: db.into(),
                name: name.into(),
                kind: kind.into(),
                columns: Rc::new(Schema::empty()),
            };
            if !table(&entry) {
                continue;
            }
            if columns {
                self.described.push(name.to_owned());
                entry.columns = rows_schema();
            }
            out.push(entry);
        }
        out
    }

    fn info(&self) -> Vec<(u32, InfoValue)> {
        vec![
            (0, InfoValue::Text("TeselaDB".into())),
            (1, InfoValue::Text("0.3.0".into())),
            (3, InfoValue::Bool(true)),
            (8, InfoValue::Int32(0)),
        ]
    }
}

fn messages(answer: Answer) -> Vec<Vec<u8>> {
    match answer {
        Answer::Messages(m) | Answer::Cancel { reply: m, .. } => m,
        Answer::Stream(mut s) => {
            let mut out = Vec::new();
            while let Some(m) = s.next_message() {
                out.push(m.expect("the stream does not fail"));
            }
            out
        }
    }
}

/// The batches of a stream of `FlightData`, read back through the exchange format.
fn batches(data: &[Vec<u8>]) -> (SchemaRef, Vec<RecordBatch>) {
    let mut reader = StreamReader::default();
    for d in data {
        let d = FlightData::decode(d).expect("FlightData");
        reader.push(&0xFFFF_FFFFu32.to_le_bytes());
        reader.push(&i32::try_from(d.data_header.len()).expect("small").to_le_bytes());
        reader.push(&d.data_header);
        reader.push(&d.data_body);
    }
    reader.push(&teseladb_columns::ipc::END_OF_STREAM);
    let mut schema = None;
    let mut out = Vec::new();
    loop {
        match reader.next_item().expect("valid").expect("whole") {
            StreamItem::Schema(s) => schema = Some(s),
            StreamItem::Batch(b) => out.push(b),
            StreamItem::End => break,
        }
    }
    (schema.expect("a schema"), out)
}

fn info_of(
    service: &mut FlightService,
    engine: &mut Engine,
    command: &Command,
) -> Result<FlightInfo, Status> {
    let descriptor = FlightDescriptor::of_command(command).encode();
    let answer = service.call("GetFlightInfo", &[descriptor], engine)?;
    Ok(FlightInfo::decode(&messages(answer)[0]).expect("FlightInfo"))
}

fn fetch(
    service: &mut FlightService,
    engine: &mut Engine,
    info: &FlightInfo,
) -> (SchemaRef, Vec<RecordBatch>) {
    let ticket = info.endpoints[0].ticket.encode();
    let answer = service.call("DoGet", &[ticket], engine).expect("DoGet");
    batches(&messages(answer))
}

#[test]
fn each_message_is_read_as_it_is_written() {
    let d = FlightDescriptor { kind: 1, cmd: vec![], path: vec!["a".into(), String::new()] };
    assert_eq!(FlightDescriptor::decode(&d.encode()), Ok(d.clone()));
    let info = FlightInfo {
        schema: vec![1, 2],
        descriptor: Some(d),
        endpoints: vec![teseladb_sqlwire::flight::messages::FlightEndpoint {
            ticket: Ticket { ticket: vec![9] },
            locations: vec!["grpc+tls://node:27310".into()],
        }],
        total_records: -1,
        total_bytes: 42,
        ordered: true,
    };
    assert_eq!(FlightInfo::decode(&info.encode()), Ok(info));
    let data = FlightData {
        descriptor: None,
        data_header: vec![1],
        app_metadata: vec![],
        data_body: vec![2; 300],
    };
    assert_eq!(FlightData::decode(&data.encode()), Ok(data));
    let action = Action { kind: "CreatePreparedStatement".into(), body: vec![7] };
    assert_eq!(Action::decode(&action.encode()), Ok(action));
    assert_eq!(Action::decode_result(&Action::result(b"x")), Ok(b"x".to_vec()));
    let h = Handshake { protocol_version: 1, payload: b"token".to_vec() };
    assert_eq!(Handshake::decode(&h.encode()), Ok(h));
    for command in [
        Command::StatementQuery { query: "SELECT 1".into() },
        Command::TicketStatementQuery { handle: b"SELECT 1".to_vec() },
        Command::PreparedStatementQuery { handle: b"p1".to_vec() },
        Command::GetCatalogs,
        Command::GetDbSchemas { catalog: Some(String::new()), pattern: Some("s%".into()) },
        Command::GetTables {
            catalog: None,
            schema_pattern: Some("shop".into()),
            table_pattern: None,
            table_types: vec!["TABLE".into(), "VIEW".into()],
            include_schema: true,
        },
        Command::GetTableTypes,
        Command::GetSqlInfo { info: vec![0, 1, 500] },
        Command::StatementUpdate { query: "DELETE FROM t".into() },
        Command::CreatePreparedStatementRequest { query: "SELECT 2".into() },
        Command::CreatePreparedStatementResult {
            handle: b"p1".to_vec(),
            dataset_schema: vec![1],
            parameter_schema: vec![],
        },
        Command::ClosePreparedStatementRequest { handle: b"p1".to_vec() },
    ] {
        assert_eq!(Command::from_any(&command.to_any()), Ok(command.clone()), "{command:?}");
    }
}

#[test]
fn a_command_of_another_type_or_unknown_is_told_apart() {
    let mut w = teseladb_sqlwire::flight::proto::Writer::default();
    w.str(1, "type.googleapis.com/other.Message");
    assert!(Command::from_any(&w.out).is_err());
    let mut w = teseladb_sqlwire::flight::proto::Writer::default();
    w.str(1, "type.googleapis.com/arrow.flight.protocol.sql.CommandStatementSubstraitPlan");
    assert_eq!(
        Command::from_any(&w.out),
        Ok(Command::Other("CommandStatementSubstraitPlan".into()))
    );
}

#[test]
fn the_commands_of_keys_and_types_are_read_as_they_are_written() {
    use teseladb_sqlwire::flight::messages::TableRef;
    let orders = TableRef {
        catalog: Some("teseladb".into()),
        db_schema: Some(String::new()),
        table: "orders".into(),
    };
    let leads = TableRef { catalog: None, db_schema: None, table: "leads".into() };
    for command in [
        Command::GetPrimaryKeys(orders.clone()),
        Command::GetExportedKeys(leads.clone()),
        Command::GetImportedKeys(orders.clone()),
        Command::GetCrossReference { pk: orders, fk: leads },
        Command::GetXdbcTypeInfo { data_type: None },
        Command::GetXdbcTypeInfo { data_type: Some(0) },
        Command::GetXdbcTypeInfo { data_type: Some(-5) },
    ] {
        assert_eq!(Command::from_any(&command.to_any()), Ok(command.clone()), "{command:?}");
    }
}

/// The drivers list the node's types (`getTypeInfo`): each with Flight SQL's 19 columns, sorted by data type, and
/// those of one data type when it is asked for.
#[test]
fn the_types_of_the_node_are_listed_by_data_type() {
    let (mut service, mut engine) = (FlightService::default(), Engine::default());
    let all = Command::GetXdbcTypeInfo { data_type: None };
    let info = info_of(&mut service, &mut engine, &all).expect("types");
    assert_eq!(schema_of_message(&info.schema).expect("schema").fields.len(), 19);
    let (_, got) = fetch(&mut service, &mut engine, &info);
    let codes = got[0]
        .column(1)
        .as_any()
        .downcast_ref::<teseladb_columns::array::Int32Array>()
        .expect("int32")
        .values()
        .to_vec();
    let mut sorted = codes.clone();
    sorted.sort_unstable();
    assert_eq!(codes, sorted);
    let names = got[0].column(0).as_any().downcast_ref::<StringArray>().expect("text");
    let names: Vec<&str> = (0..names.len()).map(|i| names.value(i)).collect();
    for name in ["BIGINT", "VARCHAR", "TIMESTAMP", "DECIMAL", "BOOLEAN"] {
        assert!(names.contains(&name), "{name} in {names:?}");
    }
    let bigint = Command::GetXdbcTypeInfo { data_type: Some(-5) };
    let info = info_of(&mut service, &mut engine, &bigint).expect("types");
    let (_, got) = fetch(&mut service, &mut engine, &info);
    assert_eq!(got[0].num_rows(), 1);
    let none = Command::GetXdbcTypeInfo { data_type: Some(1_000) };
    let info = info_of(&mut service, &mut engine, &none).expect("types");
    assert_eq!(fetch(&mut service, &mut engine, &info).1[0].num_rows(), 0);
}

/// Every collection is keyed by `_id` (`_id_`), named exactly, not by pattern; a view has no key and the node
/// declares no foreign key, so the commands of foreign keys answer no row with Flight SQL's schema.
#[test]
fn a_collection_is_keyed_by_its_id_and_no_foreign_key_is_declared() {
    use teseladb_sqlwire::flight::messages::TableRef;
    let (mut service, mut engine) = (FlightService::default(), Engine::default());
    let keys = |table: &str, db_schema: Option<&str>| {
        Command::GetPrimaryKeys(TableRef {
            catalog: None,
            db_schema: db_schema.map(str::to_owned),
            table: table.into(),
        })
    };
    let info = info_of(&mut service, &mut engine, &keys("orders", Some("shop"))).expect("keys");
    assert_eq!(schema_of_message(&info.schema).expect("schema").fields.len(), 6);
    let (_, got) = fetch(&mut service, &mut engine, &info);
    assert_eq!(got[0].num_rows(), 1);
    let column = got[0].column(3).as_any().downcast_ref::<StringArray>().expect("text");
    assert_eq!(column.value(0), "_id");
    for (table, schema) in [("order_view", None), ("ord%", None), ("orders", Some("sales"))] {
        let info = info_of(&mut service, &mut engine, &keys(table, schema)).expect("keys");
        assert_eq!(fetch(&mut service, &mut engine, &info).1[0].num_rows(), 0, "{table}");
    }
    let leads = TableRef { catalog: None, db_schema: None, table: "leads".into() };
    for command in [
        Command::GetExportedKeys(leads.clone()),
        Command::GetImportedKeys(leads.clone()),
        Command::GetCrossReference { pk: leads.clone(), fk: leads },
    ] {
        let info = info_of(&mut service, &mut engine, &command).expect("keys");
        let (schema, got) = fetch(&mut service, &mut engine, &info);
        assert_eq!(schema.fields.len(), 13);
        assert_eq!(got.iter().map(RecordBatch::num_rows).sum::<usize>(), 0);
    }
}

/// The fields a message leaves out are left out of its bytes and read back as absent, and a field a reader does not
/// know (number 9 here, a varint) is skipped wherever it comes, as protocol buffers ask.
#[test]
fn absent_fields_round_trip_and_unknown_fields_are_skipped() {
    use teseladb_sqlwire::flight::messages::{
        CancelFlightInfoRequest, PollInfo, cancel_result, decode_cancel_result, decode_put_result,
        put_result,
    };
    const UNKNOWN: [u8; 2] = [0x48, 0x01];
    let bare = FlightInfo { total_records: 3, ..FlightInfo::default() };
    assert_eq!(FlightInfo::decode(&bare.encode()), Ok(bare.clone()));
    let polled = PollInfo {
        info: bare.clone(),
        flight_descriptor: Some(FlightDescriptor { kind: 2, cmd: b"c".to_vec(), path: vec![] }),
        progress: None,
    };
    assert_eq!(PollInfo::decode(&polled.encode()), Ok(polled.clone()));
    let with_unknown = |bytes: Vec<u8>| [UNKNOWN.to_vec(), bytes].concat();
    let request = CancelFlightInfoRequest { info: bare };
    assert_eq!(CancelFlightInfoRequest::decode(&with_unknown(request.encode())), Ok(request));
    assert_eq!(decode_cancel_result(&with_unknown(cancel_result(2))), Ok(2));
    assert_eq!(decode_put_result(&with_unknown(put_result(b"p7"))), Ok(Some(b"p7".to_vec())));
    let inner = [UNKNOWN.to_vec(), vec![0x0a, 2], b"p8".to_vec()].concat();
    let outer = [vec![0x0a, u8::try_from(inner.len()).expect("short")], inner].concat();
    assert_eq!(decode_put_result(&outer), Ok(Some(b"p8".to_vec())));
    assert_eq!(decode_put_result(&UNKNOWN), Ok(None), "no metadata, no handle");
}

/// What the engine lists is held to the command's patterns, kinds and names all the same, and the tables keyed by
/// `_id` come sorted by schema; a catalog that is not the node's has no keys.
#[test]
fn the_tables_an_engine_lists_are_held_to_the_command_whatever_it_gives() {
    use teseladb_sqlwire::flight::messages::TableRef;
    let mut service = FlightService::default();
    let mut engine = Engine { careless: true, ..Engine::default() };
    let tables = Command::GetTables {
        catalog: None,
        schema_pattern: Some("shop".into()),
        table_pattern: Some("ord%".into()),
        table_types: vec!["TABLE".into()],
        include_schema: false,
    };
    let info = info_of(&mut service, &mut engine, &tables).expect("tables");
    let (_, got) = fetch(&mut service, &mut engine, &info);
    let names = got[0].column(2).as_any().downcast_ref::<StringArray>().expect("text");
    assert_eq!((names.len(), names.value(0)), (1, "orders"));
    let keys = |catalog: Option<&str>, db_schema: Option<&str>| {
        Command::GetPrimaryKeys(TableRef {
            catalog: catalog.map(str::to_owned),
            db_schema: db_schema.map(str::to_owned),
            table: "orders".into(),
        })
    };
    let info = info_of(&mut service, &mut engine, &keys(None, None)).expect("keys");
    let (_, got) = fetch(&mut service, &mut engine, &info);
    let schemas = got[0].column(1).as_any().downcast_ref::<StringArray>().expect("text");
    let listed: Vec<&str> = (0..schemas.len()).map(|i| schemas.value(i)).collect();
    assert_eq!(listed, ["sales", "shop"]);
    let info =
        info_of(&mut service, &mut engine, &keys(Some("teseladb"), Some("shop"))).expect("k");
    assert_eq!(fetch(&mut service, &mut engine, &info).1[0].num_rows(), 1);
    let info = info_of(&mut service, &mut engine, &keys(Some("another"), None)).expect("keys");
    assert_eq!(fetch(&mut service, &mut engine, &info).1[0].num_rows(), 0);
}

/// A command that is not of the catalog (an action's body, a ticket of a query, one unknown) is not served as a
/// flight nor as a ticket: `UNIMPLEMENTED`.
#[test]
fn a_command_that_is_not_of_the_catalog_is_not_served_as_a_flight_or_a_ticket() {
    let (mut service, mut engine) = (FlightService::default(), Engine::default());
    for command in [
        Command::CreatePreparedStatementRequest { query: "SELECT 1".into() },
        Command::ClosePreparedStatementRequest { handle: b"p1".to_vec() },
        Command::Other("CommandStatementSubstraitPlan".into()),
    ] {
        let refused = info_of(&mut service, &mut engine, &command).expect_err("not a flight");
        assert_eq!(refused.code, Code::Unimplemented, "{command:?}");
        let ticket = Ticket { ticket: command.to_any() }.encode();
        let refused = service.call("DoGet", &[ticket], &mut engine).err();
        assert_eq!(refused.map(|s| s.code), Some(Code::Unimplemented), "{command:?}");
    }
    let write =
        Ticket { ticket: Command::StatementUpdate { query: "DELETE FROM t".into() }.to_any() };
    let refused = service.call("DoGet", &[write.encode()], &mut engine).err();
    assert_eq!(refused.map(|s| s.code), Some(Code::Unimplemented));
    let not_text =
        Ticket { ticket: Command::TicketStatementQuery { handle: vec![0xff, 0xfe] }.to_any() };
    let refused = service.call("DoGet", &[not_text.encode()], &mut engine).err();
    assert_eq!(refused.map(|s| s.code), Some(Code::InvalidArgument));
}

#[test]
fn a_query_gives_its_schema_then_its_rows_through_its_ticket() {
    let (mut service, mut engine) = (FlightService::default(), Engine::default());
    let info = info_of(
        &mut service,
        &mut engine,
        &Command::StatementQuery { query: "SELECT n, s FROM t".into() },
    )
    .expect("planned");
    assert_eq!(schema_of_message(&info.schema).expect("schema").fields, rows_schema().fields);
    assert_eq!(info.total_records, -1);
    assert!(engine.ran.is_empty(), "planning does not run the query");
    let (schema, got) = fetch(&mut service, &mut engine, &info);
    assert_eq!(schema.fields, rows_schema().fields);
    assert_eq!(got, [rows(), rows().slice(1, 1)]);
    assert_eq!(engine.ran, ["SELECT n, s FROM t"]);
    let answer = service.call(
        "GetSchema",
        &[FlightDescriptor::of_command(&Command::StatementQuery { query: "SELECT 1".into() })
            .encode()],
        &mut engine,
    );
    let schema = teseladb_sqlwire::flight::messages::Action::decode_result(
        &messages(answer.expect("schema"))[0],
    )
    .expect("SchemaResult");
    assert_eq!(schema_of_message(&schema).expect("schema").fields, rows_schema().fields);
}

/// `PollFlightInfo` answers at the first poll with the whole flight, complete (no descriptor to poll again) and its
/// progress done, whose ticket `DoGet` fetches as `GetFlightInfo`'s; an error is the same status.
#[test]
fn poll_flight_info_answers_the_complete_flight_at_once() {
    use teseladb_sqlwire::flight::messages::PollInfo;
    let (mut service, mut engine) = (FlightService::default(), Engine::default());
    let query = Command::StatementQuery { query: "SELECT n, s FROM t".into() };
    let descriptor = FlightDescriptor::of_command(&query).encode();
    let answer = service.call("PollFlightInfo", &[descriptor], &mut engine).expect("polled");
    let poll = PollInfo::decode(&messages(answer)[0]).expect("PollInfo");
    assert_eq!(PollInfo::decode(&poll.encode()), Ok(poll.clone()));
    assert_eq!(poll.flight_descriptor, None, "complete");
    assert_eq!(poll.progress, Some(1.0));
    let (schema, got) = fetch(&mut service, &mut engine, &poll.info);
    assert_eq!(schema.fields, rows_schema().fields);
    assert_eq!(got.len(), 2);
    let bad = FlightDescriptor::of_command(&Command::StatementQuery { query: "nonsense".into() });
    let refused = service.call("PollFlightInfo", &[bad.encode()], &mut engine).err();
    assert_eq!(refused.map(|s| s.code), Some(Code::InvalidArgument));
}

#[test]
fn a_query_with_an_error_gives_its_status() {
    let (mut service, mut engine) = (FlightService::default(), Engine::default());
    let err =
        info_of(&mut service, &mut engine, &Command::StatementQuery { query: "nonsense".into() })
            .expect_err("refused");
    assert_eq!(err.code, Code::InvalidArgument);
}

#[test]
fn the_catalog_commands_list_what_the_engine_gives() {
    let (mut service, mut engine) = (FlightService::default(), Engine::default());
    let info = info_of(&mut service, &mut engine, &Command::GetCatalogs).expect("catalogs");
    let (_, got) = fetch(&mut service, &mut engine, &info);
    assert_eq!(got[0].num_rows(), 1);
    let command = Command::GetDbSchemas { catalog: None, pattern: Some("s_l%".into()) };
    let info = info_of(&mut service, &mut engine, &command).expect("schemas");
    let (_, got) = fetch(&mut service, &mut engine, &info);
    let names =
        got[0].column(1).as_any().downcast_ref::<StringArray>().expect("text").value(0).to_owned();
    assert_eq!((got[0].num_rows(), names.as_str()), (1, "sales"));
    let command = Command::GetTables {
        catalog: Some("teseladb".into()),
        schema_pattern: Some("shop".into()),
        table_pattern: Some("%order%".into()),
        table_types: vec!["TABLE".into()],
        include_schema: true,
    };
    let info = info_of(&mut service, &mut engine, &command).expect("tables");
    let (schema, got) = fetch(&mut service, &mut engine, &info);
    assert_eq!(schema.fields.len(), 5);
    assert_eq!(got[0].num_rows(), 1);
    let table_schema = got[0]
        .column(4)
        .as_any()
        .downcast_ref::<teseladb_columns::array::BinaryArray>()
        .expect("bytes")
        .value(0)
        .to_vec();
    assert_eq!(schema_of_message(&table_schema).expect("schema").fields, rows_schema().fields);
    let other_catalog = Command::GetTables {
        catalog: Some("another".into()),
        schema_pattern: None,
        table_pattern: None,
        table_types: vec![],
        include_schema: false,
    };
    let info = info_of(&mut service, &mut engine, &other_catalog).expect("tables");
    assert_eq!(fetch(&mut service, &mut engine, &info).1[0].num_rows(), 0);
    let info = info_of(&mut service, &mut engine, &Command::GetTableTypes).expect("types");
    assert_eq!(fetch(&mut service, &mut engine, &info).1[0].num_rows(), 2);
}

/// `GetFlightInfo` of a catalog command gives its fixed schema without listing; `DoGet` lists in the order Flight
/// SQL asks for (schema, then table), and describes the columns only of the tables it lists and only when the
/// command asks for their schema.
#[test]
fn tables_are_listed_in_order_and_described_only_when_their_schema_is_asked_for() {
    let (mut service, mut engine) = (FlightService::default(), Engine::default());
    let all = |include_schema| Command::GetTables {
        catalog: None,
        schema_pattern: None,
        table_pattern: None,
        table_types: vec![],
        include_schema,
    };
    let info = info_of(&mut service, &mut engine, &all(true)).expect("tables");
    assert_eq!(schema_of_message(&info.schema).expect("schema").fields.len(), 5);
    assert!(engine.described.is_empty(), "planning lists nothing");
    let info = info_of(&mut service, &mut engine, &all(false)).expect("tables");
    let (schema, got) = fetch(&mut service, &mut engine, &info);
    assert_eq!(schema.fields.len(), 4);
    assert!(engine.described.is_empty(), "names only: no table is described");
    let names = |batch: &RecordBatch, column: usize| -> Vec<String> {
        let texts = batch.column(column).as_any().downcast_ref::<StringArray>().expect("text");
        (0..texts.len()).map(|i| texts.value(i).to_owned()).collect()
    };
    assert_eq!(names(&got[0], 1), ["sales", "shop", "shop"]);
    assert_eq!(names(&got[0], 2), ["leads", "order_view", "orders"]);
    let one = Command::GetTables {
        catalog: None,
        schema_pattern: Some("shop".into()),
        table_pattern: Some("order\\_view".into()),
        table_types: vec![],
        include_schema: true,
    };
    let info = info_of(&mut service, &mut engine, &one).expect("tables");
    let (_, got) = fetch(&mut service, &mut engine, &info);
    assert_eq!(got[0].num_rows(), 1);
    assert_eq!(engine.described, ["order_view"], "only the table listed is described");
    let info =
        info_of(&mut service, &mut engine, &Command::GetDbSchemas { catalog: None, pattern: None })
            .expect("schemas");
    let (_, got) = fetch(&mut service, &mut engine, &info);
    assert_eq!(names(&got[0], 1), ["sales", "shop"]);
}

#[test]
fn the_services_information_is_a_dense_union_by_identifier() {
    let (mut service, mut engine) = (FlightService::default(), Engine::default());
    let info = info_of(&mut service, &mut engine, &Command::GetSqlInfo { info: vec![1, 3] })
        .expect("info");
    let (_, got) = fetch(&mut service, &mut engine, &info);
    let values = got[0].column(1).as_any().downcast_ref::<UnionArray>().expect("union");
    assert_eq!(values.len(), 2);
    assert_eq!(values.type_ids(), &[0, 1]);
    let all =
        info_of(&mut service, &mut engine, &Command::GetSqlInfo { info: vec![] }).expect("info");
    assert_eq!(fetch(&mut service, &mut engine, &all).1[0].num_rows(), 4);
    // An enumeration of Flight SQL goes as `int32_bitmask`, the union's fourth type.
    let info =
        info_of(&mut service, &mut engine, &Command::GetSqlInfo { info: vec![8] }).expect("info");
    let (_, got) = fetch(&mut service, &mut engine, &info);
    let values = got[0].column(1).as_any().downcast_ref::<UnionArray>().expect("union");
    assert_eq!(values.type_ids(), &[3]);
    let int32 = values
        .child(3)
        .as_any()
        .downcast_ref::<teseladb_columns::array::Int32Array>()
        .expect("int32_bitmask");
    assert_eq!(int32.value(values.value_offset(0)), 0);
}

#[test]
fn a_prepared_statement_is_created_run_and_closed() {
    let (mut service, mut engine) = (FlightService::default(), Engine::default());
    let create = Action {
        kind: ACTION_CREATE_PREPARED.into(),
        body: Command::CreatePreparedStatementRequest { query: "SELECT n FROM t".into() }.to_any(),
    };
    let results =
        messages(service.call("DoAction", &[create.encode()], &mut engine).expect("created"));
    let body = Action::decode_result(&results[0]).expect("Result");
    let Ok(Command::CreatePreparedStatementResult { handle, dataset_schema, .. }) =
        Command::from_any(&body)
    else {
        panic!("not a prepared statement");
    };
    assert_eq!(schema_of_message(&dataset_schema).expect("schema").fields, rows_schema().fields);
    let run = Command::PreparedStatementQuery { handle: handle.clone() };
    let info = info_of(&mut service, &mut engine, &run).expect("planned");
    assert_eq!(fetch(&mut service, &mut engine, &info).1.len(), 2);
    let close = Action {
        kind: ACTION_CLOSE_PREPARED.into(),
        body: Command::ClosePreparedStatementRequest { handle }.to_any(),
    };
    assert!(
        messages(service.call("DoAction", &[close.encode()], &mut engine).expect("closed"))
            .is_empty()
    );
    assert_eq!(info_of(&mut service, &mut engine, &run).expect_err("gone").code, Code::NotFound);
}

#[test]
fn writes_and_methods_not_served_are_refused() {
    let (mut service, mut engine) = (FlightService::default(), Engine::default());
    let err = info_of(
        &mut service,
        &mut engine,
        &Command::StatementUpdate { query: "DELETE FROM t".into() },
    )
    .expect_err("refused");
    assert_eq!(err.code, Code::Unimplemented);
    for write in [
        Command::StatementUpdate { query: "DELETE FROM t".into() },
        Command::PreparedStatementUpdate { handle: b"p1".to_vec() },
        Command::Other("CommandStatementIngest".into()),
    ] {
        let put = FlightData {
            descriptor: Some(FlightDescriptor::of_command(&write)),
            ..FlightData::default()
        };
        assert_eq!(
            service.call("DoPut", &[put.encode()], &mut engine).err().map(|s| s.code),
            Some(Code::Unimplemented),
            "{write:?}"
        );
    }
    for method in ["DoExchange", "ListFlights", "Nonsense"] {
        assert_eq!(
            service.call(method, &[], &mut engine).err().map(|s| s.code),
            Some(Code::Unimplemented),
            "{method}"
        );
    }
    assert_eq!(
        service.call("DoGet", &[], &mut engine).err().map(|s| s.code),
        Some(Code::InvalidArgument)
    );
    let path = FlightDescriptor { kind: 1, cmd: vec![], path: vec!["t".into()] }.encode();
    assert_eq!(
        service.call("GetFlightInfo", &[path], &mut engine).err().map(|s| s.code),
        Some(Code::InvalidArgument)
    );
}

#[test]
fn the_handshake_answers_with_its_payload_and_the_actions_are_listed() {
    let (mut service, mut engine) = (FlightService::default(), Engine::default());
    let h = Handshake { protocol_version: 0, payload: b"x".to_vec() };
    assert_eq!(
        messages(service.call("Handshake", &[h.encode()], &mut engine).expect("handshake")),
        [h.encode()]
    );
    assert_eq!(messages(service.call("ListActions", &[], &mut engine).expect("actions")).len(), 3);
}

/// 025 FR-076 (the contract's `DoAction` takes `CancelFlightInfo`): the action's body is the request itself, not a
/// command in an `Any`; the service gives the server the tickets of the flight to stop and the reply `CANCELLED`.
/// The deprecated `CancelQuery` is an alias of `CancelFlightInfo`: its body is the `FlightInfo` as bytes in a command
/// in its `Any`, and its result `CANCEL_RESULT_CANCELLED` in one too; the tickets to stop are the same.
#[test]
fn cancel_query_is_the_alias_of_cancel_flight_info() {
    use teseladb_sqlwire::flight::service::ACTION_CANCEL_QUERY;
    let (mut service, mut engine) = (FlightService::default(), Engine::default());
    let info = info_of(
        &mut service,
        &mut engine,
        &Command::StatementQuery { query: "SELECT n, s FROM t".into() },
    )
    .expect("planned");
    let request = Command::CancelQueryRequest { info: info.encode() };
    assert_eq!(Command::from_any(&request.to_any()), Ok(request.clone()));
    let action = Action { kind: ACTION_CANCEL_QUERY.into(), body: request.to_any() };
    let Answer::Cancel { tickets, reply } =
        service.call("DoAction", &[action.encode()], &mut engine).expect("cancelled")
    else {
        panic!("not a cancellation");
    };
    assert_eq!(tickets, [info.endpoints[0].ticket.ticket.clone()]);
    let body = Action::decode_result(&reply[0]).expect("Result");
    assert_eq!(Command::from_any(&body), Ok(Command::CancelQueryResult { result: 1 }));
    let wrong = Action { kind: ACTION_CANCEL_QUERY.into(), body: Command::GetCatalogs.to_any() };
    let refused = service.call("DoAction", &[wrong.encode()], &mut engine).err();
    assert_eq!(refused.map(|s| s.code), Some(Code::InvalidArgument));
}

#[test]
fn cancel_flight_info_names_the_tickets_to_stop_and_answers_cancelled() {
    use teseladb_sqlwire::flight::messages::{
        CANCEL_STATUS_CANCELLED, CancelFlightInfoRequest, decode_cancel_result,
    };
    use teseladb_sqlwire::flight::service::ACTION_CANCEL;
    let (mut service, mut engine) = (FlightService::default(), Engine::default());
    let info = info_of(
        &mut service,
        &mut engine,
        &Command::StatementQuery { query: "SELECT n, s FROM t".into() },
    )
    .expect("planned");
    let request = CancelFlightInfoRequest { info: info.clone() };
    assert_eq!(CancelFlightInfoRequest::decode(&request.encode()), Ok(request.clone()));
    let action = Action { kind: ACTION_CANCEL.into(), body: request.encode() };
    let Answer::Cancel { tickets, reply } =
        service.call("DoAction", &[action.encode()], &mut engine).expect("cancelled")
    else {
        panic!("not a cancellation");
    };
    assert_eq!(tickets, [info.endpoints[0].ticket.ticket.clone()]);
    let body = Action::decode_result(&reply[0]).expect("Result");
    assert_eq!(decode_cancel_result(&body), Ok(CANCEL_STATUS_CANCELLED));
    let damaged = Action { kind: ACTION_CANCEL.into(), body: vec![0x0a, 0x05, 0x01] };
    let refused = service.call("DoAction", &[damaged.encode()], &mut engine).err();
    assert_eq!(refused.map(|s| s.code), Some(Code::InvalidArgument));
}

/// Clients send actions the node does not take: a closing session on disconnect (`CloseSession`, whose body is not a
/// command in its `Any`), transactions, the old `CancelQuery`. Each is refused as not served, which clients skip,
/// never as a malformed request; a known action with another body is the malformed one.
#[test]
fn actions_the_node_does_not_take_answer_unimplemented_whatever_their_body() {
    let (mut service, mut engine) = (FlightService::default(), Engine::default());
    let begin = Action {
        kind: "BeginTransaction".into(),
        body: Command::Other("ActionBeginTransactionRequest".into()).to_any(),
    };
    for action in [
        Action { kind: "CloseSession".into(), body: Vec::new() },
        Action { kind: "SetSessionOptions".into(), body: vec![0x0a, 0x00] },
        begin,
        Action { kind: "EndTransaction".into(), body: vec![0x0a, 0x01, 0x01] },
        Action { kind: "CreatePreparedSubstraitPlan".into(), body: vec![0xff] },
    ] {
        let refused = service.call("DoAction", &[action.encode()], &mut engine).err();
        assert_eq!(refused.map(|s| s.code), Some(Code::Unimplemented), "{}", action.kind);
    }
    let wrong_body = Action {
        kind: ACTION_CREATE_PREPARED.into(),
        body: Command::ClosePreparedStatementRequest { handle: b"p1".to_vec() }.to_any(),
    };
    let refused = service.call("DoAction", &[wrong_body.encode()], &mut engine).err();
    assert_eq!(refused.map(|s| s.code), Some(Code::InvalidArgument));
}

#[test]
fn patterns_match_as_like_does() {
    assert!(like("%", ""));
    assert!(like("s_l%", "sales"));
    assert!(!like("s_l%", "shop"));
    assert!(like("a%b%c", "aXXbYc"));
    assert!(!like("a%b%c", "aXXcYb"));
    assert!(like("año", "año"));
    assert!(!like("_", ""));
}

/// The drivers of BI tools look up `order_view` as `order\_view`, with the escape the port announces: the escaped
/// `_` and `%` match only themselves.
#[test]
fn an_escaped_wildcard_of_a_pattern_matches_only_itself() {
    assert!(like("order\\_view", "order_view"));
    assert!(!like("order\\_view", "orderXview"));
    assert!(like("a\\%", "a%"));
    assert!(!like("a\\%", "ab"));
    assert!(like("a\\\\b", "a\\b"));
    assert!(like("a\\", "a\\"), "a last escape alone matches itself");
    assert!(like("s\\_l%", "s_les"));
}

/// The `FlightData` of a `DoPut` of `batch` for prepared statement `handle`: the descriptor on the first, then the
/// schema's message and the batch's, each metadata without the padding a stream has, as a client may send it.
fn put_messages(handle: &[u8], batch: &RecordBatch) -> Vec<Vec<u8>> {
    use teseladb_columns::ipc::{EncodedMessage, batch_messages, schema_message};
    let unpadded = |m: EncodedMessage| {
        let mut header = m.metadata;
        for _ in 0..7 {
            if header.last() == Some(&0) {
                header.pop();
            }
        }
        FlightData {
            descriptor: None,
            data_header: header,
            app_metadata: vec![],
            data_body: m.body,
        }
    };
    let mut data = vec![unpadded(schema_message(&batch.schema()).expect("schema"))];
    data.extend(batch_messages(batch).expect("batch").into_iter().map(unpadded));
    data[0].descriptor = Some(FlightDescriptor::of_command(&Command::PreparedStatementQuery {
        handle: handle.to_vec(),
    }));
    data.iter().map(FlightData::encode).collect()
}

fn prepare(service: &mut FlightService, engine: &mut Engine, query: &str) -> (Vec<u8>, Vec<u8>) {
    let create = Action {
        kind: ACTION_CREATE_PREPARED.into(),
        body: Command::CreatePreparedStatementRequest { query: query.into() }.to_any(),
    };
    let results = messages(service.call("DoAction", &[create.encode()], engine).expect("created"));
    let body = Action::decode_result(&results[0]).expect("Result");
    let Ok(Command::CreatePreparedStatementResult { handle, parameter_schema, .. }) =
        Command::from_any(&body)
    else {
        panic!("not a prepared statement");
    };
    (handle, parameter_schema)
}

/// 025 FR-076 (the contract's `DoPut` takes the parameters of a prepared statement): the statement announces one
/// field per `$n`, `DoPut` binds a row of values with the types they come with (its metadata need not be padded),
/// answers the handle, and the next `DoGet` runs with them; no rows unbind them.
#[test]
fn do_put_binds_the_parameters_a_prepared_statement_runs_with() {
    use teseladb_sqlwire::flight::messages::decode_put_result;
    let (mut service, mut engine) = (FlightService::default(), Engine::default());
    let (handle, parameter_schema) =
        prepare(&mut service, &mut engine, "SELECT n FROM t WHERE n = $1 AND s = $2");
    let announced = schema_of_message(&parameter_schema).expect("schema of the parameters");
    let names: Vec<&str> = announced.fields().iter().map(|f| f.name().as_str()).collect();
    assert_eq!(names, ["$1", "$2"]);
    let (_, none) = prepare(&mut service, &mut engine, "SELECT n FROM t");
    assert!(none.is_empty(), "a statement without parameters announces none");
    let values = RecordBatch::try_new(
        Rc::new(Schema::new(vec![
            Field::new("a", DataType::Int32, true),
            Field::new("b", DataType::Utf8, true),
        ])),
        vec![
            Rc::new(teseladb_columns::array::Int32Array::from(vec![42])),
            Rc::new(StringArray::from(vec![None::<&str>])),
        ],
    )
    .expect("a batch");
    let put = messages(
        service.call("DoPut", &put_messages(&handle, &values), &mut engine).expect("bound"),
    );
    assert_eq!(decode_put_result(&put[0]), Ok(Some(handle.clone())));
    let run = Command::PreparedStatementQuery { handle: handle.clone() };
    let info = info_of(&mut service, &mut engine, &run).expect("planned");
    let (schema, got) = fetch(&mut service, &mut engine, &info);
    assert_eq!(schema.fields, rows_schema().fields);
    assert_eq!(got.len(), 2);
    assert_eq!(engine.ran_with.last(), Some(&vec![Value::Int64(42), Value::Null]));
    // A DoPut with the schema and no rows unbinds them.
    let empty = values.slice(0, 0);
    service.call("DoPut", &put_messages(&handle, &empty), &mut engine).expect("unbound");
    fetch(&mut service, &mut engine, &info);
    assert_eq!(engine.ran_with.last(), Some(&Vec::new()));
}

/// The JDBC drivers prepare with `?`: each one outside quotes is the node's `$1`, `$2`… in order, so the statement
/// announces them and runs with the values bound by position.
#[test]
fn a_statement_prepared_with_question_marks_takes_its_parameters_in_order() {
    let (mut service, mut engine) = (FlightService::default(), Engine::default());
    let (handle, parameter_schema) =
        prepare(&mut service, &mut engine, "SELECT n FROM t WHERE n = ? AND s = '?' AND s <> ?");
    assert_eq!(schema_of_message(&parameter_schema).expect("schema").fields().len(), 2);
    let values = RecordBatch::try_new(
        Rc::new(Schema::new(vec![
            Field::new("a", DataType::Int64, true),
            Field::new("b", DataType::Utf8, true),
        ])),
        vec![Rc::new(Int64Array::from(vec![1])), Rc::new(StringArray::from(vec!["x"]))],
    )
    .expect("a batch");
    service.call("DoPut", &put_messages(&handle, &values), &mut engine).expect("bound");
    let info = info_of(&mut service, &mut engine, &Command::PreparedStatementQuery { handle })
        .expect("planned");
    fetch(&mut service, &mut engine, &info);
    assert_eq!(
        engine.ran.last().map(String::as_str),
        Some("SELECT n FROM t WHERE n = $1 AND s = '?' AND s <> $2")
    );
    assert_eq!(engine.ran_with.last(), Some(&vec![Value::Int64(1), Value::Utf8("x".into())]));
}

#[test]
fn do_put_refuses_parameters_that_do_not_fit_their_statement() {
    let (mut service, mut engine) = (FlightService::default(), Engine::default());
    let (handle, _) = prepare(&mut service, &mut engine, "SELECT n FROM t WHERE n = $1");
    let one = |values: Vec<i64>| {
        RecordBatch::try_new(
            Rc::new(Schema::new(vec![Field::new("a", DataType::Int64, true)])),
            vec![Rc::new(Int64Array::from(values))],
        )
        .expect("a batch")
    };
    let code = |service: &mut FlightService, engine: &mut Engine, m: Vec<Vec<u8>>| {
        service.call("DoPut", &m, engine).err().map(|s| s.code)
    };
    let two_rows = put_messages(&handle, &one(vec![1, 2]));
    assert_eq!(code(&mut service, &mut engine, two_rows), Some(Code::InvalidArgument));
    let two_columns = RecordBatch::try_new(
        Rc::new(Schema::new(vec![
            Field::new("a", DataType::Int64, true),
            Field::new("b", DataType::Int64, true),
        ])),
        vec![Rc::new(Int64Array::from(vec![1])), Rc::new(Int64Array::from(vec![2]))],
    )
    .expect("a batch");
    let wrong = put_messages(&handle, &two_columns);
    assert_eq!(code(&mut service, &mut engine, wrong), Some(Code::InvalidArgument));
    let unknown = put_messages(b"nope", &one(vec![1]));
    assert_eq!(code(&mut service, &mut engine, unknown), Some(Code::NotFound));
    let mut cut = put_messages(&handle, &one(vec![1]));
    let last = cut.len() - 1;
    let mut damaged = FlightData::decode(&cut[last]).expect("FlightData");
    damaged.data_body.truncate(1);
    cut[last] = damaged.encode();
    assert_eq!(code(&mut service, &mut engine, cut), Some(Code::InvalidArgument));
    let no_descriptor = FlightData::default().encode();
    assert_eq!(code(&mut service, &mut engine, vec![no_descriptor]), Some(Code::InvalidArgument));
    assert_eq!(code(&mut service, &mut engine, Vec::new()), Some(Code::InvalidArgument));
    let unsigned = RecordBatch::try_new(
        Rc::new(Schema::new(vec![Field::new("a", DataType::UInt64, true)])),
        vec![Rc::new(teseladb_columns::array::UInt64Array::from(vec![u64::MAX]))],
    )
    .expect("a batch");
    let past = put_messages(&handle, &unsigned);
    assert_eq!(code(&mut service, &mut engine, past), Some(Code::InvalidArgument));
}

/// Binds one value of `column`'s type to a prepared statement of one parameter and gives what the statement ran
/// with, or the status `DoPut` refused it with.
fn bound_as(column: teseladb_columns::array::ArrayRef, ty: DataType) -> Result<Value, Code> {
    let (mut service, mut engine) = (FlightService::default(), Engine::default());
    let (handle, _) = prepare(&mut service, &mut engine, "SELECT n FROM t WHERE n = $1");
    let schema = Rc::new(Schema::new(vec![Field::new("a", ty, true)]));
    let values = RecordBatch::try_new(schema, vec![column]).expect("a batch");
    service.call("DoPut", &put_messages(&handle, &values), &mut engine).map_err(|s| s.code)?;
    let info = info_of(&mut service, &mut engine, &Command::PreparedStatementQuery { handle })
        .expect("planned");
    fetch(&mut service, &mut engine, &info);
    Ok(engine.ran_with.last().expect("ran").first().expect("one parameter").clone())
}

/// 025 FR-076: `DoPut` takes each parameter with the type it comes with: floats as Float64, booleans, every kind of
/// text and bytes, twelve fixed bytes as an ObjectId (others as bytes), decimals with their scale, days, and instants
/// of every unit as microseconds.
#[test]
fn do_put_takes_each_parameter_type_as_the_node_value_it_is() {
    use teseladb_columns::array::{
        BinaryArray, BooleanArray, Date32Array, Date64Array, Decimal128Array, FixedSizeBinaryArray,
        Float32Array, Float64Array, LargeBinaryArray, LargeStringArray, StringViewArray,
        TimestampMicrosecondArray, TimestampMillisecondArray, TimestampNanosecondArray,
        TimestampSecondArray, UInt32Array,
    };
    use teseladb_columns::schema::TimeUnit;
    let ts = |unit| DataType::Timestamp(unit, None);
    let cases: Vec<(teseladb_columns::array::ArrayRef, DataType, Value)> = vec![
        (Rc::new(UInt32Array::from(vec![7u32])), DataType::UInt32, Value::Int64(7)),
        (Rc::new(Float32Array::from(vec![1.5f32])), DataType::Float32, Value::Float64(1.5)),
        (Rc::new(Float64Array::from(vec![2.25])), DataType::Float64, Value::Float64(2.25)),
        (Rc::new(BooleanArray::from(vec![true])), DataType::Boolean, Value::Bool(true)),
        (
            Rc::new(LargeStringArray::from(vec!["año"])),
            DataType::LargeUtf8,
            Value::Utf8("año".into()),
        ),
        (
            Rc::new(StringViewArray::from(vec!["a text longer than twelve bytes"])),
            DataType::Utf8View,
            Value::Utf8("a text longer than twelve bytes".into()),
        ),
        (
            Rc::new(BinaryArray::from(vec![&[1u8, 2][..]])),
            DataType::Binary,
            Value::Binary(vec![1, 2]),
        ),
        (
            Rc::new(LargeBinaryArray::from(vec![&[3u8][..]])),
            DataType::LargeBinary,
            Value::Binary(vec![3]),
        ),
        (
            Rc::new(
                FixedSizeBinaryArray::try_from_iter(vec![[0xabu8; 12]].into_iter())
                    .expect("twelve bytes"),
            ),
            DataType::FixedSizeBinary(12),
            Value::ObjectId([0xab; 12]),
        ),
        (
            Rc::new(
                FixedSizeBinaryArray::try_from_iter(vec![[1u8, 2, 3, 4]].into_iter())
                    .expect("four bytes"),
            ),
            DataType::FixedSizeBinary(4),
            Value::Binary(vec![1, 2, 3, 4]),
        ),
        (
            Rc::new(
                Decimal128Array::from(vec![12_345i128])
                    .with_precision_and_scale(10, 2)
                    .expect("a decimal"),
            ),
            DataType::Decimal128(10, 2),
            Value::Decimal { unscaled: 12_345, scale: 2 },
        ),
        (Rc::new(Date32Array::from(vec![20_000])), DataType::Date32, Value::Date(20_000)),
        (
            Rc::new(Date64Array::from(vec![86_400_000i64])),
            DataType::Date64,
            Value::Timestamp(86_400_000_000),
        ),
        (
            Rc::new(TimestampSecondArray::from(vec![2i64])),
            ts(TimeUnit::Second),
            Value::Timestamp(2_000_000),
        ),
        (
            Rc::new(TimestampMillisecondArray::from(vec![3i64])),
            ts(TimeUnit::Millisecond),
            Value::Timestamp(3_000),
        ),
        (
            Rc::new(TimestampMicrosecondArray::from(vec![4i64])),
            ts(TimeUnit::Microsecond),
            Value::Timestamp(4),
        ),
        (
            Rc::new(TimestampNanosecondArray::from(vec![-1_500i64])),
            ts(TimeUnit::Nanosecond),
            Value::Timestamp(-2),
        ),
    ];
    for (column, ty, expected) in cases {
        assert_eq!(bound_as(column, ty.clone()), Ok(expected), "{ty:?}");
    }
    let negative_scale = Decimal128Array::from(vec![5i128])
        .with_precision_and_scale(10, -2)
        .expect("a decimal of negative scale");
    assert_eq!(
        bound_as(Rc::new(negative_scale), DataType::Decimal128(10, -2)),
        Err(Code::InvalidArgument)
    );
    let duration = teseladb_columns::array::DurationSecondArray::from(vec![1i64]);
    assert_eq!(
        bound_as(Rc::new(duration), DataType::Duration(TimeUnit::Second)),
        Err(Code::InvalidArgument),
        "a type the node does not take as a parameter"
    );
}

/// 026 FR-050, FR-059: a vector parameter comes as a list of fixed size of Float32, as a vector column goes out, or as
/// any list of numbers; each is the list of its numbers, which the statement takes as a vector. A list with a NULL
/// component keeps it, and a list of something else is refused.
#[test]
fn do_put_takes_a_list_of_numbers_as_a_vector() {
    use teseladb_columns::array::{FixedSizeListArray, Float32Array, ListArray, StringArray};
    use teseladb_columns::datatypes::{Float64Type, Int32Type};
    let element = Rc::new(Field::new_list_field(DataType::Float32, true));
    let fixed = FixedSizeListArray::new(
        Rc::clone(&element),
        2,
        Rc::new(Float32Array::from(vec![0.5f32, -1.0])),
        None,
    );
    let numbers = Value::List(vec![Value::Float64(0.5), Value::Float64(-1.0)]);
    let fixed_type = DataType::FixedSizeList(element, 2);
    assert_eq!(bound_as(Rc::new(fixed), fixed_type), Ok(numbers));
    let doubles =
        ListArray::from_iter_primitive::<Float64Type, _, _>(vec![Some(vec![Some(1.0), None])]);
    let doubles_type = doubles.data_type().clone();
    assert_eq!(
        bound_as(Rc::new(doubles), doubles_type),
        Ok(Value::List(vec![Value::Float64(1.0), Value::Null]))
    );
    let ints = ListArray::from_iter_primitive::<Int32Type, _, _>(vec![Some(vec![Some(3)])]);
    let ints_type = ints.data_type().clone();
    assert_eq!(bound_as(Rc::new(ints), ints_type), Ok(Value::List(vec![Value::Int64(3)])));
    let texts = ListArray::new(
        Rc::new(Field::new_list_field(DataType::Utf8, true)),
        teseladb_columns::buffer::OffsetBuffer::from_lengths([1]),
        Rc::new(StringArray::from(vec!["a"])),
        None,
    );
    let texts_type = texts.data_type().clone();
    assert_eq!(bound_as(Rc::new(texts), texts_type), Err(Code::InvalidArgument));
}

/// The metadata of a parameter message is a 32-bit length: one past it is refused before reading, and a stream with
/// no end message is refused as cut short.
#[test]
fn do_put_refuses_a_metadata_past_its_length_or_a_stream_with_no_batch() {
    let (mut service, mut engine) = (FlightService::default(), Engine::default());
    let (handle, _) = prepare(&mut service, &mut engine, "SELECT n FROM t WHERE n = $1");
    let only_descriptor = FlightData {
        descriptor: Some(FlightDescriptor::of_command(&Command::PreparedStatementQuery {
            handle: handle.clone(),
        })),
        ..FlightData::default()
    };
    // No messages at all: the stream ends at once, so nothing is bound and the handle is answered.
    let answer = service.call("DoPut", &[only_descriptor.encode()], &mut engine).expect("unbound");
    assert_eq!(messages(answer).len(), 1);
    let mut garbage = only_descriptor.clone();
    garbage.data_header = vec![0xff; 16];
    let refused = service.call("DoPut", &[garbage.encode()], &mut engine).err();
    assert_eq!(refused.map(|s| s.code), Some(Code::InvalidArgument));
}

fn create(service: &mut FlightService, engine: &mut Engine, query: String) -> Result<(), Status> {
    let create = Action {
        kind: ACTION_CREATE_PREPARED.into(),
        body: Command::CreatePreparedStatementRequest { query }.to_any(),
    };
    service.call("DoAction", &[create.encode()], engine).map(drop)
}

#[test]
fn a_connection_that_never_closes_its_prepared_statements_is_refused_more_past_the_limit() {
    let (mut service, mut engine) = (FlightService::default(), Engine::default());
    for i in 0..MAX_PREPARED {
        create(&mut service, &mut engine, format!("SELECT {i}")).expect("under the limit");
    }
    let refused = create(&mut service, &mut engine, "SELECT 1".into()).expect_err("past it");
    assert_eq!(refused.code, Code::ResourceExhausted);
}

#[test]
fn prepared_statements_hold_a_bounded_amount_of_text() {
    let (mut service, mut engine) = (FlightService::default(), Engine::default());
    let big = format!("SELECT {}", "1".repeat(4 << 20));
    let fits = MAX_PREPARED_BYTES / big.len();
    for _ in 0..fits {
        create(&mut service, &mut engine, big.clone()).expect("under the bytes");
    }
    let refused = create(&mut service, &mut engine, big).expect_err("past them");
    assert_eq!(refused.code, Code::ResourceExhausted);
}

/// The values `DoPut` binds count against the bytes the prepared statements of a connection hold: a parameter that
/// would pass them is refused with `RESOURCE_EXHAUSTED` and the statement keeps what it had.
#[test]
fn bound_parameters_count_against_the_bytes_the_prepared_statements_hold() {
    let (mut service, mut engine) = (FlightService::default(), Engine::default());
    let big = format!("SELECT {}", "1".repeat(4 << 20));
    for _ in 0..MAX_PREPARED_BYTES / big.len() {
        create(&mut service, &mut engine, big.clone()).expect("under the bytes");
    }
    let (handle, _) = prepare(&mut service, &mut engine, "SELECT n FROM t WHERE n = $1");
    let text = |s: String| {
        RecordBatch::try_new(
            Rc::new(Schema::new(vec![Field::new("a", DataType::Utf8, true)])),
            vec![Rc::new(StringArray::from(vec![s]))],
        )
        .expect("a batch")
    };
    service
        .call("DoPut", &put_messages(&handle, &text("small".into())), &mut engine)
        .expect("a small value fits");
    let refused = service
        .call("DoPut", &put_messages(&handle, &text("x".repeat(8 << 20))), &mut engine)
        .err();
    assert_eq!(refused.map(|s| s.code), Some(Code::ResourceExhausted));
    let info = info_of(&mut service, &mut engine, &Command::PreparedStatementQuery { handle })
        .expect("planned");
    fetch(&mut service, &mut engine, &info);
    assert_eq!(engine.ran_with.last(), Some(&vec![Value::Utf8("small".into())]));
}

#[test]
fn a_catalog_pattern_past_its_limit_is_refused_before_matching_any_name() {
    let (mut service, mut engine) = (FlightService::default(), Engine::default());
    let long = Some("%".repeat(MAX_PATTERN + 1));
    let schemas = Command::GetDbSchemas { catalog: None, pattern: long.clone() };
    let refused = info_of(&mut service, &mut engine, &schemas).expect_err("refused");
    assert_eq!(refused.code, Code::InvalidArgument);
    let tables = Command::GetTables {
        catalog: None,
        schema_pattern: None,
        table_pattern: long,
        table_types: vec![],
        include_schema: false,
    };
    let refused = info_of(&mut service, &mut engine, &tables).expect_err("refused");
    assert_eq!(refused.code, Code::InvalidArgument);
    let fits = Command::GetDbSchemas { catalog: None, pattern: Some("%".repeat(MAX_PATTERN)) };
    assert!(info_of(&mut service, &mut engine, &fits).is_ok());
}
