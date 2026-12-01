//! `count(*)`, `min` and `max` of a read of a range and its released windows from statistics (025 T240): the row
//! groups of the archived files the read takes whole are answered from their exact statistics, the others are read,
//! and the local part answers from the bounds of its column blocks; merged, the answer is the scan's over the
//! released and the local documents, a double column's NaNs and zeros included. A row group with a key the local
//! part holds again is read.

mod archive_support;

use std::collections::HashMap;
use std::rc::Rc;

use teseladb_bson::{Document, RawDoc, Value};
use teseladb_columns::array::{Array, ArrayRef, Float64Array, Int64Array, RecordBatch};
use teseladb_columns::compute::{concat, max, min};
use teseladb_columns::datatypes::{DataType, Field, Schema, SchemaRef, TimeUnit};
use teseladb_keys::columns::{ColumnsBuilder, ColumnsView, Pieces};
use teseladb_sql::archive::bounds::{GroupAnswer, group_states, row_group_min_max};
use teseladb_sql::archive::file::{ArchiveRow, FileLayout, META_NANS, write_file};
use teseladb_sql::archive::{ArchiveScan, ArchiveStatistics, FileRead};
use teseladb_sql::schema::{Source, SqlSchema};
use teseladb_sql::source::BatchDecoder;
use teseladb_sql::source::bounds::min_max;
use teseladb_sqlexec::statistics::{ArchiveShape, Bound};

use archive_support::{header, key, read_of, run, run_in};

/// Rows of a row group of the files of these tests.
const GROUP: usize = 20;

/// The table: `_id` an integer, `createdAt` a date, `total` an integer, `score` a double.
fn table() -> SchemaRef {
    let fields = vec![
        Field::new("_id", DataType::Int64, false),
        Field::new("createdAt", DataType::Timestamp(TimeUnit::Millisecond, None), true),
        Field::new("total", DataType::Int64, true),
        Field::new("score", DataType::Float64, true),
    ];
    Rc::new(SqlSchema::new(fields, Source::Declared).table_schema())
}

/// The columns the reads take: `_id`, `total`, `score`.
const PROJECTION: [usize; 3] = [0, 2, 3];

fn negative_nan() -> f64 {
    f64::from_bits(0xfff8_0000_0000_0005)
}

fn positive_nan() -> f64 {
    f64::from_bits(0x7ff8_0000_0000_0007)
}

/// The score of archived document `i`, by its row group of [`GROUP`] rows: numbers with both zeros inside; numbers
/// with NaNs of both signs; NaNs alone; the two zeros alone; no value; numbers up to an infinity.
fn score(i: i64) -> Value {
    match i / GROUP as i64 {
        0 => match i % 7 {
            3 => Value::Double(-0.0),
            5 => Value::Double(0.0),
            _ => Value::Double(i as f64 - 10.5),
        },
        1 => match i {
            25 => Value::Double(positive_nan()),
            31 => Value::Double(negative_nan()),
            _ => Value::Int32(i as i32),
        },
        2 => Value::Double(f64::from_bits(0x7ff8_0000_0000_0000 + (i as u64 % 3))),
        3 => Value::Double(if i % 2 == 0 { -0.0 } else { 0.0 }),
        4 => Value::Null,
        _ => match i {
            110 => Value::Double(f64::INFINITY),
            _ => Value::Double(i as f64 / 3.0),
        },
    }
}

/// Document `i` with score `score`, created at millisecond `i` (so the file keeps the order of `i`).
fn document(i: i64, score: Value) -> Vec<u8> {
    Document::new()
        .with("_id", i)
        .with("createdAt", Value::DateTime(i))
        .with("total", i * 7 % 100)
        .with("score", score)
        .to_bytes()
        .unwrap()
}

/// The archived documents, `0..120`, and the file they make.
fn archived() -> (Vec<Vec<u8>>, Vec<u8>, u64) {
    let docs: Vec<Vec<u8>> = (0..120).map(|i| document(i, score(i))).collect();
    let rows: Vec<ArchiveRow> = docs
        .iter()
        .enumerate()
        .map(|(i, doc)| ArchiveRow { key: key(i as i64), doc: doc.clone() })
        .collect();
    let layout = FileLayout { row_group_rows: GROUP, page_rows: 10 };
    let file = write_file(&table(), &header(), rows, layout).unwrap();
    (docs, file.bytes, file.rows)
}

