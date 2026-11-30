//! Arbitrary bytes give a fragment specification or an error, never a fault (025 FR-092): random bytes, and valid
//! specifications with bytes changed, cut or added, from fixed seeds.

use teseladb_sqlexec::fragment::{
    AggregateSpec, ExprSpec, FragmentSpec, Literal, OutKind, OutSpec, PartialSpec, ScanSpec,
};
use teseladb_sqltest::rand::StdRng;

/// A valid specification with every part, whose bytes the second test changes.
fn valid() -> Vec<u8> {
    let column = |name: &str| ExprSpec::Column(name.to_owned());
    let call = |name: &str, args| ExprSpec::Call { name: name.to_owned(), args };
    FragmentSpec {
        statement: teseladb_sqlexec::fragment::StatementSpec::default(),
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
    }
    .encode()
    .expect("encodes")
}

const CASES: usize = 20_000;

#[test]
fn random_bytes_give_a_specification_or_an_error() {
    let mut rng = StdRng::seed_from_u64(0x5a5a);
    for _ in 0..CASES {
        let len = rng.random_range(0..256usize);
        let mut bytes = vec![0u8; len];
        rng.fill_bytes(&mut bytes);
        if len >= 4 && rng.random_bool(0.5) {
            bytes[..4].copy_from_slice(&(len as u32).to_le_bytes());
        }
        let _ = FragmentSpec::decode(&bytes);
    }
}

#[test]
fn changed_specifications_give_a_specification_or_an_error() {
    let mut rng = StdRng::seed_from_u64(0xa5a5);
    let valid = valid();
    for _ in 0..CASES {
        let mut bytes = valid.clone();
        match rng.random_range(0..3u32) {
            0 => {
                for _ in 0..rng.random_range(1..8usize) {
                    let at = rng.random_range(0..bytes.len());
                    bytes[at] = rng.random();
                }
            }
            1 => bytes.truncate(rng.random_range(0..bytes.len())),
            _ => {
                let at = rng.random_range(0..bytes.len());
                bytes.insert(at, rng.random());
            }
        }
        let _ = FragmentSpec::decode(&bytes);
    }
}
