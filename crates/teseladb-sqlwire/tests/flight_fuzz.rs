//! Damaged bytes given to the Flight SQL decoder and service give a message or an error, never a panic
//! (025 FR-092).
//!
//! By default a fixed number of inputs from fixed seeds; `TESELADB_FUZZ_SECS=<n>` runs `n` seconds with seeds that
//! change every batch (`scripts/fuzz-sql-24h.sh`), and `TESELADB_FUZZ_SEED` replays one seed.

use std::rc::Rc;
use std::time::Instant;

use teseladb_columns::array::RecordBatch;
use teseladb_columns::schema::{DataType, Field, Schema, SchemaRef};
use teseladb_http::grpc::Status;
use teseladb_sqltest::fuzz::{self, Budget};
use teseladb_sqltest::rand::StdRng;
use teseladb_sqlwire::flight::messages::{
    Action, Command, FlightData, FlightDescriptor, FlightInfo, Handshake, Ticket,
};
use teseladb_sqlwire::flight::service::{
    Answer, Batches, FlightEngine, FlightService, InfoValue, TableEntry,
};

const CASES: u64 = if cfg!(miri) { 200 } else { 30_000 };

struct Engine;

fn schema() -> SchemaRef {
    Rc::new(Schema::new(vec![Field::new("n", DataType::Int64, true)]))
}

impl FlightEngine for Engine {
    fn describe(&mut self, _sql: &str) -> Result<SchemaRef, Status> {
        Ok(schema())
    }

    fn parameters(&self, sql: &str) -> Result<usize, Status> {
        Ok(sql.matches('$').count())
    }

    fn run(
        &mut self,
        _sql: &str,
        _parameters: &[teseladb_sqlwire::types::Value],
    ) -> Result<(SchemaRef, Batches), Status> {
        Ok((schema(), Box::new(std::iter::once(Ok(RecordBatch::new_empty(schema()))))))
    }

    fn catalog(&self) -> String {
        "c".into()
    }

    fn schemas(&mut self) -> Vec<String> {
        vec!["s".into()]
    }

    fn tables(
        &mut self,
        _schema: &dyn Fn(&str) -> bool,
        _table: &dyn Fn(&TableEntry) -> bool,
        _columns: bool,
    ) -> Vec<TableEntry> {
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
        FlightData {
            descriptor: Some(FlightDescriptor::of_command(&query)),
            data_header: vec![0x10, 0, 0, 0, 0x0c, 0, 0x0e, 0],
            app_metadata: b"meta".to_vec(),
            data_body: vec![1, 0, 0, 0, 0, 0, 0, 0],
        }
        .encode(),
        // The parameters of the statement every service of the test prepares first ([`prepared`]).
        FlightData {
            descriptor: Some(FlightDescriptor::of_command(&Command::PreparedStatementQuery {
                handle: b"p1".to_vec(),
            })),
            data_header: teseladb_columns::ipc::schema_message(&schema()).expect("schema").metadata,
            app_metadata: Vec::new(),
            data_body: Vec::new(),
        }
        .encode(),
    ]
}

/// A service with the statement `p1`, which takes one parameter, so that `DoPut` reaches its parameters.
fn prepared() -> FlightService {
    let mut service = FlightService::default();
    let create = Action {
        kind: "CreatePreparedStatement".into(),
        body: Command::CreatePreparedStatementRequest { query: "SELECT $1".into() }.to_any(),
    };
    service.call("DoAction", &[create.encode()], &mut Engine).expect("prepared");
    service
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
    for method in
        ["GetFlightInfo", "PollFlightInfo", "GetSchema", "DoGet", "DoAction", "DoPut", "Handshake"]
    {
        if let Ok(answer) = service.call(method, &[bytes.to_vec()], &mut Engine) {
            drain(answer);
        }
    }
}

fn budget() -> Budget {
    Budget::parse(
        std::env::var("TESELADB_FUZZ_SECS").ok().as_deref(),
        std::env::var("TESELADB_FUZZ_SEED").ok().as_deref(),
    )
}

#[test]
fn damaged_messages_give_an_answer_or_a_status() {
    let samples = samples();
    let mut service = prepared();
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x464c_4954,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let bytes = fuzz::pick(rng, &samples);
            let other = fuzz::pick(rng, &samples);
            try_all(&fuzz::damage(rng, bytes, 4, other), &mut service);
            if rng.random_bool(0.01) {
                // A service that has seen damaged calls goes on as a new one would.
                service = prepared();
            }
        },
    );
}

#[test]
fn random_bytes_give_an_answer_or_a_status() {
    let mut service = prepared();
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x464c_4955,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            try_all(&fuzz::random_bytes(rng, 48), &mut service);
        },
    );
}
