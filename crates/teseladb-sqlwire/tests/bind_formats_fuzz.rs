//! The list of result formats of the BI protocol's `Bind` (025 FR-069, FR-092, `contracts/bi-wire.md`): read from any
//! bytes, and bound against statements of one to four columns, described at `Parse` or known only when they run.
//! A `Bind` read back is the one written, and damaged ones are read or refused within a bound of their bytes; a list
//! of none, one or one per column of the codes 0 and 1 binds and sends each column in the format it names, and any
//! other list is refused, with a protocol violation for its count and an invalid parameter for its codes, before a
//! row is sent.
//!
//! By default a fixed number of inputs from fixed seeds; `TESELADB_FUZZ_SECS=<n>` runs `n` seconds with seeds that
//! change every batch (`scripts/fuzz-sql-24h.sh`), and `TESELADB_FUZZ_SEED` replays one seed.

mod support;

use std::time::Instant;

use support::{FakeEngine, Harness, USER, int_column, sqlstate_of};
use teseladb_sqltest::fuzz::{self, Budget, assert_bounded};
use teseladb_sqltest::rand::StdRng;
use teseladb_sqlwire::errors::sqlstate;
use teseladb_sqlwire::messages::{Backend, Frontend, MAX_MESSAGE, TxStatus, read_frontend};
use teseladb_sqlwire::types::Value;

teseladb_sqltest::peak_allocator!();

const CASES: u64 = if cfg!(miri) { 50 } else { 5_000 };
const SQL: &str = "SELECT c FROM w";

fn budget() -> Budget {
    Budget::parse(
        std::env::var("TESELADB_FUZZ_SECS").ok().as_deref(),
        std::env::var("TESELADB_FUZZ_SEED").ok().as_deref(),
    )
}

fn formats(rng: &mut StdRng, most: usize) -> Vec<i16> {
    let len = rng.random_range(0..=most);
    (0..len)
        .map(|_| {
            if rng.random_bool(0.9) {
                rng.random_range(0..2i16)
            } else {
                *fuzz::pick(rng, &[2, -1, i16::MIN, i16::MAX])
            }
        })
        .collect()
}

fn bind(result_formats: Vec<i16>) -> Frontend {
    Frontend::Bind {
        portal: String::new(),
        statement: String::new(),
        param_formats: vec![],
        params: vec![],
        result_formats,
    }
}

fn read(bytes: &[u8]) -> Option<(Frontend, usize)> {
    let (read, peak) = peak_bytes(|| read_frontend(bytes, MAX_MESSAGE));
    assert_bounded(peak, bytes.len(), 16, 4 << 10, "a Bind message");
    read.ok().flatten()
}

#[test]
fn binds_of_any_formats_read_back_and_damaged_ones_within_their_bytes() {
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x4249_4e31,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let most = *fuzz::pick(rng, &[4usize, 100, 2000]);
            let message = bind(formats(rng, most));
            let mut bytes = Vec::new();
            message.write(&mut bytes);
            let (back, used) = read(&bytes).expect("a Bind the node wrote");
            assert_eq!((back, used), (message, bytes.len()));
            let other = {
                let mut other = Vec::new();
                bind(formats(rng, 4)).write(&mut other);
                other
            };
            let damaged = fuzz::damage(rng, &bytes, 4, &other);
            if let Some((_, used)) = read(&damaged) {
                assert!(used <= damaged.len());
            }
        },
    );
}

/// The statement's `columns` columns, valued 1 to `columns`, described at `Parse` or not.
fn engine(columns: usize, described: bool) -> FakeEngine {
    let mut engine = FakeEngine::with_user(USER, "admin");
    let names = ["a", "b", "c", "d"];
    engine.results.insert(
        SQL.into(),
        (
            names[..columns].iter().map(|n| int_column(n)).collect(),
            vec![(1..=columns as i64).map(Value::Int64).collect()],
        ),
    );
    if !described {
        engine.undescribed.push(SQL.into());
    }
    engine
}

/// The bytes of value `v` in format `format`.
fn cell(v: i64, format: i16) -> Vec<u8> {
    if format == 1 { v.to_be_bytes().to_vec() } else { v.to_string().into_bytes() }
}

#[test]
fn a_list_of_formats_binds_when_the_protocol_allows_it_and_is_refused_otherwise() {
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x4249_4e32,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let columns = rng.random_range(1..=4usize);
            let described = rng.random_bool(0.5);
            let list = formats(rng, 5);
            let mut h = Harness::ready(engine(columns, described));
            let answer = h.send(&[
                Frontend::Parse { name: String::new(), query: SQL.into(), param_types: vec![] },
                bind(list.clone()),
                Frontend::Execute { portal: String::new(), max_rows: 0 },
                Frontend::Sync,
            ]);
            assert_eq!(answer.last(), Some(&Backend::ReadyForQuery(TxStatus::Idle)), "{answer:?}");
            let count_ok = list.len() <= 1 || list.len() == columns;
            let codes_ok = list.iter().all(|f| matches!(f, 0 | 1));
            let error = answer.iter().find_map(sqlstate_of);
            let rows: Vec<&Vec<Option<Vec<u8>>>> = answer
                .iter()
                .filter_map(|m| match m {
                    Backend::DataRow(cells) => Some(cells),
                    _ => None,
                })
                .collect();
            if count_ok && codes_ok {
                assert_eq!(error, None, "{list:?} over {columns}: {answer:?}");
                let format_of = |i: usize| match list.as_slice() {
                    [] => 0,
                    [one] => *one,
                    many => many[i],
                };
                let want: Vec<Option<Vec<u8>>> =
                    (0..columns).map(|i| Some(cell(i as i64 + 1, format_of(i)))).collect();
                assert_eq!(rows, vec![&want], "{list:?} over {columns}");
                return;
            }
            assert!(rows.is_empty(), "{list:?} over {columns}: a row was sent");
            // Described, the count is checked first; undescribed, the codes are checked at Bind and the count when
            // the portal runs.
            let want = if !count_ok && (described || codes_ok) {
                sqlstate::PROTOCOL_VIOLATION
            } else {
                sqlstate::INVALID_PARAMETER_VALUE
            };
            assert_eq!(
                error,
                Some(want),
                "{list:?} over {columns}, described {described}: {answer:?}"
            );
        },
    );
}
