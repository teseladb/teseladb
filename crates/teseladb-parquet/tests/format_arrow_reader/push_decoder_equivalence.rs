// Licensed to the Apache Software Foundation (ASF) under one
// or more contributor license agreements.  See the NOTICE file
// distributed with this work for additional information
// regarding copyright ownership.  The ASF licenses this file
// to you under the Apache License, Version 2.0 (the
// "License"); you may not use this file except in compliance
// with the License.  You may obtain a copy of the License at
//
//   http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing,
// software distributed under the License is distributed on an
// "AS IS" BASIS, WITHOUT WARRANTIES OR CONDITIONS OF ANY
// KIND, either express or implied.  See the License for the
// specific language governing permissions and limitations
// under the License.

//! Differential tests for [`ParquetPushDecoder`].
//!
//! Each test describes a scan as a [`Scan`], and [`assert_same_rows`] checks
//! that the push decoder returns the same rows, in the same order, as
//! [`ParquetRecordBatchReader`] for the same scan. The `test_fuzz_*` tests
//! use [`proptest`] to combine the scan options at random and to shrink a
//! scan that fails.
//!
//! [`ParquetRecordBatchReader`]: teseladb_parquet::format::arrow::arrow_reader::ParquetRecordBatchReader

use std::ops::Range;
use std::rc::Rc;
use teseladb_columns::array::builder::{Int64Builder, ListBuilder};
use teseladb_columns::array::cast::AsArray;
use teseladb_columns::array::types::Int64Type;
use teseladb_columns::array::{
    Array, ArrayRef, BooleanArray, Int64Array, RecordBatch, RecordBatchReader, StringArray,
    StructArray,
};
use teseladb_columns::compute::select::concat::concat_batches;
use teseladb_columns::schema::{DataType, Field, SchemaRef};
use teseladb_parquet::bytes::Bytes;
use teseladb_parquet::format::DecodeResult;
use teseladb_parquet::format::arrow::arrow_reader::{
    ArrowPredicate, ArrowPredicateFn, ArrowReaderMetadata, ArrowReaderOptions,
    ParquetRecordBatchReaderBuilder, RowFilter, RowSelection, RowSelectionPolicy, RowSelector,
};
use teseladb_parquet::format::arrow::push_decoder::{
    ParquetPushDecoder, ParquetPushDecoderBuilder,
};
use teseladb_parquet::format::arrow::{ArrowWriter, ProjectionMask};
use teseladb_parquet::format::file::metadata::PageIndexPolicy;
use teseladb_parquet::format::file::properties::WriterProperties;
use teseladb_parquet::format::schema::types::SchemaDescriptor;
use teseladb_sqltest::rand::{SliceRandom, StdRng};

const ROWS_PER_ROW_GROUP: usize = 600;
const ROWS_PER_PAGE: usize = 25;
const NUM_ROWS: usize = 1800;

/// Three row groups of 600 rows, with a new data page each 25 rows or less,
/// columns:
///
/// * `a`: 0, 1, 2, ... (plain)
/// * `b`: `a % 10` (dictionary)
/// * `c`: a string (plain)
/// * `l`: a list of 0 to 3 `a` values, some lists null (plain)
/// * `s`: a struct of `a * 2` and `a % 7` (plain)
struct TestFile {
    data: Bytes,
    batch: RecordBatch,
}