/// The local documents: new ones with their own scores, and those of `rewritten` written again over released ones.
fn local(rewritten: &[i64]) -> Vec<(i64, Vec<u8>)> {
    let mut docs: Vec<(i64, Vec<u8>)> = (200..210)
        .map(|i| {
            let s = match i {
                203 => Value::Double(-0.0),
                207 => Value::Double(f64::NAN),
                _ => Value::Double(i as f64),
            };
            (i, document(i, s))
        })
        .collect();
    docs.extend(rewritten.iter().map(|&i| (i, document(i, Value::Double(-1e9)))));
    docs
}

/// A column of `batch` by name.
fn column(batch: &RecordBatch, name: &str) -> ArrayRef {
    Rc::clone(batch.column_by_name(name).unwrap())
}

/// The count, and the least and greatest `total` and `score` (the double's by its bits) of `parts` of each column.
type Answer = (u64, (Option<i64>, Option<i64>), (Option<u64>, Option<u64>));

fn answer_of(count: u64, totals: &[ArrayRef], scores: &[ArrayRef]) -> Answer {
    let all = |parts: &[ArrayRef]| {
        let parts: Vec<&dyn Array> = parts.iter().map(|a| &**a).collect();
        concat(&parts).unwrap()
    };
    let totals = all(totals);
    let totals = totals.as_any().downcast_ref::<Int64Array>().unwrap();
    let scores = all(scores);
    let scores = scores.as_any().downcast_ref::<Float64Array>().unwrap();
    (
        count,
        (min(totals), max(totals)),
        (min(scores).map(f64::to_bits), max(scores).map(f64::to_bits)),
    )
}

/// The rows of `batches` whose `_id` is not one of `rewritten` (a key the local part holds again is its).
fn without(batches: &[RecordBatch], rewritten: &[i64]) -> Vec<RecordBatch> {
    batches
        .iter()
        .map(|b| {
            let ids = column(b, "_id");
            let ids = ids.as_any().downcast_ref::<Int64Array>().unwrap();
            let keep: teseladb_columns::array::BooleanArray =
                ids.iter().map(|id| id.map(|id| !rewritten.contains(&id))).collect();
            teseladb_columns::compute::filter_record_batch(b, &keep).unwrap()
        })
        .collect()
}

/// The oracle: the scan over the released documents of `read` (every row group read) and the local ones.
fn scanned(store: &HashMap<String, Vec<u8>>, read: &FileRead, local: &[(i64, Vec<u8>)]) -> Answer {
    let scan = ArchiveScan::new(vec![read.clone()], table(), Some(&PROJECTION), None);
    let out = run(scan, store);
    assert!(out.error.is_none(), "{:?}", out.error);
    let rewritten: Vec<i64> = local.iter().map(|(i, _)| *i).collect();
    let mut batches = without(&out.batches, &rewritten);
    let mut decoder = BatchDecoder::new(table(), Some(&PROJECTION));
    for (_, doc) in local {
        decoder.push_row(doc).unwrap();
    }
    batches.push(decoder.finish().unwrap());
    let count = batches.iter().map(|b| b.num_rows() as u64).sum();
    let totals: Vec<ArrayRef> = batches.iter().map(|b| column(b, "total")).collect();
    let scores: Vec<ArrayRef> = batches.iter().map(|b| column(b, "score")).collect();
    answer_of(count, &totals, &scores)
}

/// What the statistics give: the local part from the bounds of its column block and its count, the archived row
/// groups the read takes whole from theirs, and the rest read; and the answered row groups and those read.
fn from_statistics(
    store: &HashMap<String, Vec<u8>>,
    read: &FileRead,
    local: &[(i64, Vec<u8>)],
) -> (Answer, Vec<GroupAnswer>, usize) {
    let local_keys: Vec<Vec<u8>> = local.iter().map(|(i, _)| key(*i)).collect();
    from_statistics_at(store, read, local, local_keys)
}

