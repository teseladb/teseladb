//! Damaged bytes give a message or an error, never a panic nor a read past what was given (025 FR-092): the first
//! message of a connection, the client's messages under both limits and the node's, each written by the node and
//! then damaged, and bytes drawn at random.
//!
//! By default a fixed number of inputs from fixed seeds; `TESELADB_FUZZ_SECS=<n>` runs `n` seconds with seeds that
//! change every batch (`scripts/fuzz-sql-24h.sh`), and `TESELADB_FUZZ_SEED` replays one seed.

use std::time::Instant;

use teseladb_sqltest::fuzz::{self, Budget};
use teseladb_sqltest::rand::StdRng;
use teseladb_sqlwire::messages::{
    Backend, FieldDescription, Frontend, Initial, MAX_MESSAGE, Target, TxStatus,
    UNAUTHENTICATED_MAX_MESSAGE, read_backend, read_frontend, read_initial,
};

const CASES: u64 = if cfg!(miri) { 200 } else { 50_000 };

fn budget() -> Budget {
    Budget::parse(
        std::env::var("TESELADB_FUZZ_SECS").ok().as_deref(),
        std::env::var("TESELADB_FUZZ_SEED").ok().as_deref(),
    )
}

/// Every kind of message the tests of the protocol write, as the node writes them: the seed corpus.
fn samples() -> Vec<Vec<u8>> {
    let frontend = [
        Frontend::Query("SELECT a FROM t WHERE b = 'x'".into()),
        Frontend::Query("BEGIN; SELECT 1; COMMIT".into()),
        Frontend::Parse { name: "s".into(), query: "SELECT $1".into(), param_types: vec![20] },
        Frontend::Bind {
            portal: String::new(),
            statement: "s".into(),
            param_formats: vec![1],
            params: vec![Some(vec![0, 0, 0, 0, 0, 0, 0, 7]), None],
            result_formats: vec![0, 1],
        },
        Frontend::Describe { target: Target::Statement, name: "s".into() },
        Frontend::Describe { target: Target::Portal, name: String::new() },
        Frontend::Execute { portal: String::new(), max_rows: 0 },
        Frontend::Close { target: Target::Portal, name: "p".into() },
        Frontend::Sync,
        Frontend::Flush,
        Frontend::Terminate,
        Frontend::Password(b"SCRAM-SHA-256\0\0\0\0\x05n,,n=".to_vec()),
        Frontend::Password(b"c=biws,r=clientnonceservernonce,p=AAAA".to_vec()),
        Frontend::CopyData(vec![1, 2, 3]),
        Frontend::CopyDone,
        Frontend::CopyFail("stopped".into()),
        Frontend::FunctionCall(vec![0, 0, 0, 1]),
    ];
    let backend = [
        Backend::DataRow(vec![Some(b"abc".to_vec()), None]),
        Backend::ReadyForQuery(TxStatus::Idle),
        Backend::AuthenticationSasl(vec!["SCRAM-SHA-256-PLUS".into(), "SCRAM-SHA-256".into()]),
        Backend::AuthenticationSaslContinue(b"r=clientnonceservernonce,s=c2FsdA==,i=4096".to_vec()),
        Backend::AuthenticationSaslFinal(b"v=AAAA".to_vec()),
        Backend::AuthenticationOk,
        Backend::ParameterStatus { name: "TimeZone".into(), value: "UTC".into() },
        Backend::BackendKeyData { process_id: 7, secret_key: -7 },
        Backend::ErrorResponse(vec![(b'S', "ERROR".into()), (b'C', "42601".into())]),
        Backend::RowDescription(vec![FieldDescription {
            name: "n".into(),
            table_oid: 0,
            column: 0,
            type_oid: 20,
            type_size: 8,
            type_modifier: -1,
            format: 1,
        }]),
        Backend::ParameterDescription(vec![20, 25]),
        Backend::CommandComplete("SELECT 3".into()),
        Backend::NoticeResponse(vec![(b'S', "NOTICE".into())]),
        Backend::EmptyQueryResponse,
        Backend::PortalSuspended,
    ];
    let initial = [
        Initial::Startup {
            params: vec![
                ("user".into(), "u".into()),
                ("database".into(), "shop".into()),
                ("options".into(), "-c auth_source=admin -c search_path=public".into()),
                ("client_encoding".into(), "UTF8".into()),
            ],
        },
        Initial::SslRequest,
        Initial::GssEncRequest,
        Initial::Cancel { process_id: 1, secret_key: 2 },
    ];
    let mut out = Vec::new();
    for m in frontend {
        let mut bytes = Vec::new();
        m.write(&mut bytes);
        out.push(bytes);
    }
    for m in backend {
        let mut bytes = Vec::new();
        m.write(&mut bytes);
        out.push(bytes);
    }
    for m in initial {
        let mut bytes = Vec::new();
        m.write(&mut bytes);
        out.push(bytes);
    }
    out
}

/// Reads `bytes` with every reader, message after message, and checks that none says it used more than it had.
fn read_all(bytes: &[u8]) {
    for limit in [UNAUTHENTICATED_MAX_MESSAGE, MAX_MESSAGE] {
        let mut rest = bytes;
        while let Ok(Some((_, used))) = read_frontend(rest, limit) {
            assert!(used > 0 && used <= rest.len(), "used {used} of {}", rest.len());
            rest = &rest[used..];
        }
    }
    let mut rest = bytes;
    while let Ok(Some((_, used))) = read_backend(rest) {
        assert!(used > 0 && used <= rest.len(), "used {used} of {}", rest.len());
        rest = &rest[used..];
    }
    if let Ok(Some((_, used))) = read_initial(bytes) {
        assert!(used <= bytes.len());
    }
}

#[test]
fn damaged_messages_give_a_message_or_an_error() {
    let samples = samples();
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x5157_4c57,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let mut bytes = fuzz::pick(rng, &samples).clone();
            if rng.random_bool(0.3) {
                // Two messages in one read, as a client sends them.
                bytes.extend_from_slice(fuzz::pick(rng, &samples));
            }
            let other = fuzz::pick(rng, &samples);
            read_all(&fuzz::damage(rng, &bytes, 4, other));
        },
    );
}

#[test]
fn random_bytes_give_a_message_or_an_error() {
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x5157_4c58,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let mut bytes = fuzz::random_bytes(rng, 64);
            if !bytes.is_empty() && rng.random_bool(0.5) {
                // A known kind of message, so that the body is read.
                bytes[0] = *fuzz::pick(rng, b"QPBDECSHXpdcfFRZTKNAt1");
            }
            read_all(&bytes);
        },
    );
}