fn make_test_file() -> TestFile {
    let a: Vec<i64> = (0..NUM_ROWS as i64).collect();
    let mut lists = ListBuilder::new(Int64Builder::new());
    for &v in &a {
        if v % 11 == 5 {
            lists.append_null();
        } else {
            for i in 0..(v % 4) {
                lists.values().append_value(v * 10 + i);
            }
            lists.append(true);
        }
    }
    let s = StructArray::from(vec![
        (
            Rc::new(Field::new("x", DataType::Int64, false)),
            Rc::new(Int64Array::from_iter_values(a.iter().map(|v| v * 2))) as ArrayRef,
        ),
        (
            Rc::new(Field::new("y", DataType::Int64, false)),
            Rc::new(Int64Array::from_iter_values(a.iter().map(|v| v % 7))) as ArrayRef,
        ),
    ]);
    let batch = RecordBatch::try_from_iter(vec![
        ("a", Rc::new(Int64Array::from(a.clone())) as ArrayRef),
        ("b", Rc::new(Int64Array::from_iter_values(a.iter().map(|v| v % 10))) as ArrayRef),
        (
            "c",
            Rc::new(StringArray::from_iter_values(a.iter().map(|v| format!("row-{v:08}-padding"))))
                as ArrayRef,
        ),
        ("l", Rc::new(lists.finish()) as ArrayRef),
        ("s", Rc::new(s) as ArrayRef),
    ])
    .unwrap();

    let props = WriterProperties::builder()
        .set_max_row_group_row_count(Some(ROWS_PER_ROW_GROUP))
        .set_data_page_row_count_limit(ROWS_PER_PAGE)
        .set_write_batch_size(ROWS_PER_PAGE)
        .set_dictionary_enabled(false)
        .set_column_dictionary_enabled("b".into(), true)
        .build();
    let mut buffer = vec![];
    let mut writer = ArrowWriter::try_new(&mut buffer, batch.schema(), Some(props)).unwrap();
    writer.write(&batch).unwrap();
    writer.close().unwrap();
    TestFile { data: Bytes::from(buffer), batch }
}

/// Row groups of [`make_heterogeneous_file`].
const HETEROGENEOUS_ROW_GROUP_ROWS: [usize; 3] = [700, 700, 400];

/// The rows of [`make_test_file`] in row groups of 700, 700 and 400 rows. A page
/// ends after 40 rows or at about 200 bytes (checked every 5 rows), so each
/// column has its own page boundaries.
fn make_heterogeneous_file(test_file: &TestFile) -> Bytes {
    let props = WriterProperties::builder()
        .set_max_row_group_row_count(Some(HETEROGENEOUS_ROW_GROUP_ROWS[0]))
        .set_data_page_row_count_limit(40)
        .set_data_page_size_limit(200)
        .set_write_batch_size(5)
        .set_dictionary_enabled(false)
        .set_column_dictionary_enabled("b".into(), true)
        .build();
    let mut buffer = vec![];
    let mut writer =
        ArrowWriter::try_new(&mut buffer, test_file.batch.schema(), Some(props)).unwrap();
    writer.write(&test_file.batch).unwrap();
    writer.close().unwrap();
    Bytes::from(buffer)
}

fn load_metadata(data: &Bytes, policy: PageIndexPolicy) -> ArrowReaderMetadata {
    let options = ArrowReaderOptions::new().with_page_index_policy(policy);
    ArrowReaderMetadata::load(data, options).unwrap()
}

/// The files of the tests and their metadata with and without the page index, built once per
/// test thread (the original kept them in process-wide statics, which the node's single-thread
/// values cannot be).
struct Files {
    test_file: TestFile,
    heterogeneous_file: Bytes,
    with_page_index: ArrowReaderMetadata,
    without_page_index: ArrowReaderMetadata,
    heterogeneous_with_page_index: ArrowReaderMetadata,
    heterogeneous_without_page_index: ArrowReaderMetadata,
}

thread_local! {
    static FILES: Rc<Files> = {
        let test_file = make_test_file();
        let heterogeneous_file = make_heterogeneous_file(&test_file);
        Rc::new(Files {
            with_page_index: load_metadata(&test_file.data, PageIndexPolicy::Required),
            without_page_index: load_metadata(&test_file.data, PageIndexPolicy::Skip),
            heterogeneous_with_page_index: load_metadata(
                &heterogeneous_file,
                PageIndexPolicy::Required,
            ),
            heterogeneous_without_page_index: load_metadata(
                &heterogeneous_file,
                PageIndexPolicy::Skip,
            ),
            test_file,
            heterogeneous_file,
        })
    };
}

fn files() -> Rc<Files> {
    FILES.with(Rc::clone)
}