/// [`from_statistics`] with the local documents at `local_keys`.
fn from_statistics_at(
    store: &HashMap<String, Vec<u8>>,
    read: &FileRead,
    local: &[(i64, Vec<u8>)],
    local_keys: Vec<Vec<u8>>,
) -> (Answer, Vec<GroupAnswer>, usize) {
    let mut builder = ColumnsBuilder::with_pieces(Pieces { bounds: true, ..Pieces::NONE });
    for (_, doc) in local {
        builder.add(RawDoc::from_bytes(doc).unwrap());
    }
    let payload = builder.finish().unwrap();
    let view = ColumnsView::parse(&payload).unwrap();
    let (total_lo, total_hi) = min_max(&DataType::Int64, &view.bounds("total").unwrap()).unwrap();
    let (score_lo, score_hi) = min_max(&DataType::Float64, &view.bounds("score").unwrap())
        .expect("the local NaN is known");

    // The keys the local part gives, which the scan leaves out of the files; a row group with one of them between
    // its least and greatest key is read, not answered from its statistics.
    let statistics =
        |columns: Vec<String>| ArchiveStatistics { columns, ..ArchiveStatistics::default() };

    // `min` and `max`: an answered row group stands as two rows, its least and greatest values.
    let bounds = statistics(vec!["total".into(), "score".into()]);
    let answered = Rc::clone(&bounds.answered);
    let mut scan =
        ArchiveScan::new(vec![read.clone()], table(), Some(&[2, 3]), None).with_statistics(bounds);
    scan.set_local_keys(local_keys.clone());
    let out = run(scan, store);
    assert!(out.error.is_none(), "{:?}", out.error);
    let answered = answered.borrow().clone();
    assert_eq!(out.stats.row_groups_answered, answered.len());
    let mut totals = vec![total_lo, total_hi];
    let mut scores = vec![score_lo, score_hi];
    totals.extend(out.batches.iter().map(|b| column(b, "total")));
    scores.extend(out.batches.iter().map(|b| column(b, "score")));

    // `count(*)`: no column, an answered row group stands as its rows.
    let mut counting = ArchiveScan::new(vec![read.clone()], table(), Some(&[]), None)
        .with_statistics(statistics(Vec::new()));
    counting.set_local_keys(local_keys);
    let counted = run(counting, store);
    assert!(counted.error.is_none(), "{:?}", counted.error);
    assert_eq!(counted.stats.row_groups_answered, answered.len(), "the same row groups answered");
    let count =
        local.len() as u64 + counted.batches.iter().map(|b| b.num_rows() as u64).sum::<u64>();

    (answer_of(count, &totals, &scores), answered, out.stats.row_groups_read)
}

fn store_of(bytes: Vec<u8>) -> HashMap<String, Vec<u8>> {
    HashMap::from([("f".to_owned(), bytes)])
}

fn whole_read(bytes: &[u8], rows: u64) -> FileRead {
    FileRead { rows: Some(rows), ..read_of("f", bytes.len(), (b"k", b"l")) }
}

#[test]
fn a_read_whose_files_lie_inside_its_keys_answers_every_row_group_from_its_statistics() {
    let (_, bytes, rows) = archived();
    let read = whole_read(&bytes, rows);
    let store = store_of(bytes);
    let local = local(&[]);

    let (answer, answered, read_groups) = from_statistics(&store, &read, &local);

    assert_eq!(answered.len(), 6, "every row group answered");
    assert_eq!(read_groups, 0, "none read");
    assert_eq!(answered.iter().map(|a| a.rows).sum::<u64>(), rows);
    assert_eq!(answer, scanned(&store, &read, &local));
    assert_eq!(answer.0, 130);
}

#[test]
fn the_rows_that_stand_for_an_answered_row_group_come_in_batches_of_at_most_the_statements_rows() {
    let (_, bytes, rows) = archived();
    let read = whole_read(&bytes, rows);
    let store = store_of(bytes);
    let env = teseladb_sqlexec::operator::StatementEnv::new(
        0,
        0,
        teseladb_columns::account::MemoryAccount::new(usize::MAX),
    )
    .with_batch_rows(7);
    let counting = ArchiveScan::new(vec![read], table(), Some(&[]), None)
        .with_statistics(ArchiveStatistics::default());

    let out = run_in(counting, &store, &env);

    assert!(out.error.is_none(), "{:?}", out.error);
    assert_eq!(out.stats.row_groups_answered, 6, "every row group answered");
    assert!(out.batches.iter().all(|b| b.num_rows() <= 7), "a batch over the statement's rows");
    assert_eq!(out.batches.iter().map(|b| b.num_rows() as u64).sum::<u64>(), rows);
}

