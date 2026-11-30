//! Flight SQL in the cases a well-behaved client never sends (025 FR-076, FR-092): each damaged field of the
//! encoding with its own error, fields the node does not know skipped, tickets and actions that do not match, and
//! errors of the engine before and during a stream.

use std::rc::Rc;

use teseladb_columns::array::{Int64Array, RecordBatch};
use teseladb_columns::schema::{DataType, Field, Schema, SchemaRef};
use teseladb_http::grpc::{Code, Status};
use teseladb_sqlwire::flight::messages::{
    Action, Command, DESCRIPTOR_CMD, FlightData, FlightDescriptor, FlightEndpoint, FlightInfo,
    Handshake, TYPE_PREFIX, Ticket,
};
use teseladb_sqlwire::flight::proto::{DecodeError, Reader, Value, Writer, packed_varints};
use teseladb_sqlwire::flight::service::{
    ACTION_CLOSE_PREPARED, ACTION_CREATE_PREPARED, Answer, Batches, FlightEngine, FlightService,
    InfoValue, TableEntry,
};

/// A command of Flight SQL the node does not serve.
const UNKNOWN_COMMAND: &str = "CommandStatementSubstraitPlan";

fn schema() -> SchemaRef {
    Rc::new(Schema::new(vec![Field::new("n", DataType::Int64, true)]))
}

fn batch() -> RecordBatch {
    RecordBatch::try_new(schema(), vec![Rc::new(Int64Array::from(vec![1, 2]))]).expect("a batch")
}

/// An engine whose statements fail as their text says: `BAD` when described or planned to run, `NORUN` when run,
/// `HALF` after their first batch.
struct Engine;

impl FlightEngine for Engine {
    fn describe(&mut self, sql: &str) -> Result<SchemaRef, Status> {
        if sql == "BAD" {
            Err(Status::new(Code::InvalidArgument, "syntax error"))
        } else {
            Ok(schema())
        }
    }

    fn parameters(&self, _sql: &str) -> Result<usize, Status> {
        Ok(0)
    }

    fn run(
        &mut self,
        sql: &str,
        _parameters: &[teseladb_sqlwire::types::Value],
    ) -> Result<(SchemaRef, Batches), Status> {
        let batches: Batches = match sql {
            // `DoGet` plans the statement as it runs it: a syntax error comes from there.
            "BAD" => return Err(Status::new(Code::InvalidArgument, "syntax error")),
            "NORUN" => return Err(Status::new(Code::Aborted, "cancelled")),
            "HALF" => Box::new(
                vec![Ok(batch()), Err(Status::new(Code::Internal, "a row failed"))].into_iter(),
            ),
            _ => Box::new(std::iter::once(Ok(batch()))),
        };
        Ok((schema(), batches))
    }

    fn catalog(&self) -> String {
        "teseladb".into()
    }

    fn schemas(&mut self) -> Vec<String> {
        vec!["shop".into()]
    }

    fn tables(
        &mut self,
        schema_wanted: &dyn Fn(&str) -> bool,
        table_wanted: &dyn Fn(&TableEntry) -> bool,
        columns: bool,
    ) -> Vec<TableEntry> {
        let mut entry = TableEntry {
            schema: "shop".into(),
            name: "t".into(),
            kind: "TABLE".into(),
            columns: Rc::new(Schema::empty()),
        };
        if !schema_wanted("shop") || !table_wanted(&entry) {
            return Vec::new();
        }
        if columns {
            entry.columns = schema();
        }
        vec![entry]
    }

    fn info(&self) -> Vec<(u32, InfoValue)> {
        vec![
            (0, InfoValue::Text("TeselaDB".into())),
            (7, InfoValue::Int(-3)),
            (8, InfoValue::Int(9)),
        ]
    }
}

fn call(
    service: &mut FlightService,
    method: &str,
    messages: &[Vec<u8>],
) -> Result<Vec<Result<Vec<u8>, Status>>, Status> {
    Ok(match service.call(method, messages, &mut Engine)? {
        Answer::Messages(m) | Answer::Cancel { reply: m, .. } => m.into_iter().map(Ok).collect(),
        Answer::Stream(mut s) => std::iter::from_fn(|| s.next_message()).collect(),
    })
}

fn code(result: Result<Vec<Result<Vec<u8>, Status>>, Status>) -> Code {
    match result {
        Err(status) => status.code,
        Ok(_) => panic!("the call is refused"),
    }
}

fn ticket_of(command: &Command) -> Vec<u8> {
    Ticket { ticket: command.to_any() }.encode()
}

