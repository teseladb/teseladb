//! The port of Flight SQL of a running node (025 T187; FR-076, FR-079, FR-094): gRPC over HTTP/2 (by prior knowledge
//! on a node without TLS), the information and schema of each command, the stream of a query's rows, prepared
//! statements, `CancelFlightInfo` of a streaming flight, writes refused, the states of errors, `Handshake` with a user
//! and a password answering a token of the connection, and the port closed without a configuration
//! (`--flight-port 0`). Its options and
//! `teseladb dev`'s ports are in `tests/cli.rs` and `src/dev.rs`.
#![cfg(target_os = "linux")]

mod common;
#[path = "common/flight_client.rs"]
mod flight_client;

use std::net::SocketAddr;

use common::{Client, READY, config, ok, wait_sql_ready_with};
use flight_client::{Answered, H2};
use teseladb_bson::{Document, Value};
use teseladb_columns::array::{Array, Int64Array, RecordBatch, StringArray};
use teseladb_columns::ipc::{StreamItem, StreamReader};
use teseladb_columns::schema::{DataType, SchemaRef};
use teseladb_http::grpc::Code;
use teseladb_http::server::Settings;
use teseladb_io::engine::disk::DiskPlace;
use teseladb_server::node::{Node, NodeConfig};
use teseladb_server::sql::flight::FlightPortConfig;
use teseladb_sqlwire::flight::messages::{
    Action, Command, FlightData, FlightDescriptor, FlightInfo,
};
use teseladb_sqlwire::flight::service::{ACTION_CLOSE_PREPARED, ACTION_CREATE_PREPARED};

/// A node with the port of Flight SQL in clear and a few orders in `shop`.
fn node() -> Node {
    let flight = FlightPortConfig {
        addrs: vec![SocketAddr::from(([127, 0, 0, 1], 0))],
        tls: None,
        settings: Settings::default(),
    };
    let cfg = NodeConfig { flight: Some(flight), ..config(Vec::new()) };
    let node = Node::start(cfg, DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(READY));
    let mut c = Client::new(&node);
    wait_sql_ready_with(&mut c);
    let docs: Vec<Value> = (0..5)
        .map(|i| {
            let country = if i % 2 == 0 { "ES" } else { "FR" };
            Value::Document(Document::new().with("_id", i).with("country", country))
        })
        .collect();
    let r = c.run("shop", Document::new().with("insert", "orders").with("documents", docs));
    assert!(ok(&r), "{r:?}");
    node
}

const SHOP: &[(&str, &str)] = &[("database", "shop")];

fn info(h2: &mut H2, command: &Command, metadata: &[(&str, &str)]) -> Answered {
    h2.call("GetFlightInfo", &[FlightDescriptor::of_command(command).encode()], metadata)
}

/// `GetFlightInfo` of `command`, then the `DoGet` of its ticket.
fn info_and_fetch(
    h2: &mut H2,
    command: &Command,
    metadata: &[(&str, &str)],
) -> (SchemaRef, Vec<RecordBatch>) {
    let answered = info(h2, command, metadata);
    fetch(h2, &answered, metadata)
}

/// The schema and batches of the `FlightData` of a `DoGet`.
fn batches(data: &[Vec<u8>]) -> (SchemaRef, Vec<RecordBatch>) {
    let mut reader = StreamReader::default();
    for d in data {
        let d = FlightData::decode(d).expect("FlightData");
        reader.push(&0xFFFF_FFFFu32.to_le_bytes());
        reader.push(&i32::try_from(d.data_header.len()).unwrap().to_le_bytes());
        reader.push(&d.data_header);
        reader.push(&d.data_body);
    }
    reader.push(&teseladb_columns::ipc::END_OF_STREAM);
    let (mut schema, mut out) = (None, Vec::new());
    loop {
        match reader.next_item().expect("valid").expect("whole") {
            StreamItem::Schema(s) => schema = Some(s),
            StreamItem::Batch(b) => out.push(b),
            StreamItem::End => break,
        }
    }
    (schema.expect("a schema"), out)
}

