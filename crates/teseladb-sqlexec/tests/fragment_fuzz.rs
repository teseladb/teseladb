//! Arbitrary bytes give a fragment specification or an error, never a fault (025 FR-092): random bytes, and valid
//! specifications with bytes changed, cut or added. A specification that decodes encodes again and decodes to the
//! same specification.
//!
//! By default a fixed number of inputs from fixed seeds; `TESELADB_FUZZ_SECS=<n>` runs `n` seconds with seeds that
//! change every batch (`scripts/fuzz-sql-24h.sh`), and `TESELADB_FUZZ_SEED` replays one seed.

use std::time::Instant;

use teseladb_sqlexec::fragment::{
    AggregateSpec, ExprSpec, FragmentSpec, Literal, OrderSpec, OutKind, OutSpec, PartialSpec,
    ScanSpec, StatementSpec,
};
use teseladb_sqltest::fuzz::{self, Budget};
use teseladb_sqltest::rand::StdRng;

const CASES: u64 = if cfg!(miri) { 200 } else { 20_000 };

fn budget() -> Budget {
    Budget::parse(
        std::env::var("TESELADB_FUZZ_SECS").ok().as_deref(),
        std::env::var("TESELADB_FUZZ_SEED").ok().as_deref(),
    )
}

fn column(name: &str) -> ExprSpec {
    ExprSpec::Column(name.to_owned())
}

fn call(name: &str, args: Vec<ExprSpec>) -> ExprSpec {
    ExprSpec::Call { name: name.to_owned(), args }
}

/// A partial aggregation by hash, with every part.
fn aggregate() -> FragmentSpec {
    FragmentSpec {
        statement: StatementSpec::default(),
        scan: ScanSpec {
            collection: "shop.orders".to_owned(),
            schema_version: 3,
            start: vec![1],
            end: vec![2],
            columns: vec!["user".to_owned(), "total".to_owned()],
            types: Vec::new(),
            limit: Some(5),
        },
        filter: Some(call(">", vec![column("total"), ExprSpec::Literal(Literal::Int64(1))])),
        project: vec![("u".to_owned(), column("user"))],
        partial: Some(PartialSpec::Aggregate {
            group_by: vec![("user".to_owned(), column("user"))],
            aggregates: vec![AggregateSpec {
                function: "sum".to_owned(),
                args: vec![column("total")],
                name: "t".to_owned(),
                distinct: false,
                ignore_nulls: false,
                order: Vec::new(),
                filter: None,
            }],
            top: None,
        }),
        archive: false,
        out: OutSpec {
            kind: OutKind::Hash,
            keys: vec![column("user")],
            destinations: vec![(0, 0), (1, 1)],
        },
        batch_rows: 8192,
        client_batch_rows: Some(8192),
        statistics: false,
        vector: None,
    }
}

/// The first rows by an order, gathered, with literals of every kind and a statement of its own.
fn top_k() -> FragmentSpec {
    let literals = vec![
        ExprSpec::Literal(Literal::Null),
        ExprSpec::Literal(Literal::Boolean(true)),
        ExprSpec::Literal(Literal::Float64(-0.5)),
        ExprSpec::Literal(Literal::Utf8("ä".to_owned())),
        ExprSpec::Literal(Literal::Binary(vec![0, 255])),
        ExprSpec::Literal(Literal::Typed { data_type: "Date32".to_owned(), row: vec![1, 0, 0, 0] }),
    ];
    FragmentSpec {
        statement: StatementSpec {
            now_micros: 1_700_000_000_000_000,
            seed: 42,
            zone: Some("Europe/Madrid".to_owned()),
            replica: Some(false),
            analyze: false,
        },
        client_batch_rows: None,
        statistics: false,
        vector: None,
        scan: ScanSpec {
            collection: "a.b".to_owned(),
            schema_version: 0,
            start: Vec::new(),
            end: Vec::new(),
            columns: vec!["x".to_owned()],
            types: Vec::new(),
            limit: None,
        },
        filter: Some(call("in", [vec![column("x")], literals].concat())),
        project: Vec::new(),
        partial: Some(PartialSpec::TopK {
            order: vec![OrderSpec { expr: column("x"), descending: true, nulls_first: false }],
            limit: 10,
        }),
        archive: true,
        out: OutSpec { kind: OutKind::Gather, keys: Vec::new(), destinations: vec![(3, 0)] },
        batch_rows: 1,
    }
}

/// Decodes `bytes`; what decodes encodes again to bytes that decode to the same specification.
fn decode(bytes: &[u8]) {
    if let Ok(spec) = FragmentSpec::decode(bytes)
        && let Ok(again) = spec.encode()
    {
        let back = FragmentSpec::decode(&again).expect("a specification the node wrote");
        // NaN is the one value not equal to itself.
        if format!("{spec:?}").contains("NaN") {
            return;
        }
        assert_eq!(back, spec);
    }
}

#[test]
fn random_bytes_give_a_specification_or_an_error() {
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x5a5a,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let mut bytes = fuzz::random_bytes(rng, 256);
            let len = bytes.len();
            if len >= 4 && rng.random_bool(0.5) {
                bytes[..4].copy_from_slice(&(len as u32).to_le_bytes());
            }
            decode(&bytes);
        },
    );
}

#[test]
fn changed_specifications_give_a_specification_or_an_error() {
    let valid = [aggregate().encode().expect("encodes"), top_k().encode().expect("encodes")];
    for bytes in &valid {
        decode(bytes);
    }
    let start = Instant::now();
    fuzz::run(
        budget(),
        0xa5a5,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let bytes = fuzz::pick(rng, &valid);
            let other = fuzz::pick(rng, &valid);
            decode(&fuzz::damage(rng, bytes, 8, other));
        },
    );
}