fn metadata(page_index: bool) -> ArrowReaderMetadata {
    if page_index { files().with_page_index.clone() } else { files().without_page_index.clone() }
}

fn schema() -> SchemaDescriptor {
    metadata(true).metadata().file_metadata().schema_descr().clone()
}

fn columns(names: &[&str]) -> ProjectionMask {
    ProjectionMask::columns(&schema(), names.iter().copied())
}

/// Decode `file`, pushing exactly the requested ranges. Returns the batches
/// and every range that the decoder requested, in order.
fn drive_file(
    mut decoder: ParquetPushDecoder,
    file: &Bytes,
) -> (Vec<RecordBatch>, Vec<Range<u64>>) {
    let mut batches = vec![];
    let mut requested = vec![];
    let mut buffered_after_last_batch = 0;
    loop {
        match decoder.try_decode().unwrap() {
            DecodeResult::NeedsData(ranges) => {
                assert!(!ranges.is_empty());
                let data =
                    ranges.iter().map(|r| file.slice(r.start as usize..r.end as usize)).collect();
                requested.extend_from_slice(&ranges);
                decoder.push_ranges(ranges, data).unwrap();
            }
            DecodeResult::Data(batch) => {
                batches.push(batch);
                buffered_after_last_batch = decoder.buffered_bytes();
            }
            DecodeResult::Finished => break,
        }
    }
    // The last batch finishes the last row group, which releases its bytes.
    assert_eq!(buffered_after_last_batch, 0, "bytes left after the last batch");
    (batches, requested)
}

/// A predicate on one column: an Int64 column unless noted.
#[derive(Clone, Copy, Debug)]
enum Cmp {
    Lt(i64),
    Ge(i64),
    ModNotZero(i64),
    All,
    None,
    /// The list column `l` is not null.
    ListNotNull,
    /// Field `x` of the struct column `s` is less than the value.
    StructXLt(i64),
    /// Null where the value is a multiple of the argument, else true.
    NullEvery(i64),
}

#[derive(Clone, Debug)]
struct PredicateSpec {
    column: &'static str,
    cmp: Cmp,
}

impl PredicateSpec {
    fn new(column: &'static str, cmp: Cmp) -> Self {
        Self { column, cmp }
    }

    fn build(&self) -> Box<dyn ArrowPredicate> {
        let cmp = self.cmp;
        Box::new(ArrowPredicateFn::new(columns(&[self.column]), move |batch: RecordBatch| {
            let column = batch.column(0);
            Ok(match cmp {
                Cmp::ListNotNull => {
                    let list = column.as_list::<i32>();
                    (0..list.len()).map(|i| Some(!list.is_null(i))).collect()
                }
                Cmp::StructXLt(x) => column
                    .as_struct()
                    .column(0)
                    .as_primitive::<Int64Type>()
                    .iter()
                    .map(|v| Some(v.unwrap() < x))
                    .collect(),
                Cmp::NullEvery(m) => column
                    .as_primitive::<Int64Type>()
                    .iter()
                    .map(|v| (v.unwrap() % m != 0).then_some(true))
                    .collect(),
                _ => column
                    .as_primitive::<Int64Type>()
                    .iter()
                    .map(|v| {
                        let v = v.unwrap();
                        Some(match cmp {
                            Cmp::Lt(x) => v < x,
                            Cmp::Ge(x) => v >= x,
                            Cmp::ModNotZero(x) => v % x != 0,
                            Cmp::All => true,
                            Cmp::None => false,
                            _ => unreachable!(),
                        })
                    })
                    .collect::<BooleanArray>(),
            })
        }))
    }
}