/// `DoGet` of the ticket of `answered` (a `FlightInfo`).
fn fetch(
    h2: &mut H2,
    answered: &Answered,
    metadata: &[(&str, &str)],
) -> (SchemaRef, Vec<RecordBatch>) {
    assert_eq!(answered.status, 0, "{answered:?}");
    let info = FlightInfo::decode(&answered.messages[0]).unwrap();
    let got = h2.call("DoGet", &[info.endpoints[0].ticket.encode()], metadata);
    assert_eq!(got.status, 0, "{got:?}");
    batches(&got.messages)
}

/// 025 T228 (FR-076): the stream of a query carries the types the planner gave its columns, as its batches came, and
/// the unique names of its columns: integers of each width, decimals, timestamps with their zone, dates, Struct,
/// List, Map and Interval; nothing goes as text in Extended JSON.
#[test]
fn every_type_of_a_statement_goes_as_its_arrow_type() {
    use teseladb_columns::schema::{IntervalUnit, TimeUnit};
    let node = node();
    let mut h2 = H2::connect(node.flight_addrs()[0]);
    let query = Command::StatementQuery {
        query: "SELECT CAST(1 AS INT) AS n, 2 AS n, CAST(3 AS SMALLINT) AS small, \
            CAST(1.5 AS DECIMAL(10, 2)) AS d, DATE '2026-11-30' AS dt, now() AS t, \
            named_struct('a', 1, 'b', 'x') AS s, make_array(1, 2, 3) AS l, map(['k'], [1]) AS m, \
            INTERVAL '1 day' AS i"
            .into(),
    };
    let answered = info(&mut h2, &query, SHOP);
    let (schema, got) = fetch(&mut h2, &answered, SHOP);
    let names: Vec<&str> = schema.fields().iter().map(|f| f.name().as_str()).collect();
    assert_eq!(names, ["n", "n_2", "small", "d", "dt", "t", "s", "l", "m", "i"]);
    let ty = |name: &str| schema.field_with_name(name).expect(name).data_type().clone();
    assert_eq!(ty("n"), DataType::Int32);
    assert_eq!(ty("n_2"), DataType::Int64);
    assert_eq!(ty("small"), DataType::Int16);
    assert_eq!(ty("d"), DataType::Decimal128(10, 2));
    assert_eq!(ty("dt"), DataType::Date32);
    assert!(matches!(ty("t"), DataType::Timestamp(TimeUnit::Nanosecond, Some(_))), "{:?}", ty("t"));
    assert!(matches!(ty("s"), DataType::Struct(_)), "{:?}", ty("s"));
    assert!(matches!(ty("l"), DataType::List(_) | DataType::LargeList(_)), "{:?}", ty("l"));
    assert!(matches!(ty("m"), DataType::Map(..)), "{:?}", ty("m"));
    assert_eq!(ty("i"), DataType::Interval(IntervalUnit::MonthDayNano));
    assert_eq!(got.iter().map(RecordBatch::num_rows).sum::<usize>(), 1);
    // Each batch has the stream's types.
    for batch in &got {
        let types: Vec<&DataType> =
            batch.schema_ref().fields().iter().map(|f| f.data_type()).collect();
        let want: Vec<&DataType> = schema.fields().iter().map(|f| f.data_type()).collect();
        assert_eq!(types, want);
    }
    node.stop();
}

/// 025 T228, T229 (FR-076): the stream of a `DoGet` is made from the statement's batches as they come: a query of
/// many batches gives them one by one, each with the column's own type.
#[test]
fn a_long_query_streams_its_batches_with_their_types() {
    let node = node();
    let mut c = Client::new(&node);
    let r = c.run("admin", Document::new().with("setParameter", 1).with("sqlBatchRows", 2_i64));
    assert!(ok(&r), "{r:?}");
    let mut h2 = H2::connect(node.flight_addrs()[0]);
    let query = Command::StatementQuery { query: "SELECT _id FROM orders ORDER BY _id".into() };
    let answered = info(&mut h2, &query, SHOP);
    let (schema, got) = fetch(&mut h2, &answered, SHOP);
    assert_eq!(schema.field(0).name(), "_id");
    // The documents' int32 `_id` is a column of Int64, as every integer of a collection (FR-020).
    assert_eq!(schema.field(0).data_type(), &DataType::Int64, "the column's type");
    assert_eq!(got.iter().map(RecordBatch::num_rows).collect::<Vec<_>>(), [2, 2, 1]);
    node.stop();
}