#[test]
fn the_nans_and_zeros_of_each_row_group_are_those_of_its_rows() {
    let (docs, bytes, _) = archived();
    let reader =
        teseladb_parquet::format::arrow::arrow_reader::ParquetRecordBatchReaderBuilder::try_new(
            teseladb_parquet::bytes::Bytes::from(bytes.clone()),
        )
        .unwrap();
    let metadata = reader.metadata();
    let schema = reader.schema();
    let record = metadata.file_metadata().key_value_metadata().unwrap();
    assert!(record.iter().any(|kv| kv.key == META_NANS), "the file says its NaNs");
    assert_eq!(metadata.num_row_groups(), 6);
    for group in 0..6 {
        let (lo, hi) = row_group_min_max(metadata, schema, group, "score").expect("exact");
        // The oracle: the group's documents decoded and the kernels, bit for bit.
        let mut decoder = BatchDecoder::new(table(), None);
        for doc in &docs[group * GROUP..(group + 1) * GROUP] {
            decoder.push_row(doc).unwrap();
        }
        let batch = decoder.finish().unwrap();
        let col = column(&batch, "score");
        let col = col.as_any().downcast_ref::<Float64Array>().unwrap();
        let bits = |a: &ArrayRef| {
            let a = a.as_any().downcast_ref::<Float64Array>().unwrap();
            (!a.is_null(0)).then(|| a.value(0).to_bits())
        };
        assert_eq!(bits(&lo), min(col).map(f64::to_bits), "least of group {group}");
        assert_eq!(bits(&hi), max(col).map(f64::to_bits), "greatest of group {group}");
    }
    // The extremes the groups give: the negative NaN of group 1 is its least, its positive NaN its greatest; group 3
    // goes from -0.0 to 0.0; group 4 has no value.
    let (lo, hi) = row_group_min_max(metadata, schema, 1, "score").unwrap();
    let value =
        |a: &ArrayRef| a.as_any().downcast_ref::<Float64Array>().unwrap().value(0).to_bits();
    assert_eq!((value(&lo), value(&hi)), (negative_nan().to_bits(), positive_nan().to_bits()));
    let (lo, hi) = row_group_min_max(metadata, schema, 3, "score").unwrap();
    assert_eq!((value(&lo), value(&hi)), ((-0.0_f64).to_bits(), 0.0_f64.to_bits()));
    let (lo, hi) = row_group_min_max(metadata, schema, 4, "score").unwrap();
    assert!(lo.is_null(0) && hi.is_null(0));
}

#[test]
fn a_row_group_with_a_key_the_local_part_holds_again_is_read() {
    let (_, bytes, rows) = archived();
    let read = whole_read(&bytes, rows);
    let store = store_of(bytes);
    // Document 37 (row group 1) written again locally after its window was released.
    let local = local(&[37]);

    let (answer, answered, read_groups) = from_statistics(&store, &read, &local);

    assert_eq!(read_groups, 1, "the row group of key 37 is read");
    assert!(answered.iter().all(|a| a.group != 1));
    assert_eq!(answered.len(), 5);
    assert_eq!(answer, scanned(&store, &read, &local));
    // Key 37 counted once, as the local document: 119 released, 11 local.
    assert_eq!(answer.0, 130);
}

/// The keys of documents of a regular collection start with the bucket of their `_id`: the local documents' keys fall
/// between the files' row groups and, now and then, inside one. Local key `n` here lies right after file key `at`.
fn interleaved(at: &[i64]) -> Vec<Vec<u8>> {
    at.iter().map(|&n| [key(n), b"z".to_vec()].concat()).collect()
}

#[test]
fn local_keys_between_the_row_groups_leave_every_row_group_answered_from_its_statistics() {
    let (_, bytes, rows) = archived();
    let read = whole_read(&bytes, rows);
    let store = store_of(bytes);
    let local = local(&[]);
    // Each local key lies after the last key of a row group and before the first of the next, across the file.
    let keys = interleaved(&[19, 39, 59, 79, 99, 19, 39, 59, 79, 99]);
    let keys: Vec<Vec<u8>> =
        keys.iter().enumerate().map(|(i, k)| [k.clone(), vec![b'0' + i as u8]].concat()).collect();

    let (answer, answered, read_groups) = from_statistics_at(&store, &read, &local, keys);

    assert_eq!(answered.len(), 6, "every row group answered");
    assert_eq!(read_groups, 0, "none read");
    assert_eq!(answer, scanned(&store, &read, &local), "the same as the full read");
}

#[test]
fn row_groups_whose_bounds_hold_local_keys_they_do_not_hold_are_answered_through_their_key_filter()
{
    let (_, bytes, rows) = archived();
    let read = whole_read(&bytes, rows);
    let store = store_of(bytes);
    let local = local(&[]);
    // As in a regular collection (a key starts with the bucket of its `_id`), the local keys lie inside every row
    // group's least and greatest key, and none is a key of the file. Before the groups' `_key` Bloom filters were
    // asked, every group was read and none answered (a node's reads answered none).
    let keys = interleaved(&[5, 25, 45, 65, 85, 105, 15, 35, 55, 75]);
    let keys: Vec<Vec<u8>> =
        keys.iter().enumerate().map(|(i, k)| [k.clone(), vec![b'0' + i as u8]].concat()).collect();

    let (answer, answered, read_groups) = from_statistics_at(&store, &read, &local, keys);

    // A filter's false positive reads a group: never a wrong answer. With filters sized for their 20 keys, most
    // groups are answered.
    assert!(answered.len() >= 4, "{} of 6 row groups answered", answered.len());
    assert_eq!(answered.len() + read_groups, 6);
    assert_eq!(answer, scanned(&store, &read, &local), "the same as the full read");
    assert_eq!(answer.0, 130);
}

