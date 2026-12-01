//! The least and the greatest value of a column in a row group of an archived file from the file's statistics (025,
//! `min` and `max` from the archive): the same as those of the row group's rows read back, and none where the
//! statistics are not exact for the type.

mod archive_support;

use archive_support::{table, written};
use teseladb_columns::array::{
    Array, ArrayRef, Int64Array, StringArray, TimestampMillisecondArray,
};
use teseladb_columns::compute::{max, max_string, min, min_string};
use teseladb_parquet::bytes::Bytes;
use teseladb_parquet::format::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use teseladb_sql::archive::bounds::row_group_min_max;

/// The oracle: the least and greatest value of column `field` of row group `group` of the file, read back.
fn read_back(bytes: &[u8], group: usize, field: &str) -> (ArrayRef, ArrayRef) {
    let builder = ParquetRecordBatchReaderBuilder::try_new(Bytes::from(bytes.to_vec()))
        .unwrap()
        .with_row_groups(vec![group]);
    let batches: Vec<_> = builder.build().unwrap().map(Result::unwrap).collect();
    let schema = batches[0].schema();
    let all = teseladb_columns::compute::concat_batches(&schema, &batches).unwrap();
    let column = all.column_by_name(field).unwrap();
    let any = column.as_any();
    if let Some(a) = any.downcast_ref::<Int64Array>() {
        return (
            std::rc::Rc::new(Int64Array::from(vec![min(a)])),
            std::rc::Rc::new(Int64Array::from(vec![max(a)])),
        );
    }
    if let Some(a) = any.downcast_ref::<TimestampMillisecondArray>() {
        return (
            std::rc::Rc::new(TimestampMillisecondArray::from(vec![min(a)])),
            std::rc::Rc::new(TimestampMillisecondArray::from(vec![max(a)])),
        );
    }
    let a = any.downcast_ref::<StringArray>().expect("an integer, date or text column");
    (
        std::rc::Rc::new(StringArray::from(vec![min_string(a)])),
        std::rc::Rc::new(StringArray::from(vec![max_string(a)])),
    )
}

#[test]
fn the_bounds_of_a_row_group_from_the_statistics_are_those_of_its_rows() {
    let schema = table(true);
    let file = written(&schema, 0..100, 30, 10);
    let builder =
        ParquetRecordBatchReaderBuilder::try_new(Bytes::from(file.bytes.clone())).unwrap();
    let metadata = builder.metadata();
    let file_schema = builder.schema();
    assert!(metadata.num_row_groups() > 1, "several row groups");
    for group in 0..metadata.num_row_groups() {
        for field in ["total", "createdAt", "country", "_id"] {
            let (lo, hi) = row_group_min_max(metadata, file_schema, group, field)
                .unwrap_or_else(|| panic!("{field} of group {group}"));
            let (want_lo, want_hi) = read_back(&file.bytes, group, field);
            assert_eq!(lo.to_data(), want_lo.to_data(), "{field} of group {group}");
            assert_eq!(hi.to_data(), want_hi.to_data(), "{field} of group {group}");
        }
    }
    // The documents as BSON and the keys: no column the statement reads by its type; a group past the file's.
    assert!(row_group_min_max(metadata, file_schema, 0, "_doc").is_none());
    assert!(row_group_min_max(metadata, file_schema, metadata.num_row_groups(), "total").is_none());
    assert!(row_group_min_max(metadata, file_schema, 0, "absent").is_none());
}

/// 025 T240: a row group is answered from its statistics only when the read takes all its keys and the local part
/// holds none of them again; otherwise the step that refuses it says why.
#[test]
fn a_row_group_is_answered_whole_only_inside_the_read_and_without_a_key_held_again() {
    use archive_support::{key, read_of};
    use teseladb_sql::archive::bounds::{Unanswered, group_answer, group_unanswered};

    let schema = table(true);
    let file = written(&schema, 0..100, 30, 10);
    let builder =
        ParquetRecordBatchReaderBuilder::try_new(Bytes::from(file.bytes.clone())).unwrap();
    let (metadata, file_schema) = (builder.metadata(), builder.schema());
    let columns = vec!["total".to_owned()];
    let all = read_of("o", file.bytes.len(), (b"k", b""));
    // Group 0 holds the keys of documents 0 to 29: a key held again past them leaves it whole.
    let later = vec![key(50)];
    let answer = group_answer(metadata, file_schema, 0, &all, &columns, &later).expect("whole");
    assert_eq!((answer.group, answer.rows, answer.bounds.len()), (0, 30, 1));
    assert_eq!(group_unanswered(metadata, file_schema, 0, &all, &columns, &later), None);
    // A key held again inside it sends it to be read.
    let inside = vec![key(10)];
    assert!(group_answer(metadata, file_schema, 0, &all, &columns, &inside).is_none());
    assert_eq!(
        group_unanswered(metadata, file_schema, 0, &all, &columns, &inside),
        Some(Unanswered::Keys)
    );
    // A read that starts inside it, or a group past the file's.
    let from_40 = read_of("o", file.bytes.len(), (&key(40), b""));
    assert_eq!(
        group_unanswered(metadata, file_schema, 0, &from_40, &columns, &[]),
        Some(Unanswered::Span)
    );
    let past = metadata.num_row_groups();
    assert!(group_answer(metadata, file_schema, past, &all, &columns, &[]).is_none());
    assert_eq!(
        group_unanswered(metadata, file_schema, past, &all, &columns, &[]),
        Some(Unanswered::KeyStatistics)
    );
    // A column whose bounds are not exact for its type: the documents.
    let documents = vec!["_doc".to_owned()];
    assert_eq!(
        group_unanswered(metadata, file_schema, 0, &all, &documents, &[]),
        Some(Unanswered::Inexact)
    );
}

#[test]
fn the_states_of_an_answer_without_a_column_its_aggregates_name_are_refused() {
    use teseladb_sql::archive::bounds::{GroupAnswer, group_states};
    use teseladb_sqlexec::statistics::{ArchiveShape, Bound};

    let answer = GroupAnswer { group: 0, rows: 3, bounds: Vec::new() };
    let shape = ArchiveShape::Bounds(vec![Bound { column: "total".into(), greatest: true }]);
    let error = group_states(&table(true), &shape, &answer).unwrap_err();
    assert!(error.to_string().contains("without a column"), "{error}");
}