/// A key of the encoding: field and wire type.
fn key(field: u64, wire: u64) -> u8 {
    u8::try_from((field << 3) | wire).unwrap()
}

#[test]
fn each_damaged_field_of_the_encoding_gives_its_error() {
    let next = |bytes: &[u8]| Reader::new(bytes).next_field().map(|_| ());
    assert_eq!(next(&[0x80; 11]), Err(DecodeError("a varint that does not end")));
    assert_eq!(next(&[0x80]), Err(DecodeError("a varint that does not end")));
    assert_eq!(next(&[key(0, 0), 1]), Err(DecodeError("field number zero")));
    assert_eq!(next(&[key(1, 3)]), Err(DecodeError("a wire type of groups or unknown")));
    assert_eq!(next(&[key(1, 2), 5, 1]), Err(DecodeError("a field longer than its message")));
    assert_eq!(next(&[key(1, 1), 1, 2]), Err(DecodeError("a field longer than its message")));
    // A key whose field number does not fit 32 bits.
    assert_eq!(next(&[0x80, 0x80, 0x80, 0x80, 0x80, 0x01]), Err(DecodeError("a field number")));
    assert_eq!(DecodeError("x").to_string(), "invalid message: x");
}

#[test]
fn fixed_fields_are_read_and_values_of_another_wire_type_are_refused() {
    let mut bytes = vec![key(1, 1)];
    bytes.extend_from_slice(&7u64.to_le_bytes());
    bytes.push(key(2, 5));
    bytes.extend_from_slice(&9u32.to_le_bytes());
    let mut r = Reader::new(&bytes);
    assert_eq!(r.next_field(), Ok(Some((1, Value::Fixed(7)))));
    assert_eq!(r.next_field(), Ok(Some((2, Value::Fixed(9)))));
    assert_eq!(r.next_field(), Ok(None));
    let wrong = DecodeError("a field of another wire type");
    assert_eq!(Value::Fixed(1).uint(), Err(wrong.clone()));
    assert_eq!(Value::Varint(1).bytes(), Err(wrong));
    assert_eq!(Value::Bytes(&[0xff]).str(), Err(DecodeError("a string that is not UTF-8")));
    assert_eq!(Value::Varint(u64::MAX).int(), Ok(-1));
}

#[test]
fn signed_and_packed_numbers_are_written_and_read_back() {
    let mut w = Writer::default();
    w.int(1, -2).packed_uints(2, [0u64, 300].into_iter()).packed_uints(3, std::iter::empty());
    let mut r = Reader::new(&w.out);
    let (_, v) = r.next_field().unwrap().unwrap();
    assert_eq!(v.int(), Ok(-2));
    let (field, v) = r.next_field().unwrap().unwrap();
    assert_eq!((field, packed_varints(v.bytes().unwrap())), (2, Ok(vec![0, 300])));
    assert_eq!(r.next_field(), Ok(None), "an empty packed field is not written");
    assert_eq!(packed_varints(&[0x80]), Err(DecodeError("a varint that does not end")));
}

#[test]
fn fields_the_node_does_not_know_are_skipped_in_every_message() {
    let mut unknown = Writer::default();
    unknown.uint(99, 1);
    let unknown = unknown.out;
    let with = |known: Vec<u8>| [known, unknown.clone()].concat();
    let d = FlightDescriptor { kind: DESCRIPTOR_CMD, cmd: vec![1], path: vec![] };
    assert_eq!(FlightDescriptor::decode(&with(d.encode())), Ok(d.clone()));
    let t = Ticket { ticket: vec![2] };
    assert_eq!(Ticket::decode(&with(t.encode())), Ok(t.clone()));
    let mut location = Writer::default();
    location.uint(99, 1).str(1, "grpc://n");
    let mut endpoint = Writer::default();
    endpoint.message(1, &t.encode()).message(2, &location.out).uint(99, 1);
    let mut info = Writer::default();
    info.message(3, &endpoint.out);
    assert_eq!(
        FlightInfo::decode(&with(info.out)).map(|i| i.endpoints),
        Ok(vec![FlightEndpoint { ticket: t, locations: vec!["grpc://n".into()] }])
    );
    let data = FlightData {
        descriptor: Some(d),
        data_header: vec![],
        app_metadata: vec![3],
        data_body: vec![],
    };
    assert_eq!(FlightData::decode(&with(data.encode())), Ok(data));
    let action = Action { kind: "k".into(), body: vec![] };
    assert_eq!(Action::decode(&with(action.encode())), Ok(action));
    assert_eq!(Action::decode_result(&with(Action::result(b"r"))), Ok(b"r".to_vec()));
    let h = Handshake { protocol_version: 2, payload: vec![] };
    assert_eq!(Handshake::decode(&with(h.encode())), Ok(h));
    let mut any = Writer::default();
    any.str(1, &format!("{TYPE_PREFIX}CommandGetCatalogs")).uint(99, 1);
    assert_eq!(Command::from_any(&any.out), Ok(Command::GetCatalogs));
}