/// The pieces of one fragment cut its range by the range's blocks, which a file's row groups do not follow: a row
/// group inside the fragment's span is answered whole by the piece that holds its least key and left out by the
/// others. Before, each piece took only the groups inside its own keys, and a group across two pieces was read by
/// both, its part each (a node answered none: `Group` refusals).
#[test]
fn a_row_group_across_two_pieces_of_a_fragment_is_answered_once_by_the_piece_of_its_least_key() {
    let (_, bytes, rows) = archived();
    let store = store_of(bytes.clone());
    let whole = (b"k".to_vec(), b"l".to_vec());
    // The cut lies inside row group 2 (keys 40..=59).
    let pieces = [(b"k".to_vec(), key(45)), (key(45), b"l".to_vec())];
    let mut answered = 0;
    let mut counted = 0_u64;
    for (start, end) in pieces {
        let read = FileRead {
            rows: Some(rows),
            ..read_of("f", bytes.len(), (start.as_slice(), end.as_slice()))
        };
        let scan = ArchiveScan::new(vec![read], table(), Some(&[]), None)
            .with_statistics(ArchiveStatistics::default())
            .with_fragment_span(whole.clone());
        let out = run(scan, &store);
        assert!(out.error.is_none(), "{:?}", out.error);
        answered += out.stats.row_groups_answered;
        counted += out.batches.iter().map(|b| b.num_rows() as u64).sum::<u64>();
    }

    assert_eq!(answered, 6, "every row group answered once");
    assert_eq!(counted, rows, "every row counted once");
}

#[test]
fn a_scan_with_a_filter_or_a_column_its_statistics_do_not_give_reads_every_row_group() {
    let (_, bytes, rows) = archived();
    let read = whole_read(&bytes, rows);
    let store = store_of(bytes);
    let read_rows =
        |out: &archive_support::Run| out.batches.iter().map(|b| b.num_rows() as u64).sum::<u64>();
    // A filter decides row by row: no row group is answered, and none counts as refused.
    let filter = Document::new().with("total", Document::new().with("$gte", -1_000_000_i64));
    let filtered = ArchiveScan::new(vec![read.clone()], table(), Some(&[2]), Some(filter))
        .with_statistics(ArchiveStatistics::default());
    let out = run(filtered, &store);
    assert!(out.error.is_none(), "{:?}", out.error);
    assert_eq!(out.stats.row_groups_answered, 0);
    assert_eq!((out.stats.refused_rows, out.stats.refused_batch), (0, 0));
    assert_eq!(read_rows(&out), rows);
    // Statistics of no column for an output of one: each row group's answer has no batch, and it is read.
    let counting_one = ArchiveScan::new(vec![read], table(), Some(&[2]), None)
        .with_statistics(ArchiveStatistics::default());
    let out = run(counting_one, &store);
    assert!(out.error.is_none(), "{:?}", out.error);
    assert_eq!((out.stats.row_groups_answered, out.stats.refused_batch), (0, 6));
    assert_eq!(read_rows(&out), rows);
}

#[test]
fn a_piece_of_a_fragment_without_an_end_answers_the_row_groups_from_its_start() {
    let (_, bytes, rows) = archived();
    let store = store_of(bytes.clone());
    let read = FileRead { rows: Some(rows), ..read_of("f", bytes.len(), (b"k", b"")) };
    let scan = ArchiveScan::new(vec![read], table(), Some(&[]), None)
        .with_statistics(ArchiveStatistics::default())
        .with_fragment_span((b"k".to_vec(), Vec::new()));
    let out = run(scan, &store);
    assert!(out.error.is_none(), "{:?}", out.error);
    assert_eq!(out.stats.row_groups_answered, 6);
    assert_eq!(out.batches.iter().map(|b| b.num_rows() as u64).sum::<u64>(), rows);
}