/// Apply the options of a [`Scan`] to an `ArrowReaderBuilder`. A macro,
/// because the builders of the two readers have different types.
macro_rules! apply_options {
    ($scan:expr, $builder:expr) => {{
        let scan: &Scan = $scan;
        let mut builder = $builder;
        if let Some(batch_size) = scan.batch_size {
            builder = builder.with_batch_size(batch_size);
        }
        if let Some(projection) = &scan.projection {
            builder = builder.with_projection(projection.clone());
        }
        if let Some(row_groups) = &scan.row_groups {
            builder = builder.with_row_groups(row_groups.clone());
        }
        if let Some(selection) = &scan.selection {
            builder = builder.with_row_selection(selection.clone());
        }
        if let Some(limit) = scan.limit {
            builder = builder.with_limit(limit);
        }
        if let Some(offset) = scan.offset {
            builder = builder.with_offset(offset);
        }
        if let Some(policy) = scan.policy {
            builder = builder.with_row_selection_policy(policy);
        }
        if let Some(size) = scan.max_predicate_cache_size {
            builder = builder.with_max_predicate_cache_size(size);
        }
        if !scan.predicates.is_empty() {
            let predicates = scan.predicates.iter().map(|p| p.build()).collect();
            builder = builder.with_row_filter(RowFilter::new(predicates));
        }
        builder
    }};
}

/// A scan configuration, so that the same scan can be built for more than
/// one reader.
#[derive(Clone, Debug, Default)]
struct Scan {
    /// Read [`make_heterogeneous_file`] instead of [`make_test_file`].
    heterogeneous: bool,
    page_index_off: bool,
    batch_size: Option<usize>,
    projection: Option<ProjectionMask>,
    row_groups: Option<Vec<usize>>,
    selection: Option<RowSelection>,
    limit: Option<usize>,
    offset: Option<usize>,
    /// Built again for each reader, as predicates have state.
    predicates: Vec<PredicateSpec>,
    policy: Option<RowSelectionPolicy>,
    max_predicate_cache_size: Option<usize>,
}

impl Scan {
    fn metadata(&self) -> ArrowReaderMetadata {
        match (self.heterogeneous, self.page_index_off) {
            (false, _) => metadata(!self.page_index_off),
            (true, false) => files().heterogeneous_with_page_index.clone(),
            (true, true) => files().heterogeneous_without_page_index.clone(),
        }
    }

    fn data(&self) -> Bytes {
        if self.heterogeneous {
            files().heterogeneous_file.clone()
        } else {
            files().test_file.data.clone()
        }
    }

    fn push_decoder(&self) -> ParquetPushDecoder {
        let builder = ParquetPushDecoderBuilder::new_with_metadata(self.metadata());
        apply_options!(self, builder).build().unwrap()
    }

    /// The batches of the scan from the sync reader.
    fn sync_batches(&self) -> (SchemaRef, Vec<RecordBatch>) {
        let builder =
            ParquetRecordBatchReaderBuilder::new_with_metadata(self.data(), self.metadata());
        let reader = apply_options!(self, builder).build().unwrap();
        let schema = reader.schema();
        (schema, reader.map(|batch| batch.unwrap()).collect())
    }
}

/// What the push decoder did for a scan.
struct Decoded {
    /// Rows returned.
    rows: usize,
    /// Every range requested, in order.
    requested: Vec<Range<u64>>,
}

/// Assert that the push decoder gives the same rows as the sync reader for
/// `scan`, in the same order.
///
/// The batch boundaries can differ: the push decoder ends a batch at the end
/// of each row group.
#[track_caller]
fn assert_same_rows(scan: &Scan) -> Decoded {
    let (schema, expected) = scan.sync_batches();
    let (actual, requested) = drive_file(scan.push_decoder(), &scan.data());
    if let Some(batch_size) = scan.batch_size {
        assert!(
            actual.iter().all(|b| b.num_rows() <= batch_size),
            "a batch has more than {batch_size} rows for {scan:?}"
        );
    }
    let expected = concat_batches(&schema, &expected).unwrap();
    let actual = concat_batches(&schema, &actual).unwrap();
    // Do not print the rows: proptest runs a failing scan many times to
    // shrink it.
    assert!(
        actual == expected,
        "rows differ for {scan:?}: {} rows, expected {}",
        actual.num_rows(),
        expected.num_rows()
    );
    Decoded { rows: actual.num_rows(), requested }
}