/// The cursors open on the node of `c`, as `serverStatus` counts them.
fn open_cursors(c: &mut Client) -> i64 {
    let s = c.run("admin", Document::new().with("serverStatus", 1));
    let Some(Value::Document(m)) = s.get("metrics") else { panic!("{s:?}") };
    let Some(Value::Document(cursor)) = m.get("cursor") else { panic!("{m:?}") };
    let Some(Value::Document(open)) = cursor.get("open") else { panic!("{cursor:?}") };
    match open.get("total") {
        Some(Value::Int64(n)) => *n,
        Some(Value::Int32(n)) => i64::from(*n),
        other => panic!("{other:?}"),
    }
}

/// 025 T229 (FR-076): `CancelFlightInfo` with the `FlightInfo` of a `DoGet` that streams stops that `DoGet`
/// (`CANCELLED`) and kills its cursor, which ends its statement; the action answers `CANCELLED`, and once nothing of
/// the flight runs it still answers `CANCELLED` (the flight's work is done either way).
#[test]
fn cancel_flight_info_stops_the_stream_of_its_flight_and_frees_its_cursor() {
    use teseladb_sqlwire::flight::messages::{
        CANCEL_STATUS_CANCELLED, CancelFlightInfoRequest, decode_cancel_result,
    };
    use teseladb_sqlwire::flight::service::ACTION_CANCEL;
    let node = node();
    let mut c = Client::new(&node);
    let r = c.run("admin", Document::new().with("setParameter", 1).with("sqlBatchRows", 2_i64));
    assert!(ok(&r), "{r:?}");
    let docs: Vec<Value> =
        (0..1_000).map(|i| Value::Document(Document::new().with("_id", i))).collect();
    let r = c.run("shop", Document::new().with("insert", "lines").with("documents", docs));
    assert!(ok(&r), "{r:?}");
    let mut h2 = H2::connect(node.flight_addrs()[0]);
    // A million rows in batches of two: the stream is far from its end when the cancellation comes.
    let query =
        Command::StatementQuery { query: "SELECT a._id FROM lines a CROSS JOIN lines b".into() };
    let answered = info(&mut h2, &query, SHOP);
    assert_eq!(answered.status, 0, "{answered:?}");
    let flight = FlightInfo::decode(&answered.messages[0]).unwrap();
    let streaming = h2.send("DoGet", &[flight.endpoints[0].ticket.encode()], SHOP);
    common::until("the stream's cursor to open", || (open_cursors(&mut c) == 1).then_some(()));
    let cancel = Action {
        kind: ACTION_CANCEL.into(),
        body: CancelFlightInfoRequest { info: flight }.encode(),
    };
    let cancelling = h2.send("DoAction", &[cancel.encode()], SHOP);
    let mut got = h2.answers(&[streaming, cancelling]).into_iter();
    let (stream, cancelled) = (got.next().unwrap(), got.next().unwrap());
    assert_eq!(cancelled.status, 0, "{cancelled:?}");
    let body = Action::decode_result(&cancelled.messages[0]).unwrap();
    assert_eq!(decode_cancel_result(&body), Ok(CANCEL_STATUS_CANCELLED));
    assert_eq!(stream.status, Code::Cancelled as i32, "{:?}", stream.status);
    assert!(stream.messages.len() < 500_000, "the stream stopped before its end");
    common::until("the cursor of the cancelled stream to go", || {
        (open_cursors(&mut c) == 0).then_some(())
    });
    // Nothing of the flight runs now: the cancellation still answers CANCELLED.
    let again = h2.call("DoAction", &[cancel.encode()], SHOP);
    assert_eq!(again.status, 0, "{again:?}");
    let body = Action::decode_result(&again.messages[0]).unwrap();
    assert_eq!(decode_cancel_result(&body), Ok(CANCEL_STATUS_CANCELLED));
    node.stop();
}

