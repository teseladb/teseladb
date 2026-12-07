//! The dynamic filters of `SqlFilter` frames (025 FR-052, FR-092, `exchange-frames.md`) against random and damaged
//! bytes: bounds and IN lists of every literal (null, booleans, integers, doubles and NaN, texts, bytes and typed
//! values), sent by the coordinator or by a partition to it (`part`). Whatever the bytes, the decoder gives a filter
//! or an error and never panics, holds at most a bound proportional to them, and a filter it gives writes again to
//! bytes that read back the same; applied to a batch it keeps some of its rows or fails, and a filter of integer
//! bounds keeps exactly the rows between them.
//!
//! By default a fixed number of inputs from fixed seeds; `TESELADB_FUZZ_SECS=<n>` runs `n` seconds with seeds that
//! change every batch (`scripts/fuzz-sql-24h.sh`), and `TESELADB_FUZZ_SEED` replays one seed.
#![cfg(target_os = "linux")]

use std::rc::Rc;
use std::time::Instant;

use teseladb_columns::array::{ArrayRef, Float64Array, Int64Array, RecordBatch, StringArray};
use teseladb_columns::datatypes::{DataType, Field, Schema, SchemaRef};
use teseladb_server::sql_filters::DynamicFilter;
use teseladb_sqlexec::fragment::Literal;
use teseladb_sqlexec::join::MOST_IN_VALUES;
use teseladb_sqltest::fuzz::{self, Budget, assert_bounded};
use teseladb_sqltest::rand::StdRng;

// The server installs the engine's global allocator, so this crate cannot count allocations with
// `peak_allocator!`: the bound is on what the decoded filter holds.
const CASES: u64 = if cfg!(miri) { 50 } else { 10_000 };
/// A literal of the node's BSON takes 2 bytes at least (its type and an empty name) and a `Literal` of some 48 bytes
/// once read, with its payload.
const PER_BYTE: usize = 64;
const SLACK: usize = 4 << 10;
const COLUMNS: [&str; 4] = ["k", "s", "d", "missing"];

fn budget() -> Budget {
    Budget::parse(
        std::env::var("TESELADB_FUZZ_SECS").ok().as_deref(),
        std::env::var("TESELADB_FUZZ_SEED").ok().as_deref(),
    )
}

fn schema() -> SchemaRef {
    Rc::new(Schema::new(vec![
        Field::new("k", DataType::Int64, true),
        Field::new("s", DataType::Utf8, true),
        Field::new("d", DataType::Float64, true),
    ]))
}

/// Rows with every key from -10 to 10 and a null.
fn rows() -> RecordBatch {
    let keys: Vec<Option<i64>> = (-10..=10).map(Some).chain([None]).collect();
    let k: ArrayRef = Rc::new(Int64Array::from(keys.clone()));
    let s: ArrayRef = Rc::new(StringArray::from(
        keys.iter().map(|k| k.map(|k| format!("v{k}"))).collect::<Vec<_>>(),
    ));
    let d: ArrayRef = Rc::new(Float64Array::from(
        keys.iter()
            .map(|k| k.map(|k| if k == 0 { f64::NAN } else { k as f64 / 2.0 }))
            .collect::<Vec<_>>(),
    ));
    RecordBatch::try_new(schema(), vec![k, s, d]).expect("a batch")
}

fn literal(rng: &mut StdRng) -> Literal {
    match rng.random_range(0..9u8) {
        0 => Literal::Null,
        1 => Literal::Boolean(rng.random_bool(0.5)),
        2 | 3 => {
            let any: i64 = rng.random();
            Literal::Int64(*fuzz::pick(rng, &[i64::MIN, -3, 0, 4, i64::MAX, any]))
        }
        4 => Literal::Float64(*fuzz::pick(rng, &[f64::NAN, -0.0, 1.5, f64::INFINITY, -2.5])),
        5 => Literal::Utf8(fuzz::pick(rng, &["", "v3", "ñ", "v-7"]).to_string()),
        6 => Literal::Binary(fuzz::random_bytes(rng, 8)),
        _ => Literal::Typed {
            data_type: fuzz::pick(
                rng,
                &["Int32", "Date32", "Utf8", "Decimal128(10, 2)", "nonsense", "List(Int64)"],
            )
            .to_string(),
            row: fuzz::random_bytes(rng, 24),
        },
    }
}

