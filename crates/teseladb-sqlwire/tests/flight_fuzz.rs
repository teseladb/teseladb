//! Damaged bytes given to the Flight SQL decoder and service give a message or an error, never a panic
//! (025 FR-092).

use std::rc::Rc;

use teseladb_columns::array::RecordBatch;
use teseladb_columns::schema::{DataType, Field, Schema, SchemaRef};
use teseladb_http::grpc::Status;
use teseladb_sqltest::rand::StdRng;
use teseladb_sqlwire::flight::messages::{
    Action, Command, FlightData, FlightDescriptor, FlightInfo, Handshake, Ticket,
};
use teseladb_sqlwire::flight::service::{
    Answer, Batches, FlightEngine, FlightService, InfoValue, TableEntry,
};

const CASES: usize = if cfg!(miri) { 200 } else { 30_000 };

struct Engine;

fn schema() -> SchemaRef {
    Rc::new(Schema::new(vec![Field::new("n", DataType::Int64, true)]))
}

impl FlightEngine for Engine {
    fn describe(&mut self, _sql: &str) -> Result<SchemaRef, Status> {
        Ok(schema())
    }

    fn run(&mut self, _sql: &str) -> Result<Batches, Status> {
        Ok(Box::new(std::iter::once(Ok(RecordBatch::new_empty(schema())))))
    }

    fn catalog(&self) -> String {
        "c".into()
    }

    fn schemas(&mut self) -> Vec<String> {
        vec!["s".into()]
    }

    fn tables(&mut self) -> Vec<TableEntry> {
        vec![TableEntry {
            schema: "s".into(),
            name: "t".into(),
            kind: "TABLE".into(),
            columns: schema(),
        }]
    }

    fn info(&self) -> Vec<(u32, InfoValue)> {
        vec![(0, InfoValue::Text("n".into()))]
    }
}

fn samples() -> Vec<Vec<u8>> {
    let query = Command::StatementQuery { query: "SELECT 1".into() };
    vec![
        FlightDescriptor::of_command(&query).encode(),
        Ticket { ticket: Command::TicketStatementQuery { handle: b"SELECT 1".to_vec() }.to_any() }
            .encode(),
        Action {
            kind: "CreatePreparedStatement".into(),
            body: Command::CreatePreparedStatementRequest { query: "SELECT".into() }.to_any(),
        }
        .encode(),
        FlightDescriptor::of_command(&Command::GetTables {
            catalog: None,
            schema_pattern: Some("%".into()),
            table_pattern: Some("t_".into()),
            table_types: vec!["TABLE".into()],
            include_schema: true,
        })
        .encode(),
        FlightDescriptor::of_command(&Command::GetSqlInfo { info: vec![0, 1] }).encode(),
        Handshake { protocol_version: 1, payload: vec![1, 2, 3] }.encode(),
    ]
}

fn drain(answer: Answer) {
    if let Answer::Stream(mut s) = answer {
        while let Some(m) = s.next_message() {
            if m.is_err() {
                break;
            }
        }
    }
}

fn try_all(bytes: &[u8], service: &mut FlightService) {
    let _ = FlightDescriptor::decode(bytes);
    let _ = FlightInfo::decode(bytes);
    let _ = FlightData::decode(bytes);
    let _ = Ticket::decode(bytes);
    let _ = Action::decode(bytes);
    let _ = Command::from_any(bytes);
    for method in ["GetFlightInfo", "GetSchema", "DoGet", "DoAction", "Handshake"] {
        if let Ok(answer) = service.call(method, &[bytes.to_vec()], &mut Engine) {
            drain(answer);
        }
    }
}

#[test]
fn damaged_messages_give_an_answer_or_a_status() {
    let mut rng = StdRng::seed_from_u64(0x464c_4954);
    let samples = samples();
    let mut service = FlightService::default();
    for case in 0..CASES {
        let mut bytes = samples[case % samples.len()].clone();
        for _ in 0..rng.random_range(1..=4usize) {
            let at = rng.random_range(0..bytes.len());
            bytes[at] = rng.random::<u8>();
        }
        if rng.random_bool(0.2) {
            let keep = rng.random_range(0..=bytes.len());
            bytes.truncate(keep);
        }
        try_all(&bytes, &mut service);
    }
}

#[test]
fn random_bytes_give_an_answer_or_a_status() {
    let mut rng = StdRng::seed_from_u64(0x464c_4955);
    let mut service = FlightService::default();
    for _ in 0..CASES {
        let mut bytes = vec![0u8; rng.random_range(0..48usize)];
        rng.fill_bytes(&mut bytes);
        try_all(&bytes, &mut service);
    }
}