#[test]
fn a_query_gives_its_schema_and_then_its_rows_as_a_stream() {
    let node = node();
    let mut h2 = H2::connect(node.flight_addrs()[0]);
    let query = Command::StatementQuery {
        query: "SELECT country, count(*) AS n FROM orders GROUP BY country ORDER BY country".into(),
    };
    let answered = info(&mut h2, &query, SHOP);
    let (schema, got) = fetch(&mut h2, &answered, SHOP);
    assert_eq!(schema.field(0).data_type(), &DataType::Utf8);
    assert_eq!(schema.field(1).data_type(), &DataType::Int64);
    let rows: usize = got.iter().map(RecordBatch::num_rows).sum();
    assert_eq!(rows, 2);
    let countries = got[0].column(0).as_any().downcast_ref::<StringArray>().unwrap();
    let counts = got[0].column(1).as_any().downcast_ref::<Int64Array>().unwrap();
    assert_eq!((countries.value(0), counts.value(0)), ("ES", 3));
    // `GetSchema` gives the same schema without running the query.
    let schema_only = h2.call("GetSchema", &[FlightDescriptor::of_command(&query).encode()], SHOP);
    assert_eq!(schema_only.status, 0, "{schema_only:?}");
    // Without the database a name without one is not found.
    let lost = info(&mut h2, &query, &[]);
    assert_eq!(lost.status, Code::NotFound as i32, "{lost:?}");
    node.stop();
}

#[test]
fn the_catalogue_commands_list_what_the_user_can_list() {
    let node = node();
    let mut h2 = H2::connect(node.flight_addrs()[0]);
    let (_, catalogs) = info_and_fetch(&mut h2, &Command::GetCatalogs, &[]);
    let names = catalogs[0].column(0).as_any().downcast_ref::<StringArray>().unwrap();
    assert_eq!(names.value(0), "teseladb");
    let schemas = Command::GetDbSchemas { catalog: None, pattern: Some("sh%".into()) };
    let (_, schemas) = info_and_fetch(&mut h2, &schemas, &[]);
    assert_eq!(schemas[0].num_rows(), 1);
    let tables = Command::GetTables {
        catalog: None,
        schema_pattern: Some("shop".into()),
        table_pattern: Some("ord%".into()),
        table_types: Vec::new(),
        include_schema: true,
    };
    let (_, tables) = info_and_fetch(&mut h2, &tables, &[]);
    assert_eq!(tables[0].num_rows(), 1);
    let (_, types) = info_and_fetch(&mut h2, &Command::GetTableTypes, &[]);
    assert_eq!(types[0].num_rows(), 2);
    let (_, sql_info) = info_and_fetch(&mut h2, &Command::GetSqlInfo { info: vec![0, 3] }, &[]);
    assert_eq!(sql_info[0].num_rows(), 2);
    node.stop();
}

#[test]
fn a_prepared_statement_runs_until_it_is_closed() {
    let node = node();
    let mut h2 = H2::connect(node.flight_addrs()[0]);
    let create = Action {
        kind: ACTION_CREATE_PREPARED.into(),
        body: Command::CreatePreparedStatementRequest { query: "SELECT _id FROM orders".into() }
            .to_any(),
    };
    let created = h2.call("DoAction", &[create.encode()], SHOP);
    assert_eq!(created.status, 0, "{created:?}");
    let body = Action::decode_result(&created.messages[0]).unwrap();
    let Ok(Command::CreatePreparedStatementResult { handle, .. }) = Command::from_any(&body) else {
        panic!("not a prepared statement");
    };
    let run = Command::PreparedStatementQuery { handle: handle.clone() };
    let (_, got) = info_and_fetch(&mut h2, &run, SHOP);
    assert_eq!(got.iter().map(RecordBatch::num_rows).sum::<usize>(), 5);
    let close = Action {
        kind: ACTION_CLOSE_PREPARED.into(),
        body: Command::ClosePreparedStatementRequest { handle }.to_any(),
    };
    assert_eq!(h2.call("DoAction", &[close.encode()], SHOP).status, 0);
    assert_eq!(info(&mut h2, &run, SHOP).status, Code::NotFound as i32);
    node.stop();
}