#[test]
fn row_groups_a_read_takes_only_in_part_are_read() {
    let (_, bytes, rows) = archived();
    // The read's keys start inside row group 1 and end inside row group 4.
    let mut read = whole_read(&bytes, rows);
    read.keys = (key(27), key(85));
    let store = store_of(bytes.clone());
    let local = local(&[]);

    let (answer, answered, read_groups) = from_statistics(&store, &read, &local);

    let groups: Vec<usize> = answered.iter().map(|a| a.group).collect();
    assert_eq!(groups, vec![2, 3], "only the row groups wholly inside the keys");
    assert_eq!(read_groups, 2, "groups 1 and 4 read, 0 and 5 outside the keys");
    assert_eq!(answer, scanned(&store, &read, &local));

    // A file whose footer does not add up to its manifest's rows, or whose rows are not known: read whole.
    for rows in [Some(rows + 1), None] {
        let read = FileRead { rows, ..whole_read(&bytes, 0) };
        let (answer, answered, read_groups) = from_statistics(&store, &read, &local);
        assert!(answered.is_empty());
        assert_eq!(read_groups, 6);
        assert_eq!(answer, scanned(&store, &read, &local));
    }
}

#[test]
fn an_answered_row_group_gives_the_states_of_the_fragment_s_aggregates() {
    let (_, bytes, rows) = archived();
    let read = whole_read(&bytes, rows);
    let store = store_of(bytes);
    let (_, answered, _) = from_statistics(&store, &read, &local(&[]));
    let group = &answered[1];

    let count = Rc::new(Schema::new(vec![Field::new("count(*)", DataType::Int64, true)]));
    let states = group_states(&count, &ArchiveShape::Count, group).unwrap();
    let counted = states.column(0).as_any().downcast_ref::<Int64Array>().unwrap().value(0);
    assert_eq!(counted, GROUP as i64);

    let shape = ArchiveShape::Bounds(vec![
        Bound { column: "score".into(), greatest: true },
        Bound { column: "total".into(), greatest: false },
    ]);
    assert_eq!(shape.columns(), vec!["score".to_owned(), "total".to_owned()]);
    // The scan answered for `total`, `score`: the shape's columns are asked in that order by the caller, so this
    // answer is re-made for the shape's order.
    let reordered = GroupAnswer {
        bounds: vec![group.bounds[1].clone(), group.bounds[0].clone()],
        ..group.clone()
    };
    let schema = Rc::new(Schema::new(vec![
        Field::new("max(score)", DataType::Float64, true),
        Field::new("min(total)", DataType::Int64, true),
    ]));
    let states = group_states(&schema, &shape, &reordered).unwrap();
    assert_eq!(states.column(0).to_data(), group.bounds[1].1.to_data());
    assert_eq!(states.column(1).to_data(), group.bounds[0].0.to_data());
    // States of another type than the aggregates': the caller reads instead.
    let wrong = Rc::new(Schema::new(vec![
        Field::new("max(score)", DataType::Int64, true),
        Field::new("min(total)", DataType::Int64, true),
    ]));
    assert!(group_states(&wrong, &shape, &reordered).is_err());
}

/// Every batch of `op`, its archive reads answered from `store`.
fn drain(
    mut op: impl teseladb_sqlexec::operator::Operator,
    store: &HashMap<String, Vec<u8>>,
) -> Vec<RecordBatch> {
    use teseladb_sqlexec::operator::{Inputs, IoRequest, IoResult, StatementEnv, Step};
    let env = StatementEnv::new(0, 0, teseladb_columns::account::MemoryAccount::new(usize::MAX));
    let mut inputs = Inputs::new(0);
    let mut out = Vec::new();
    for _ in 0..1_000_000 {
        let mut budget = teseladb_sqlexec::budget::Budget::new(1 << 20);
        match op.step(&mut budget, &mut inputs, &env) {
            Step::Output(batch) => out.push(batch),
            Step::NeedIo(IoRequest::ArchiveRead { file, offset, len, .. }) => {
                let bytes = &store[file.as_ref()];
                let end = (offset as usize + len as usize).min(bytes.len());
                inputs.complete_io(IoResult::Bytes(bytes[offset as usize..end].to_vec()));
            }
            Step::Done => return out,
            Step::Yield => {}
            Step::Failed(e) => panic!("{e}"),
            _ => panic!("an operator without inputs asked for one"),
        }
    }
    panic!("no end")
}

/// What a probe that merges with a local side in key order was asked: the most keys of one question, and whether
/// every question came ascending and distinct.
#[derive(Debug, Default)]
struct Asked {
    questions: usize,
    most_keys: usize,
    in_order: bool,
}