#[test]
fn the_identifiers_of_information_are_read_unpacked_and_refused_over_32_bits() {
    let any = |value: Vec<u8>| {
        let mut w = Writer::default();
        w.str(1, &format!("{TYPE_PREFIX}CommandGetSqlInfo")).bytes(2, &value);
        Command::from_any(&w.out)
    };
    let mut unpacked = Writer::default();
    unpacked.uint(1, 5).uint(1, 6);
    assert_eq!(any(unpacked.out), Ok(Command::GetSqlInfo { info: vec![5, 6] }));
    let mut big = Writer::default();
    big.uint(1, u64::from(u32::MAX) + 1);
    assert_eq!(any(big.out), Err(DecodeError("an info id")));
    let mut big_packed = Writer::default();
    big_packed.packed_uints(1, std::iter::once(u64::from(u32::MAX) + 1));
    assert_eq!(any(big_packed.out), Err(DecodeError("an info id")));
}

#[test]
fn the_commands_not_listed_elsewhere_read_as_they_are_written() {
    for command in [
        Command::PreparedStatementUpdate { handle: b"p9".to_vec() },
        Command::GetDbSchemas { catalog: None, pattern: None },
    ] {
        assert_eq!(Command::from_any(&command.to_any()), Ok(command.clone()), "{command:?}");
    }
    // A command the node does not know (`CommandGetXdbcTypeInfo` is served now).
    let other = Command::Other(UNKNOWN_COMMAND.into());
    assert!(other.encode().is_empty());
    assert_eq!(Command::from_any(&other.to_any()), Ok(other));
}

#[test]
fn a_method_of_one_message_given_none_or_two_is_refused() {
    let mut service = FlightService::default();
    let d = FlightDescriptor::of_command(&Command::GetCatalogs).encode();
    for method in ["GetFlightInfo", "GetSchema", "DoAction"] {
        assert_eq!(
            code(call(&mut service, method, &[d.clone(), d.clone()])),
            Code::InvalidArgument,
            "{method}"
        );
    }
    assert_eq!(code(call(&mut service, "GetSchema", &[vec![0x80]])), Code::InvalidArgument);
    assert_eq!(code(call(&mut service, "Handshake", &[vec![0x80]])), Code::InvalidArgument);
    assert_eq!(code(call(&mut service, "DoAction", &[vec![0x80]])), Code::InvalidArgument);
    assert_eq!(code(call(&mut service, "DoGet", &[vec![0x80]])), Code::InvalidArgument);
}

#[test]
fn a_flight_of_a_command_the_node_does_not_plan_is_refused() {
    let mut service = FlightService::default();
    let info = |c: &Command| vec![FlightDescriptor::of_command(c).encode()];
    let refused = [
        (Command::PreparedStatementUpdate { handle: b"p".to_vec() }, Code::Unimplemented),
        (Command::Other(UNKNOWN_COMMAND.into()), Code::Unimplemented),
        (Command::TicketStatementQuery { handle: b"x".to_vec() }, Code::Unimplemented),
        (Command::PreparedStatementQuery { handle: b"none".to_vec() }, Code::NotFound),
        (Command::StatementQuery { query: "BAD".into() }, Code::InvalidArgument),
    ];
    for (command, expected) in refused {
        assert_eq!(
            code(call(&mut service, "GetFlightInfo", &info(&command))),
            expected,
            "{command:?}"
        );
    }
    let not_a_command =
        FlightDescriptor { kind: DESCRIPTOR_CMD, cmd: vec![], path: vec![] }.encode();
    assert_eq!(code(call(&mut service, "GetFlightInfo", &[not_a_command])), Code::InvalidArgument);
    let catalogs =
        call(&mut service, "GetSchema", &info(&Command::GetTableTypes)).expect("a schema");
    assert_eq!(catalogs.len(), 1);
}