/// The contract's `DoAction` takes `CancelFlightInfo` (FR-076): with the `FlightInfo` of a query it answers one
/// `Result` whose status is `CANCELLED`, and the connection serves its next call; an action the node does not take
/// (a client's `CloseSession` on disconnect) is `UNIMPLEMENTED`.
#[test]
fn cancel_flight_info_answers_cancelled_and_other_actions_are_not_served() {
    use teseladb_sqlwire::flight::messages::{
        CANCEL_STATUS_CANCELLED, CancelFlightInfoRequest, decode_cancel_result,
    };
    use teseladb_sqlwire::flight::service::ACTION_CANCEL;
    let node = node();
    let mut h2 = H2::connect(node.flight_addrs()[0]);
    let query = Command::StatementQuery { query: "SELECT _id FROM orders".into() };
    let planned = info(&mut h2, &query, SHOP);
    assert_eq!(planned.status, 0, "{planned:?}");
    let flight = FlightInfo::decode(&planned.messages[0]).unwrap();
    let cancel = Action {
        kind: ACTION_CANCEL.into(),
        body: CancelFlightInfoRequest { info: flight }.encode(),
    };
    let cancelled = h2.call("DoAction", &[cancel.encode()], SHOP);
    assert_eq!(cancelled.status, 0, "{cancelled:?}");
    let body = Action::decode_result(&cancelled.messages[0]).unwrap();
    assert_eq!(decode_cancel_result(&body), Ok(CANCEL_STATUS_CANCELLED));
    let close_session = Action { kind: "CloseSession".into(), body: Vec::new() };
    let refused = h2.call("DoAction", &[close_session.encode()], SHOP);
    assert_eq!(refused.status, Code::Unimplemented as i32, "{refused:?}");
    let (_, got) = info_and_fetch(&mut h2, &query, SHOP);
    assert_eq!(got.iter().map(RecordBatch::num_rows).sum::<usize>(), 5);
    node.stop();
}

/// The contract's `DoPut` takes the parameters of a prepared statement (FR-076): the statement announces its `$1`,
/// is described with it NULL, and runs with the value `DoPut` bound, of the type it came with.
#[test]
fn a_prepared_statement_runs_with_the_parameters_do_put_binds() {
    use teseladb_columns::ipc::{batch_messages, schema_message, schema_of_message};
    use teseladb_columns::schema::{Field, Schema};
    use teseladb_sqlwire::flight::messages::decode_put_result;
    let node = node();
    let mut h2 = H2::connect(node.flight_addrs()[0]);
    let create = Action {
        kind: ACTION_CREATE_PREPARED.into(),
        body: Command::CreatePreparedStatementRequest {
            query: "SELECT _id FROM orders WHERE _id >= $1 ORDER BY _id".into(),
        }
        .to_any(),
    };
    let created = h2.call("DoAction", &[create.encode()], SHOP);
    assert_eq!(created.status, 0, "{created:?}");
    let body = Action::decode_result(&created.messages[0]).unwrap();
    let Ok(Command::CreatePreparedStatementResult { handle, dataset_schema, parameter_schema }) =
        Command::from_any(&body)
    else {
        panic!("not a prepared statement");
    };
    assert_eq!(schema_of_message(&dataset_schema).unwrap().field(0).name(), "_id");
    let announced = schema_of_message(&parameter_schema).unwrap();
    assert_eq!(announced.fields().len(), 1);
    // The plan infers `$1` from `_id`, a column of Int64 (FR-020: int32 and int64 are Int64): a driver binds it as
    // that type, not as text.
    assert_eq!(announced.field(0).data_type(), &DataType::Int64, "{announced:?}");
    let values = RecordBatch::try_new(
        std::rc::Rc::new(Schema::new(vec![Field::new("from", DataType::Int64, true)])),
        vec![std::rc::Rc::new(Int64Array::from(vec![3]))],
    )
    .unwrap();
    let schema = schema_message(&values.schema()).unwrap();
    let mut data = vec![FlightData {
        descriptor: Some(FlightDescriptor::of_command(&Command::PreparedStatementQuery {
            handle: handle.clone(),
        })),
        data_header: schema.metadata,
        app_metadata: Vec::new(),
        data_body: schema.body,
    }];
    data.extend(batch_messages(&values).unwrap().into_iter().map(|m| FlightData {
        descriptor: None,
        data_header: m.metadata,
        app_metadata: Vec::new(),
        data_body: m.body,
    }));
    let messages: Vec<Vec<u8>> = data.iter().map(FlightData::encode).collect();
    let put = h2.call("DoPut", &messages, SHOP);
    assert_eq!(put.status, 0, "{put:?}");
    assert_eq!(decode_put_result(&put.messages[0]), Ok(Some(handle.clone())));
    let run = Command::PreparedStatementQuery { handle };
    let (_, got) = info_and_fetch(&mut h2, &run, SHOP);
    assert_eq!(got.iter().map(RecordBatch::num_rows).sum::<usize>(), 2);
    node.stop();
}