fn filter(rng: &mut StdRng) -> DynamicFilter {
    let values = rng.random_bool(0.5).then(|| {
        let count = *fuzz::pick(rng, &[0, 1, 3, MOST_IN_VALUES]);
        (0..count).map(|_| literal(rng)).collect()
    });
    DynamicFilter {
        column: fuzz::pick(rng, &COLUMNS).to_string(),
        low: rng.random_bool(0.6).then(|| literal(rng)),
        high: rng.random_bool(0.6).then(|| literal(rng)),
        values,
    }
}

/// The bytes a literal holds: itself and its payload.
fn literal_bytes(literal: &Literal) -> usize {
    std::mem::size_of::<Literal>()
        + match literal {
            Literal::Utf8(text) => text.len(),
            Literal::Binary(bytes) => bytes.len(),
            Literal::Typed { data_type, row } => data_type.len() + row.len(),
            _ => 0,
        }
}

/// The bytes a filter holds besides its column's name.
fn held(filter: &DynamicFilter) -> usize {
    let bounds =
        [&filter.low, &filter.high].into_iter().flatten().map(literal_bytes).sum::<usize>();
    let values = filter.values.iter().flatten().map(literal_bytes).sum::<usize>();
    bounds + values
}

/// Decodes `bytes` for `column` within the bound; a filter that decodes reads back the same and applies or fails.
fn decode(column: &str, bytes: &[u8]) {
    let decoded = DynamicFilter::decode(column, bytes);
    let _ = DynamicFilter::part_of(bytes);
    let Ok(filter) = decoded else {
        return;
    };
    assert_bounded(held(&filter), bytes.len(), PER_BYTE, SLACK, "a dynamic filter");
    assert!(filter.values.as_ref().is_none_or(|v| v.len() <= MOST_IN_VALUES));
    let again = filter.encode().expect("a filter the node read writes again");
    let back = DynamicFilter::decode(column, &again).expect("a filter the node wrote");
    if !format!("{filter:?}").contains("NaN") {
        assert_eq!(back, filter);
    }
    let batch = rows();
    if let Ok(kept) = filter.apply(&batch) {
        assert!(kept.num_rows() <= batch.num_rows());
        assert_eq!(kept.schema(), batch.schema());
    }
    let _ = filter.prefilter(&schema());
    let _ = filter.union(&filter);
    let _ = filter.supersedes(&back);
}

#[test]
fn filters_of_any_literal_read_back_and_apply_or_fail() {
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x4649_4c31,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let filter = filter(rng);
            let bytes = filter.encode().expect("encodes");
            decode(&filter.column, &bytes);
            let part = rng.random();
            let from = filter.encode_from(part).expect("encodes");
            assert_eq!(DynamicFilter::part_of(&from), Some(part));
            assert_eq!(DynamicFilter::part_of(&bytes), None);
            decode(&filter.column, &from);
        },
    );
}

#[test]
fn integer_bounds_keep_exactly_the_rows_between_them() {
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x4649_4c32,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let (lo, hi) = (rng.random_range(-12..12i64), rng.random_range(-12..12i64));
            let filter = DynamicFilter {
                column: "k".into(),
                low: Some(Literal::Int64(lo)),
                high: Some(Literal::Int64(hi)),
                values: None,
            };
            let back =
                DynamicFilter::decode("k", &filter.encode().expect("encodes")).expect("reads");
            let kept = back.apply(&rows()).expect("applies");
            let keys = kept.column(0).as_any().downcast_ref::<Int64Array>().expect("keys").clone();
            let got: Vec<i64> = keys.iter().flatten().collect();
            let want: Vec<i64> = (-10..=10).filter(|k| (lo..=hi).contains(k)).collect();
            assert_eq!(got, want, "{lo}..={hi}");
        },
    );
}

#[test]
fn damaged_and_random_filters_give_a_filter_or_an_error() {
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x4649_4c33,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let column = *fuzz::pick(rng, &COLUMNS);
            let bytes = if rng.random_bool(0.2) {
                let mut bytes = fuzz::random_bytes(rng, 128);
                let len = bytes.len();
                if len >= 4 {
                    bytes[..4].copy_from_slice(&(len as u32).to_le_bytes());
                }
                bytes
            } else {
                let (a, b) = (filter(rng), filter(rng));
                let a = a.encode_from(7).expect("encodes");
                let b = b.encode().expect("encodes");
                fuzz::damage(rng, &a, 6, &b)
            };
            decode(column, &bytes);
        },
    );
}