/// A local side of sorted keys asked as the node's probe asks it: a cursor walked forward over the keys of each
/// question, holding nothing between two questions but the side itself (which stands for the range's documents).
#[derive(Debug)]
struct Merging {
    side: Vec<Vec<u8>>,
    asked: Rc<std::cell::RefCell<Asked>>,
}

impl teseladb_sql::archive::union::LocalProbe for Merging {
    fn holds(&mut self, keys: &[&[u8]]) -> teseladb_sqlplan::common::Result<Vec<bool>> {
        let mut asked = self.asked.borrow_mut();
        asked.questions += 1;
        asked.most_keys = asked.most_keys.max(keys.len());
        asked.in_order &= keys.windows(2).all(|pair| pair[0] < pair[1]);
        let mut at =
            self.side.partition_point(|k| k.as_slice() < keys.first().copied().unwrap_or(&[]));
        Ok(keys
            .iter()
            .map(|key| {
                while self.side.get(at).is_some_and(|k| k.as_slice() < *key) {
                    at += 1;
                }
                self.side.get(at).is_some_and(|k| k.as_slice() == *key)
            })
            .collect())
    }

    fn holds_between(&mut self, low: &[u8], high: &[u8]) -> teseladb_sqlplan::common::Result<bool> {
        let first = self.side.partition_point(|k| k.as_slice() < low);
        Ok(self.side.get(first).is_some_and(|k| k.as_slice() <= high))
    }

    fn keys_between(
        &mut self,
        low: &[u8],
        high: &[u8],
        most: usize,
    ) -> teseladb_sqlplan::common::Result<Option<Vec<Vec<u8>>>> {
        let mut sorted = teseladb_sql::archive::union::SortedKeys::new(self.side.clone());
        teseladb_sql::archive::union::LocalProbe::keys_between(&mut sorted, low, high, most)
    }
}

/// The `_id`s of `batches`, sorted.
fn sorted_ids(batches: &[RecordBatch]) -> Vec<i64> {
    let mut ids: Vec<i64> = batches
        .iter()
        .flat_map(|b| {
            let ids = column(b, "_id");
            ids.as_any().downcast_ref::<Int64Array>().unwrap().values().to_vec()
        })
        .collect();
    ids.sort_unstable();
    ids
}

/// Security review R54: the union holds no set of the local side's keys. The files' rows are merged in key order with
/// the local side, a batch at a time: on a range with many local documents (10,000 new ones besides two written over
/// released ones), each question asks at most a batch's keys, ascending, and the rows are those of the union that
/// held the local keys in a set (the same oracle: every file row but the two keys, and the local documents).
#[test]
fn a_union_merges_the_files_rows_with_the_local_side_in_key_order_without_holding_its_keys() {
    use teseladb_sql::archive::union::{ReleasedUnion, SortedKeys};
    let (_, bytes, rows) = archived();
    let read = whole_read(&bytes, rows);
    let store = store_of(bytes);
    let projection = [0_usize, 2, 3];
    let mut side: Vec<Vec<u8>> = (0..10_000).map(|i| key(1_000_000 + i)).collect();
    side.extend([key(37), key(55)]);
    side.sort_unstable();
    let union_with = |probe: Box<dyn teseladb_sql::archive::union::LocalProbe>| {
        let local = local(&[37, 55]);
        let mut decoder = BatchDecoder::new(table(), Some(&projection));
        for (_, doc) in &local {
            decoder.push_row(doc).unwrap();
        }
        let side = decoder.finish().unwrap();
        let source = teseladb_sqlexec::source::BatchSource::new(side.schema(), vec![side]);
        let archive = ArchiveScan::new(vec![read.clone()], table(), Some(&projection), None)
            .with_local_probe(probe);
        ReleasedUnion::new(Box::new(source), archive)
    };
    let asked = Rc::new(std::cell::RefCell::new(Asked { in_order: true, ..Asked::default() }));

    let merged = drain(
        union_with(Box::new(Merging { side: side.clone(), asked: Rc::clone(&asked) })),
        &store,
    );
    let with_a_set = drain(union_with(Box::new(SortedKeys::new(side))), &store);

    assert_eq!(
        sorted_ids(&merged),
        sorted_ids(&with_a_set),
        "the same rows as the union with a key set"
    );
    let asked = asked.borrow();
    assert!(asked.questions > 0, "the files' rows were merged with the local side");
    assert!(asked.in_order, "each question in key order");
    assert!(
        asked.most_keys <= rows as usize,
        "a question asks a batch's keys, not the local side's"
    );
    assert!(asked.most_keys < 10_000, "never as many as the local documents");
}

