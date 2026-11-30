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

use archive_support::{header, key, read_of, run};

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
    let mut builder = ColumnsBuilder::with_pieces(Pieces { bounds: true, ..Pieces::NONE });
    for (_, doc) in local {
        builder.add(RawDoc::from_bytes(doc).unwrap());
    }
    let payload = builder.finish().unwrap();
    let view = ColumnsView::parse(&payload).unwrap();
    let (total_lo, total_hi) = min_max(&DataType::Int64, &view.bounds("total").unwrap()).unwrap();
    let (score_lo, score_hi) = min_max(&DataType::Float64, &view.bounds("score").unwrap())
        .expect("the local NaN is known");

    let mut rewritten: Vec<Vec<u8>> = local.iter().map(|(i, _)| key(*i)).collect();
    rewritten.sort();
    let statistics = ArchiveStatistics {
        columns: vec!["total".into(), "score".into()],
        rewritten,
        ..ArchiveStatistics::default()
    };
    let answered = Rc::clone(&statistics.answered);
    let scan = ArchiveScan::new(vec![read.clone()], table(), Some(&PROJECTION), None)
        .with_statistics(statistics);
    let out = run(scan, store);
    assert!(out.error.is_none(), "{:?}", out.error);
    let ids: Vec<i64> = local.iter().map(|(i, _)| *i).collect();
    let read_rows = without(&out.batches, &ids);
    let answered = answered.borrow().clone();
    assert_eq!(out.stats.row_groups_answered, answered.len());

    let mut count = local.len() as u64 + answered.iter().map(|a| a.rows).sum::<u64>();
    count += read_rows.iter().map(|b| b.num_rows() as u64).sum::<u64>();
    let mut totals = vec![total_lo, total_hi];
    let mut scores = vec![score_lo, score_hi];
    for a in &answered {
        totals.extend([Rc::clone(&a.bounds[0].0), Rc::clone(&a.bounds[0].1)]);
        scores.extend([Rc::clone(&a.bounds[1].0), Rc::clone(&a.bounds[1].1)]);
    }
    totals.extend(read_rows.iter().map(|b| column(b, "total")));
    scores.extend(read_rows.iter().map(|b| column(b, "score")));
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