#[test]
fn a_ticket_that_is_not_a_query_or_names_a_write_is_refused() {
    let mut service = FlightService::default();
    let not_text = ticket_of(&Command::TicketStatementQuery { handle: vec![0xff] });
    assert_eq!(code(call(&mut service, "DoGet", &[not_text])), Code::InvalidArgument);
    let missing = ticket_of(&Command::PreparedStatementQuery { handle: b"none".to_vec() });
    assert_eq!(code(call(&mut service, "DoGet", &[missing])), Code::NotFound);
    for write in [
        Command::StatementUpdate { query: "DELETE FROM t".into() },
        Command::PreparedStatementUpdate { handle: b"p".to_vec() },
        Command::Other(UNKNOWN_COMMAND.into()),
    ] {
        assert_eq!(
            code(call(&mut service, "DoGet", &[ticket_of(&write)])),
            Code::Unimplemented,
            "{write:?}"
        );
    }
    let bad = ticket_of(&Command::TicketStatementQuery { handle: b"BAD".to_vec() });
    assert_eq!(code(call(&mut service, "DoGet", &[bad])), Code::InvalidArgument);
    let norun = ticket_of(&Command::TicketStatementQuery { handle: b"NORUN".to_vec() });
    assert_eq!(code(call(&mut service, "DoGet", &[norun])), Code::Aborted);
}

#[test]
fn an_error_of_a_row_ends_the_stream_with_its_status_after_the_rows_sent() {
    let mut service = FlightService::default();
    let half = ticket_of(&Command::TicketStatementQuery { handle: b"HALF".to_vec() });
    let messages = call(&mut service, "DoGet", &[half]).expect("the stream starts");
    let last = messages.last().expect("messages");
    assert_eq!(last.as_ref().err().map(|s| s.code), Some(Code::Internal));
    assert!(
        messages[..messages.len() - 1].iter().all(Result::is_ok),
        "the schema and the first batch were sent"
    );
    assert!(messages.len() >= 3);
}

#[test]
fn a_ticket_of_the_catalog_streams_its_one_batch() {
    let mut service = FlightService::default();
    for command in [
        Command::GetCatalogs,
        Command::GetDbSchemas { catalog: Some("another".into()), pattern: None },
        Command::GetSqlInfo { info: vec![] },
    ] {
        let messages = call(&mut service, "DoGet", &[ticket_of(&command)]).expect("a stream");
        assert_eq!(messages.len(), 2, "{command:?}: the schema and one batch");
        assert!(messages.iter().all(Result::is_ok));
    }
}

#[test]
fn an_action_whose_body_does_not_match_its_kind_or_whose_statement_fails_is_refused() {
    let mut service = FlightService::default();
    let action = |kind: &str, body: Command| {
        vec![Action { kind: kind.into(), body: body.to_any() }.encode()]
    };
    let mismatched =
        action(ACTION_CREATE_PREPARED, Command::ClosePreparedStatementRequest { handle: vec![] });
    assert_eq!(code(call(&mut service, "DoAction", &mismatched)), Code::InvalidArgument);
    // An action the node does not take is not served, whatever its body.
    let unknown = action("Nonsense", Command::GetCatalogs);
    assert_eq!(code(call(&mut service, "DoAction", &unknown)), Code::Unimplemented);
    let failing = action(
        ACTION_CREATE_PREPARED,
        Command::CreatePreparedStatementRequest { query: "BAD".into() },
    );
    assert_eq!(code(call(&mut service, "DoAction", &failing)), Code::InvalidArgument);
    let not_a_command = vec![Action { kind: ACTION_CLOSE_PREPARED.into(), body: vec![] }.encode()];
    assert_eq!(code(call(&mut service, "DoAction", &not_a_command)), Code::InvalidArgument);
    let close_unknown = action(
        ACTION_CLOSE_PREPARED,
        Command::ClosePreparedStatementRequest { handle: b"none".to_vec() },
    );
    assert_eq!(
        call(&mut service, "DoAction", &close_unknown).expect("closing nothing is done").len(),
        0
    );
}

#[test]
fn a_prepared_statement_streams_and_fails_by_its_text() {
    let mut service = FlightService::default();
    let create = vec![
        Action {
            kind: ACTION_CREATE_PREPARED.into(),
            body: Command::CreatePreparedStatementRequest { query: "NORUN".into() }.to_any(),
        }
        .encode(),
    ];
    let result =
        call(&mut service, "DoAction", &create).expect("created").remove(0).expect("a result");
    let Ok(Command::CreatePreparedStatementResult { handle, .. }) =
        Command::from_any(&Action::decode_result(&result).expect("Result"))
    else {
        panic!("not a prepared statement");
    };
    let run = ticket_of(&Command::PreparedStatementQuery { handle });
    assert_eq!(code(call(&mut service, "DoGet", &[run])), Code::Aborted);
}