#[test]
fn a_union_is_a_range_scan_of_the_local_schema_that_tells_what_its_files_read() {
    use teseladb_sqlexec::operator::{Inputs, IoRequest, IoResult, Operator, StatementEnv, Step};
    let (_, bytes, rows) = archived();
    let read = whole_read(&bytes, rows);
    let store = store_of(bytes);
    let projection = [0_usize, 2, 3];
    let mut decoder = BatchDecoder::new(table(), Some(&projection));
    for (_, doc) in &local(&[37]) {
        decoder.push_row(doc).unwrap();
    }
    let side = decoder.finish().unwrap();
    let schema = side.schema();
    let source = teseladb_sqlexec::source::BatchSource::new(Rc::clone(&schema), vec![side]);
    let archive = ArchiveScan::new(vec![read], table(), Some(&projection), None)
        .with_local_probe(Box::new(teseladb_sql::archive::union::SortedKeys::new(vec![key(37)])));
    let mut union = teseladb_sql::archive::union::ReleasedUnion::new(Box::new(source), archive);
    assert_eq!(union.name(), "RangeScan");
    assert_eq!(union.inputs(), 0);
    assert_eq!(union.schema(), schema);
    assert_eq!(union.blocks_pruned(), 0, "the local side ruled out no block");
    assert_eq!(union.archive_stats().files, 0, "nothing read yet");

    let env = StatementEnv::new(0, 0, teseladb_columns::account::MemoryAccount::new(usize::MAX));
    let mut inputs = Inputs::new(0);
    let mut ids: Vec<i64> = Vec::new();
    loop {
        let mut budget = teseladb_sqlexec::budget::Budget::new(1 << 20);
        match union.step(&mut budget, &mut inputs, &env) {
            Step::Output(batch) => {
                let column = column(&batch, "_id");
                ids.extend(column.as_any().downcast_ref::<Int64Array>().unwrap().values().iter());
            }
            Step::NeedIo(IoRequest::ArchiveRead { file, offset, len, .. }) => {
                let bytes = &store[file.as_ref()];
                let end = (offset as usize + len as usize).min(bytes.len());
                inputs.complete_io(IoResult::Bytes(bytes[offset as usize..end].to_vec()));
            }
            Step::Done => break,
            Step::Yield => {}
            Step::Failed(e) => panic!("{e}"),
            _ => panic!("an operator without inputs asked for one"),
        }
    }
    assert_eq!(ids.iter().filter(|id| **id == 37).count(), 1, "37 once, the local one");
    let stats = union.archive_stats();
    assert_eq!(stats.files, 1);
    assert!(stats.row_groups_read > 0, "{stats:?}");
}

#[test]
fn a_union_reads_the_local_side_then_the_files_without_the_keys_it_gave() {
    let (_, bytes, rows) = archived();
    let read = whole_read(&bytes, rows);
    let store = store_of(bytes);
    let local = local(&[37, 55]);
    let projection = [0_usize, 2, 3];
    // The local side: its documents; the files' scan asks it for the keys it gives.
    let mut decoder = BatchDecoder::new(table(), Some(&projection));
    for (_, doc) in &local {
        decoder.push_row(doc).unwrap();
    }
    let side = decoder.finish().unwrap();
    let schema = side.schema();
    let keys =
        teseladb_sql::archive::union::SortedKeys::new(local.iter().map(|(i, _)| key(*i)).collect());
    let source = teseladb_sqlexec::source::BatchSource::new(schema, vec![side]);
    let archive = ArchiveScan::new(vec![read.clone()], table(), Some(&projection), None)
        .with_local_probe(Box::new(keys));
    let union = teseladb_sql::archive::union::ReleasedUnion::new(Box::new(source), archive);

    let batches = drain(union, &store);

    let mut ids: Vec<i64> = batches
        .iter()
        .flat_map(|b| {
            let ids = column(b, "_id");
            ids.as_any().downcast_ref::<Int64Array>().unwrap().values().to_vec()
        })
        .collect();
    ids.sort_unstable();
    let mut want: Vec<i64> = (0..120).chain(200..210).collect();
    want.sort_unstable();
    assert_eq!(ids, want, "each key once: 37 and 55 from the local side");
    let totals: Vec<ArrayRef> = batches.iter().map(|b| column(b, "total")).collect();
    let scores: Vec<ArrayRef> = batches.iter().map(|b| column(b, "score")).collect();
    let count = ids.len() as u64;
    assert_eq!(answer_of(count, &totals, &scores), scanned(&store, &read, &local));
}