#[test]
fn test_empty_selection_requests_nothing() {
    let decoded = assert_same_rows(&Scan {
        batch_size: Some(64),
        selection: Some(RowSelection::from(vec![RowSelector::skip(NUM_ROWS)])),
        ..Default::default()
    });
    assert_eq!(decoded.rows, 0);
    assert!(decoded.requested.is_empty());
}

// The scans are drawn from the node's generator with a fixed seed, with the weights of the
// original's strategies. The original's property-testing crate also shrank a failing scan; here
// a failure prints the whole scan that failed.

/// One of `items`, each as likely as another.
fn pick<T: Clone>(rng: &mut StdRng, items: &[T]) -> T {
    items[rng.random_range(0..items.len())].clone()
}

/// `Some` of a drawn value with probability `p`.
fn weighted<T>(rng: &mut StdRng, p: f64, draw: impl FnOnce(&mut StdRng) -> T) -> Option<T> {
    rng.random_bool(p).then(|| draw(rng))
}

/// A selection of `total` rows: runs of skipped and selected rows in turn.
fn draw_selection(rng: &mut StdRng, total: usize) -> RowSelection {
    let max_run = pick(rng, &[3usize, 40, 400]);
    let count = rng.random_range(1..200usize);
    let runs: Vec<usize> = (0..count).map(|_| rng.random_range(1..=max_run)).collect();
    let mut skip = rng.random::<bool>();
    let mut selectors = vec![];
    let mut rows_left = total;
    // The last run takes the rows that are left.
    let last = std::iter::once(total);
    for run in runs.into_iter().chain(last) {
        let run = run.min(rows_left);
        if run == 0 {
            break;
        }
        selectors.push(match skip {
            true => RowSelector::skip(run),
            false => RowSelector::select(run),
        });
        rows_left -= run;
        skip = !skip;
    }
    RowSelection::from(selectors)
}

/// No batch size (the default), a batch size next to the size of a page or of
/// a row group, or any batch size (weights 1, 4 and 4).
fn draw_batch_size(rng: &mut StdRng) -> Option<usize> {
    let boundaries = [1, ROWS_PER_PAGE, ROWS_PER_ROW_GROUP, 700, NUM_ROWS]
        .into_iter()
        .flat_map(|size| [size.saturating_sub(1).max(1), size, size + 1])
        .collect::<Vec<_>>();
    match rng.random_range(0..9u32) {
        0 => None,
        1..=4 => Some(pick(rng, &boundaries)),
        _ => Some(rng.random_range(1..2 * NUM_ROWS)),
    }
}

/// One of nine predicates, each as likely as another.
fn draw_predicate(rng: &mut StdRng) -> PredicateSpec {
    let value = || 0..NUM_ROWS as i64;
    match rng.random_range(0..9u32) {
        0 => PredicateSpec::new("a", Cmp::Lt(rng.random_range(value()))),
        1 => PredicateSpec::new("a", Cmp::Ge(rng.random_range(value()))),
        2 => PredicateSpec::new("b", Cmp::ModNotZero(rng.random_range(2..7i64))),
        3 => PredicateSpec::new("a", Cmp::ModNotZero(rng.random_range(2..40i64))),
        4 => PredicateSpec::new("b", Cmp::All),
        5 => PredicateSpec::new("l", Cmp::ListNotNull),
        6 => PredicateSpec::new("s", Cmp::StructXLt(2 * rng.random_range(value()))),
        7 => PredicateSpec::new("a", Cmp::NullEvery(rng.random_range(2..9i64))),
        _ => PredicateSpec::new("b", Cmp::None),
    }
}

