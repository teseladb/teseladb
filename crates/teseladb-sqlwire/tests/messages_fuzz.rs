//! Damaged bytes give a message or an error, never a panic nor a read past what was given (025 FR-092).

use teseladb_sqltest::rand::StdRng;
use teseladb_sqlwire::messages::{
    Backend, Frontend, Initial, MAX_MESSAGE, UNAUTHENTICATED_MAX_MESSAGE, read_backend,
    read_frontend, read_initial,
};

const CASES: usize = if cfg!(miri) { 200 } else { 50_000 };

fn samples() -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let frontend = [
        Frontend::Query("SELECT a FROM t WHERE b = 'x'".into()),
        Frontend::Parse { name: "s".into(), query: "SELECT $1".into(), param_types: vec![20] },
        Frontend::Bind {
            portal: String::new(),
            statement: "s".into(),
            param_formats: vec![1],
            params: vec![Some(vec![0, 0, 0, 0, 0, 0, 0, 7]), None],
            result_formats: vec![0, 1],
        },
        Frontend::Execute { portal: String::new(), max_rows: 0 },
        Frontend::Password(b"SCRAM-SHA-256\0\0\0\0\x05n,,n=".to_vec()),
    ];
    for message in frontend {
        let mut bytes = Vec::new();
        message.write(&mut bytes);
        out.push(bytes);
    }
    let mut bytes = Vec::new();
    Backend::DataRow(vec![Some(b"abc".to_vec()), None]).write(&mut bytes);
    out.push(bytes);
    let mut bytes = Vec::new();
    Initial::Startup { params: vec![("user".into(), "u".into())] }.write(&mut bytes);
    out.push(bytes);
    out
}

fn read_all(bytes: &[u8]) {
    for limit in [UNAUTHENTICATED_MAX_MESSAGE, MAX_MESSAGE] {
        if let Ok(Some((_, used))) = read_frontend(bytes, limit) {
            assert!(used <= bytes.len());
        }
    }
    if let Ok(Some((_, used))) = read_backend(bytes) {
        assert!(used <= bytes.len());
    }
    if let Ok(Some((_, used))) = read_initial(bytes) {
        assert!(used <= bytes.len());
    }
}

#[test]
fn damaged_messages_give_a_message_or_an_error() {
    let mut rng = StdRng::seed_from_u64(0x5157_4c57);
    let samples = samples();
    for case in 0..CASES {
        let mut bytes = samples[case % samples.len()].clone();
        let flips = rng.random_range(1..=4usize);
        for _ in 0..flips {
            let at = rng.random_range(0..bytes.len());
            bytes[at] = rng.random::<u8>();
        }
        if rng.random_bool(0.2) {
            let keep = rng.random_range(0..=bytes.len());
            bytes.truncate(keep);
        }
        read_all(&bytes);
    }
}

#[test]
fn random_bytes_give_a_message_or_an_error() {
    let mut rng = StdRng::seed_from_u64(0x5157_4c58);
    for _ in 0..CASES {
        let len = rng.random_range(0..64usize);
        let mut bytes = vec![0u8; len];
        rng.fill_bytes(&mut bytes);
        read_all(&bytes);
    }
}
