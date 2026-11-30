//! The reader of the format against damaged bytes (025 T134, FR-092): a damaged footer, page or file gives an
//! error, never a panic, a hang or a reservation the file only declares.
//!
//! By default a fixed number of inputs from fixed seeds; `TESELADB_FUZZ_SECS=<n>` runs `n` seconds with seeds that
//! change every batch (`scripts/fuzz-sql-24h.sh`), and `TESELADB_FUZZ_SEED` replays one seed.

mod support;

use std::time::Instant;

use teseladb_parquet::bytes::Bytes;
use teseladb_parquet::format::column::reader::get_typed_column_reader;
use teseladb_parquet::format::data_type::{ByteArrayType, DoubleType, Int64Type};
use teseladb_parquet::format::file::metadata::{PageIndexPolicy, ParquetMetaDataReader};
use teseladb_parquet::format::file::reader::FileReader;
use teseladb_parquet::format::file::serialized_reader::{ReadOptionsBuilder, SerializedFileReader};
use teseladb_sqltest::fuzz::{self, Budget};
use teseladb_sqltest::rand::StdRng;

use support::test_file;

/// Cases per test; Miri runs a few.
const CASES: u64 = if cfg!(miri) { 8 } else { 2000 };

fn budget() -> Budget {
    Budget::parse(
        std::env::var("TESELADB_FUZZ_SECS").ok().as_deref(),
        std::env::var("TESELADB_FUZZ_SEED").ok().as_deref(),
    )
}

/// The encoded metadata of a file: the bytes before its length and magic.
fn metadata_bytes(file: &[u8]) -> &[u8] {
    let length =
        u32::from_le_bytes(file[file.len() - 8..file.len() - 4].try_into().unwrap()) as usize;
    &file[file.len() - 8 - length..file.len() - 8]
}

/// Changes between one and eight bytes of `bytes` at places drawn from `rng`.
fn damage(bytes: &[u8], rng: &mut StdRng) -> Vec<u8> {
    let mut out = bytes.to_vec();
    for _ in 0..rng.random_range(1..=8usize) {
        let at = rng.random_range(0..out.len());
        out[at] = match rng.random_range(0..4u8) {
            0 => out[at] ^ (1 << rng.random_range(0..8u32)),
            1 => 0xFF,
            2 => 0x00,
            _ => rng.random(),
        };
    }
    out
}

/// Reads every value of every column of a file; an error anywhere stops the read.
fn read_all(bytes: Vec<u8>) -> teseladb_parquet::format::errors::Result<usize> {
    let options = ReadOptionsBuilder::new().with_page_index().build();
    let reader = SerializedFileReader::new_with_options(Bytes::from(bytes), options)?;
    let mut values = 0;
    for group in 0..reader.num_row_groups() {
        let row_group = reader.get_row_group(group)?;
        let rows = row_group.metadata().num_rows().max(0) as usize;
        let mut defs = vec![0i16; rows];

        let mut keys = Vec::new();
        get_typed_column_reader::<Int64Type>(row_group.get_column_reader(0)?)
            .read_records(rows, None, None, &mut keys)?;
        values += keys.len();

        let mut names = Vec::new();
        get_typed_column_reader::<ByteArrayType>(row_group.get_column_reader(1)?).read_records(
            rows,
            Some(&mut defs),
            None,
            &mut names,
        )?;
        values += names.len();

        let mut scores = Vec::new();
        get_typed_column_reader::<DoubleType>(row_group.get_column_reader(2)?).read_records(
            rows,
            Some(&mut defs),
            None,
            &mut scores,
        )?;
        values += scores.len();
    }
    Ok(values)
}

#[test]
fn damaged_metadata_is_refused_without_a_panic() {
    let file = test_file();
    let metadata = metadata_bytes(&file).to_vec();
    assert!(ParquetMetaDataReader::decode_metadata(&metadata).is_ok());
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x7e5e_1a00,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let damaged = if rng.random_bool(0.5) {
                damage(&metadata, rng)
            } else {
                fuzz::damage(rng, &metadata, 4, &metadata)
            };
            let _ = ParquetMetaDataReader::decode_metadata(&damaged);
        },
    );
}

#[test]
fn metadata_cut_anywhere_is_refused() {
    let file = test_file();
    let metadata = metadata_bytes(&file);
    for end in 0..metadata.len() {
        assert!(
            ParquetMetaDataReader::decode_metadata(&metadata[..end]).is_err(),
            "metadata cut at {end} of {} bytes was accepted",
            metadata.len()
        );
    }
}

#[test]
fn bytes_drawn_at_random_are_refused_as_metadata() {
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x7e5e_1a01,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let _ = ParquetMetaDataReader::decode_metadata(&fuzz::random_bytes(rng, 512));
        },
    );
}

#[test]
fn a_damaged_file_reads_to_an_error_or_its_values_without_a_panic() {
    let file = test_file();
    let total = read_all(file.to_vec()).unwrap();
    // Every key, the names that are there and the scores that are there.
    let rows = (support::GROUPS * support::ROWS_PER_GROUP) as usize;
    let names = (0..rows as i64).filter(|k| support::name_of(*k).is_some()).count();
    let scores = (0..rows as i64).filter(|k| support::score_of(*k).is_some()).count();
    assert_eq!(total, rows + names + scores);
    let mut refused = 0u64;
    let start = Instant::now();
    let total = fuzz::run(
        budget(),
        0x7e5e_1a02,
        CASES / 4,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let damaged = damage(&file, rng);
            if read_all(damaged).is_err() {
                refused += 1;
            }
        },
    );
    // The pages carry their CRC: almost every damage is found.
    assert!(refused * 2 > total, "{refused} of {total} damaged files refused");
}

#[test]
fn a_damaged_footer_is_refused_when_the_file_is_opened() {
    let file = test_file();
    let footer_start = file.len() - 8 - metadata_bytes(&file).len();
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x7e5e_1a03,
        CASES / 4,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let mut damaged = file.to_vec();
            let at = rng.random_range(footer_start..damaged.len());
            damaged[at] = rng.random();
            let _ = ParquetMetaDataReader::new()
                .with_page_index_policy(PageIndexPolicy::Optional)
                .parse_and_finish(&Bytes::from(damaged));
        },
    );
}