/// A scan with batch size, projection, row groups, row selection, selection
/// policy, predicates, predicate cache size, offset and limit at random.
fn draw_scan(rng: &mut StdRng, heterogeneous: bool) -> Scan {
    let row_group_rows = match heterogeneous {
        true => HETEROGENEOUS_ROW_GROUP_ROWS,
        false => [ROWS_PER_ROW_GROUP; 3],
    };
    // Some of the row groups, in any order.
    let row_groups = weighted(rng, 0.3, |rng| {
        let mut row_groups = [0, 1, 2];
        row_groups.shuffle(rng);
        let len = rng.random_range(1..=3usize);
        row_groups[..len].to_vec()
    });
    // A selection must cover exactly the row groups of the scan.
    let total: usize = match &row_groups {
        Some(row_groups) => row_groups.iter().map(|&i| row_group_rows[i]).sum(),
        None => NUM_ROWS,
    };
    let page_index_off = rng.random_bool(0.1);
    let batch_size = draw_batch_size(rng);
    let projection = pick(
        rng,
        &[
            None,
            Some(vec!["a"]),
            Some(vec!["c"]),
            Some(vec!["a", "c"]),
            Some(vec!["b", "c"]),
            Some(vec!["l"]),
            Some(vec!["s", "b"]),
            Some(vec!["l", "a", "s"]),
        ],
    );
    let selection = weighted(rng, 0.5, |rng| draw_selection(rng, total));
    // Mostly a limit and an offset that leave rows. Sometimes a limit of 0, or
    // an offset after the last row (weights 9 and 1).
    let limit = weighted(rng, 0.3, |rng| match rng.random_range(0..10u32) {
        0 => 0,
        _ => rng.random_range(1..=total),
    });
    let offset = weighted(rng, 0.3, |rng| match rng.random_range(0..10u32) {
        0 => rng.random_range(total..total + 300),
        _ => rng.random_range(0..total / 2),
    });
    let predicates = (0..rng.random_range(0..4usize)).map(|_| draw_predicate(rng)).collect();
    let policy =
        pick(rng, &[None, Some(RowSelectionPolicy::Selectors), Some(RowSelectionPolicy::Mask)]);
    let max_predicate_cache_size = pick(rng, &[None, Some(0), Some(1)]);
    Scan {
        heterogeneous,
        page_index_off,
        batch_size,
        projection: projection.map(|names| columns(&names)),
        row_groups,
        selection,
        limit,
        offset,
        predicates,
        policy,
        max_predicate_cache_size,
    }
}

/// Scans of each fuzz test, so that it runs in a few seconds in a debug
/// build.
const FUZZ_CASES: u32 = 1000;

/// Check [`FUZZ_CASES`] random scans. Most of the scans must return rows, so
/// that the test does not compare empty results only.
///
/// The scans are the same in each run, so that a failure in CI comes from
/// the change under test.
fn fuzz(heterogeneous: bool) {
    let mut rng = StdRng::seed_from_u64(u64::from(heterogeneous) + 0x5ca1_ab1e);
    let mut scans_with_rows = 0;
    for _ in 0..FUZZ_CASES {
        let scan = draw_scan(&mut rng, heterogeneous);
        if assert_same_rows(&scan).rows > 0 {
            scans_with_rows += 1;
        }
    }
    assert!(
        scans_with_rows * 3 >= FUZZ_CASES * 2,
        "only {scans_with_rows} of {FUZZ_CASES} scans returned rows"
    );
}

#[test]
fn test_fuzz_equivalence() {
    fuzz(false);
}

#[test]
fn test_fuzz_equivalence_heterogeneous_pages() {
    fuzz(true);
}

#[test]
fn test_page_boundaries_differ_per_column() {
    let files = files();
    let metadata = files.heterogeneous_with_page_index.metadata();
    let row_groups: Vec<i64> = metadata.row_groups().iter().map(|rg| rg.num_rows()).collect();
    assert_eq!(row_groups, [700, 700, 400]);
    // Pages per column in row group 0: a, b, c, l, s.x, s.y
    let page_index = metadata.page_index_for_row_group(0);
    let pages: Vec<usize> =
        (0..6).map(|column| page_index.page_locations(column).unwrap().len()).collect();
    assert!(pages[0] != pages[2] && pages[1] != pages[2] && pages[0] != pages[3], "{pages:?}");
}