/// A node that asks every call for a credential, with the user `root` (password `root-pw-31`) and the port of Flight
/// SQL in clear (as `--insecure` serves it; with TLS the port is TLS only).
fn secured_node() -> Node {
    let thread = format!("{:?}", std::thread::current().id())
        .replace(|c: char| !c.is_ascii_alphanumeric(), "");
    let dir = std::env::temp_dir()
        .join(format!("teseladb-flight-handshake-{}-{thread}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join(teseladb_server::pki::ROOT_CREDENTIALS),
        "user=root\npassword=root-pw-31\n",
    )
    .unwrap();
    let mut random = |b: &mut [u8]| {
        b.fill(7);
        Ok(())
    };
    let root = teseladb_server::pki::root_user(&dir, &mut random).unwrap();
    let flight = FlightPortConfig {
        addrs: vec![SocketAddr::from(([127, 0, 0, 1], 0))],
        tls: None,
        settings: Settings::default(),
    };
    let base = config(Vec::new());
    let client = base
        .client
        .clone()
        .map(|c| teseladb_server::client_listener::ClientConfig { auth: true, ..c });
    let cfg = NodeConfig { flight: Some(flight), client, root_user: root, ..base };
    let node = Node::start(cfg, DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(READY));
    // A secured node answers `serverStatus` to a signed-in client only: its own handle says when the SQL gates open.
    assert!(node.wait_sql_ready(READY), "the SQL gates of the node never opened");
    node
}

fn basic(user: &str, password: &str) -> String {
    format!("Basic {}", teseladb_x509::pem::base64_encode(format!("{user}:{password}").as_bytes()))
}

/// The drivers of the BI tools sign in with a user and a password by `Handshake` (Basic) and then carry the bearer
/// token it answers: the password is checked against the user's SCRAM credentials, a wrong one is refused as on the
/// other ports, and the token signs in the calls of its own connection only.
#[test]
fn handshake_with_a_user_and_password_answers_a_token_of_the_connection() {
    use teseladb_sqlwire::flight::messages::Handshake;
    let node = secured_node();
    let mut h2 = H2::connect(node.flight_addrs()[0]);
    let hello = Handshake { protocol_version: 0, payload: Vec::new() }.encode();
    let hellos = std::slice::from_ref(&hello);
    let wrong = h2.call("Handshake", hellos, &[("authorization", &basic("root", "nope"))]);
    assert_eq!(wrong.status, Code::Unauthenticated as i32, "{wrong:?}");
    let none = h2.call("Handshake", hellos, &[]);
    assert_eq!(none.status, Code::Unauthenticated as i32, "{none:?}");
    let shaken = h2.call("Handshake", hellos, &[("authorization", &basic("root", "root-pw-31"))]);
    assert_eq!(shaken.status, 0, "{shaken:?}");
    let bearer = shaken.header("authorization").expect("a token in the metadata").to_owned();
    let token = bearer.strip_prefix("Bearer ").expect("a bearer token");
    let payload = Handshake::decode(&shaken.messages[0]).unwrap().payload;
    assert_eq!(payload, token.as_bytes(), "the token also as the payload");
    // Without the token a call is refused; with it, it signs in.
    let refused = info(&mut h2, &Command::GetCatalogs, &[]);
    assert_eq!(refused.status, Code::Unauthenticated as i32, "{refused:?}");
    let signed = [("authorization", bearer.as_str())];
    let (_, catalogs) = info_and_fetch(&mut h2, &Command::GetCatalogs, &signed);
    assert_eq!(catalogs[0].num_rows(), 1);
    // Another connection cannot use it.
    let mut other = H2::connect(node.flight_addrs()[0]);
    let stolen = info(&mut other, &Command::GetCatalogs, &signed);
    assert_eq!(stolen.status, Code::Unauthenticated as i32, "{stolen:?}");
    node.stop();
}

/// Lane D2, 013 FR-038: once the client's address is past its failed attempts, a call with the token its
/// connection's `Handshake` gave still signs in (the limit only holds credentials checked now), and a call whose
/// credential would be checked gets the answer of a credential that does not verify, which never names the limit.
#[test]
fn a_throttled_address_keeps_its_token_and_hears_nothing_of_the_limit() {
    use teseladb_sqlwire::flight::messages::Handshake;
    let node = secured_node();
    let mut h2 = H2::connect(node.flight_addrs()[0]);
    let hello = Handshake { protocol_version: 0, payload: Vec::new() }.encode();
    let hellos = std::slice::from_ref(&hello);
    let shaken = h2.call("Handshake", hellos, &[("authorization", &basic("root", "root-pw-31"))]);
    assert_eq!(shaken.status, 0, "{shaken:?}");
    let bearer = shaken.header("authorization").expect("a token in the metadata").to_owned();
    // The address fails its limit: wrong passwords of a user that does not exist count for the address alone.
    let limit = teseladb_auth::throttle::MAX_FAILURES_PER_ADDRESS;
    for _ in 0..limit {
        let wrong = h2.call("Handshake", hellos, &[("authorization", &basic("nobody", "guess"))]);
        assert_eq!(wrong.status, Code::Unauthenticated as i32, "{wrong:?}");
    }
    // A wrong API key now: refused as any credential that does not verify, nothing of the limit.
    let guessed = info(&mut h2, &Command::GetCatalogs, &[("authorization", "Bearer tdb_guess")]);
    assert_eq!(guessed.status, Code::Unauthenticated as i32, "{guessed:?}");
    let text = guessed.message.to_ascii_lowercase();
    assert!(!text.contains("attempt") && !text.contains("try again"), "{text}");
    // So is a right password at `Handshake`: the limit refuses it as a wrong one.
    let held = h2.call("Handshake", hellos, &[("authorization", &basic("root", "root-pw-31"))]);
    assert_eq!(held.status, Code::Unauthenticated as i32, "{held:?}");
    assert_eq!(held.message, "Authentication failed.");
    // The token of the connection still signs its calls in.
    let signed = [("authorization", bearer.as_str())];
    let (_, catalogs) = info_and_fetch(&mut h2, &Command::GetCatalogs, &signed);
    assert_eq!(catalogs[0].num_rows(), 1);
    node.stop();
}

#[test]
fn writes_errors_and_the_handshake_get_their_states() {
    let node = node();
    let mut h2 = H2::connect(node.flight_addrs()[0]);
    let write = Command::StatementUpdate { query: "DELETE FROM orders".into() };
    assert_eq!(info(&mut h2, &write, SHOP).status, Code::Unimplemented as i32);
    let put_write = FlightData {
        descriptor: Some(FlightDescriptor::of_command(&write)),
        ..FlightData::default()
    };
    assert_eq!(h2.call("DoPut", &[put_write.encode()], SHOP).status, Code::Unimplemented as i32);
    let syntax = Command::StatementQuery { query: "SELEC 1".into() };
    assert_eq!(info(&mut h2, &syntax, SHOP).status, Code::InvalidArgument as i32);
    // A `Handshake` without a user and a password is refused.
    let handshake = h2.call("Handshake", &[Vec::new()], &[]);
    assert_eq!(handshake.status, Code::Unauthenticated as i32, "{handshake:?}");
    // With `sqlEnabled` off the statements are not served.
    let mut c = Client::new(&node);
    let off = Document::new().with("setParameter", 1).with("sqlEnabled", false);
    assert!(ok(&c.run("admin", off)));
    let query = Command::StatementQuery { query: "SELECT 1".into() };
    assert_eq!(info(&mut h2, &query, SHOP).status, Code::Unimplemented as i32);
    node.stop();
}

#[test]
fn a_node_without_the_port_does_not_open_it() {
    let cfg = config(Vec::new());
    assert!(cfg.flight.is_none());
    let node = Node::start(cfg, DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(READY));
    assert!(node.flight_addrs().is_empty());
    node.stop();
}
