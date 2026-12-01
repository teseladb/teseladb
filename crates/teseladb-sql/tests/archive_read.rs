//! The reading of the cold tier (025 FR-064, SC-010, T152): without `release` the archive is not read; with it, each
//! range unites its local documents with the files of the windows it released at or below the read's mark, each
//! taken only for the keys of its released span the scan asks for.
//!
//! A file read back gives the rows a local read gave for its documents (SC-010), only for the read's keys, with the
//! columns the table gained since from the documents; a damaged file fails with 347. Which documents a window holds
//! at the file's mark is the archive job's to keep (T149, T150); the local documents those windows hide are the
//! range's (`Archive::hides`, tested in `teseladb-range`).

mod archive_support;

use std::collections::HashMap;
use std::rc::Rc;

use archive_support as support;
use teseladb_columns::array::RecordBatch;
use teseladb_columns::compute::{concat_batches, sort_to_indices, take_record_batch};
use teseladb_columns::datatypes::SchemaRef;
use teseladb_keys::Hlc;
use teseladb_meta::archive::{ArchiveRule, ArchiveState, ManifestEntry};
use teseladb_range::archive::{Archive, FIRST, Released, Span};
use teseladb_sql::archive::file::{Expected, check_file};
use teseladb_sql::archive::{ArchiveError, ArchiveScan, FileRead, files_to_read};
use teseladb_sql::source::BatchDecoder;

fn mark(physical: u64) -> Hlc {
    Hlc { physical, logical: 0 }
}

fn span(start: &[u8], end: &[u8]) -> Span {
    (start.to_vec(), end.to_vec())
}

fn rule(release: bool) -> ArchiveRule {
    ArchiveRule { field: "createdAt".into(), after_seconds: 86_400, release }
}

fn entry(id: u64, at: u64) -> ManifestEntry {
    ManifestEntry {
        id,
        object: format!("prefix/cluster/7/1-{at}-{id}.parquet"),
        range: 1,
        mark: mark(at),
        schema_version: 3,
        bytes: 1000 + id,
        released: true,
        ..ManifestEntry::default()
    }
}

/// A range over keys `[a, z)` with two windows released: `[FIRST, 100)` at mark 10 and `[100, 200)` at mark 20.
fn released_range() -> (Archive, ArchiveState) {
    let collection = span(b"a", b"z");
    let archive = Archive::default().freeze(&collection, "createdAt", 300).expect("freeze");
    let released = |low, high, entry, at| Released {
        span: collection.clone(),
        low,
        high,
        entry,
        mark: mark(at),
        indexes_cleared: false,
    };
    let first = released(FIRST, 100, 1, 10);
    let second = released(100, 200, 2, 20);
    let archive = archive.release(&collection, first).expect("first window");
    let archive = archive.release(&collection, second).expect("second window");
    let mut manifest = ArchiveState { rule: Some(rule(true)), ..ArchiveState::default() };
    manifest.entries.insert(1, entry(1, 9));
    manifest.entries.insert(2, entry(2, 19));
    (archive, manifest)
}

#[test]
fn without_release_the_archive_is_a_copy_reads_never_touch() {
    let (archive, mut manifest) = released_range();
    manifest.rule = Some(rule(false));
    let files = files_to_read(Some(&rule(false)), &archive, &manifest, mark(99), &span(b"a", b"z"));
    assert_eq!(files, Ok(Vec::new()));
    assert_eq!(
        files_to_read(None, &archive, &manifest, mark(99), &span(b"a", b"z")),
        Ok(Vec::new())
    );
}

#[test]
fn a_read_takes_the_files_of_the_windows_released_at_or_below_its_mark() {
    let (archive, manifest) = released_range();
    let all = span(b"a", b"z");
    let before = files_to_read(Some(&rule(true)), &archive, &manifest, mark(9), &all).unwrap();
    assert!(before.is_empty(), "nothing released yet at mark 9");
    let between = files_to_read(Some(&rule(true)), &archive, &manifest, mark(10), &all).unwrap();
    assert_eq!(between.len(), 1, "the first window, released at the mark itself");
    let after = files_to_read(Some(&rule(true)), &archive, &manifest, mark(25), &all).unwrap();
    assert_eq!(
        after,
        vec![
            FileRead {
                entry: 1,
                object: "prefix/cluster/7/1-9-1.parquet".into(),
                keys: all.clone(),
                window: (FIRST, 100),
                file_mark: mark(9),
                schema_version: 3,
                bytes: 1001,
                rows: Some(0),
                checksum: None,
            },
            FileRead {
                entry: 2,
                object: "prefix/cluster/7/1-19-2.parquet".into(),
                keys: all,
                window: (100, 200),
                file_mark: mark(19),
                schema_version: 3,
                bytes: 1002,
                rows: Some(0),
                checksum: None,
            },
        ]
    );
}

/// FR-068: a cluster restored from a backup reads the original's objects. Its range has no cut and released nothing,
/// so the entries of the backup (`foreign`, written to be released) are read like its own, at any mark; a copy of the
/// original and an entry of its own the range has not released yet are not.
#[test]
fn a_restored_range_reads_the_released_entries_of_the_original_cluster() {
    let (_, mut manifest) = released_range();
    for e in manifest.entries.values_mut() {
        e.foreign = true;
        e.span = span(b"a", b"z");
        e.window = if e.id == 1 { (FIRST, 100) } else { (100, 200) };
    }
    let copy =
        ManifestEntry { released: false, foreign: true, span: span(b"a", b"z"), ..entry(3, 29) };
    manifest.entries.insert(3, copy);
    let own = ManifestEntry { span: span(b"a", b"z"), ..entry(4, 39) };
    manifest.entries.insert(4, own);
    let restored = Archive::default();
    let files =
        files_to_read(Some(&rule(true)), &restored, &manifest, mark(1), &span(b"m", b"")).unwrap();
    let taken: Vec<(u64, (i64, i64))> = files.iter().map(|f| (f.entry, f.window)).collect();
    assert_eq!(taken, vec![(1, (FIRST, 100)), (2, (100, 200))]);
    assert!(files.iter().all(|f| f.keys == span(b"m", b"z")), "{files:?}");
    // A range that released one of them itself takes it once.
    let collection = span(b"a", b"z");
    let frozen = Archive::default().freeze(&collection, "createdAt", 300).expect("freeze");
    let part = Released {
        span: collection.clone(),
        low: FIRST,
        high: 100,
        entry: 1,
        mark: mark(10),
        indexes_cleared: false,
    };
    let range = frozen.release(&collection, part).expect("release");
    let files = files_to_read(Some(&rule(true)), &range, &manifest, mark(25), &collection).unwrap();
    let taken: Vec<u64> = files.iter().map(|f| f.entry).collect();
    assert_eq!(taken, vec![1, 2]);
}

#[test]
fn each_file_is_taken_only_for_the_keys_the_scan_asks_for() {
    let (archive, manifest) = released_range();
    let files =
        files_to_read(Some(&rule(true)), &archive, &manifest, mark(25), &span(b"m", b"")).unwrap();
    assert!(files.iter().all(|file| file.keys == span(b"m", b"z")), "{files:?}");
    let outside =
        files_to_read(Some(&rule(true)), &archive, &manifest, mark(25), &span(b"z", b"")).unwrap();
    assert!(outside.is_empty(), "keys past the collection's");
}

/// The rows of the documents `ids` as a local read of the table gives them (SC-010's reference).
fn local_rows(schema: &SchemaRef, ids: impl IntoIterator<Item = i64>) -> RecordBatch {
    let mut decoder = BatchDecoder::new(Rc::clone(schema), None);
    for i in ids {
        decoder.push_row(&support::document(i)).unwrap();
    }
    decoder.finish().unwrap()
}

/// `batches` with their rows in the order of `_id`.
fn by_id(schema: &SchemaRef, batches: &[RecordBatch]) -> RecordBatch {
    let all = concat_batches(schema, batches).unwrap();
    let order = sort_to_indices(all.column(0).as_ref(), None, None).unwrap();
    take_record_batch(&all, &order).unwrap()
}

#[test]
fn the_rows_read_from_a_file_are_those_the_cluster_gave_for_its_window_at_the_files_mark() {
    let schema = support::table(true);
    let file = support::written(&schema, (0..300).rev(), 64, 16);
    let store = HashMap::from([("f1".to_owned(), file.bytes.clone())]);
    let scan = ArchiveScan::new(
        vec![support::read_of("f1", file.bytes.len(), (b"k", b"l"))],
        Rc::clone(&schema),
        None,
        None,
    );
    let run = support::run(scan, &store);
    assert_eq!(run.error, None);
    assert_eq!(
        by_id(&schema, &run.batches),
        local_rows(&schema, 0..300),
        "every row, every column"
    );
    assert_eq!(file.rows, 300);
    assert_eq!(check_file(&file.bytes, file.checksum), Ok(300));
}

/// Security review R54: a read by byte ranges cannot sum the documents, but it checks that the object's footer names
/// the checksum of its manifest entry before it gives any row; another file under the entry's name fails with 347
/// instead of giving its rows.
#[test]
fn a_ranged_read_of_an_object_that_is_not_its_manifest_entrys_file_fails_with_347() {
    let schema = support::table(true);
    let file = support::written(&schema, 0..300, 64, 16);
    let other = support::written(&schema, 1_000..1_010, 64, 16);
    let store = HashMap::from([
        ("f1".to_owned(), file.bytes.clone()),
        ("f2".to_owned(), other.bytes.clone()),
    ]);
    let read = |object: &str, bytes: usize| FileRead {
        checksum: Some(file.checksum),
        ..support::read_of(object, bytes, (b"k", b"l"))
    };
    let scan = |read: FileRead| ArchiveScan::new(vec![read], Rc::clone(&schema), None, None);

    let right = support::run(scan(read("f1", file.bytes.len())), &store);
    let swapped = support::run(scan(read("f2", other.bytes.len())), &store);

    assert_eq!(right.error, None);
    assert_eq!(support::ids(&right.batches), (0..300).collect::<Vec<_>>());
    let error = swapped.error.expect("another file under the entry's name fails");
    assert!(error.contains("not the file of its manifest entry"), "{error}");
    assert!(swapped.batches.is_empty(), "none of its rows");
}

#[test]
fn a_read_takes_from_a_file_only_the_rows_of_its_span_of_keys() {
    let schema = support::table(true);
    let file = support::written(&schema, 0..300, 50, 10);
    let store = HashMap::from([("f1".to_owned(), file.bytes.clone())]);
    let keys = (support::key(100), support::key(130));
    let scan = ArchiveScan::new(
        vec![support::read_of("f1", file.bytes.len(), (&keys.0, &keys.1))],
        Rc::clone(&schema),
        Some(&[0, 2]),
        None,
    );
    let run = support::run(scan, &store);
    assert_eq!(run.error, None);
    assert_eq!(support::ids(&run.batches), (100..130).collect::<Vec<_>>());
    assert!(run.batches.iter().all(|b| b.num_columns() == 2), "the asked columns alone");
}

#[test]
fn a_column_the_table_gained_after_the_file_was_written_comes_from_its_documents() {
    let old = support::table(false);
    let file = support::written(&old, 0..40, 1024, 1024);
    let store = HashMap::from([("f1".to_owned(), file.bytes.clone())]);
    let now = support::table(true);
    let scan = ArchiveScan::new(
        vec![support::read_of("f1", file.bytes.len(), (b"k", b"l"))],
        Rc::clone(&now),
        None,
        None,
    );
    let run = support::run(scan, &store);
    assert_eq!(run.error, None);
    assert_eq!(by_id(&now, &run.batches), local_rows(&now, 0..40));
}

#[test]
fn a_damaged_file_fails_the_read_with_347_and_the_check_of_the_job() {
    let schema = support::table(true);
    let file = support::written(&schema, 0..200, 1024, 1024);
    let mut damaged = file.bytes.clone();
    let middle = damaged.len() / 3;
    damaged[middle] ^= 0x55;
    let store = HashMap::from([("f1".to_owned(), damaged.clone())]);
    let scan = ArchiveScan::new(
        vec![support::read_of("f1", damaged.len(), (b"k", b"l"))],
        Rc::clone(&schema),
        None,
        None,
    );
    let run = support::run(scan, &store);
    let error = run.error.expect("a damaged page fails the read");
    assert!(error.contains("DataCorruptionDetected (347)"), "{error}");
    assert!(check_file(&damaged, file.checksum).is_err());
    assert!(matches!(
        check_file(&file.bytes, file.checksum ^ 1),
        Err(ArchiveError::Checksum { .. })
    ));
}

#[test]
fn a_store_that_does_not_answer_fails_the_read_as_retryable() {
    let schema = support::table(true);
    let scan = ArchiveScan::new(
        vec![support::read_of("gone", 4096, (b"k", b"l"))],
        Rc::clone(&schema),
        None,
        None,
    );
    let run = support::run(scan, &HashMap::new());
    let error = run.error.expect("no object");
    assert!(error.contains("RetryableError"), "{error}");
}

#[test]
fn a_released_window_without_its_manifest_entry_is_an_error_not_a_silent_gap() {
    let (archive, mut manifest) = released_range();
    manifest.entries.remove(&2);
    let read = files_to_read(Some(&rule(true)), &archive, &manifest, mark(25), &span(b"a", b"z"));
    assert_eq!(read, Err(ArchiveError::MissingEntry(2)));
}

#[test]
fn a_files_keys_and_documents_come_back_whole_in_key_order() {
    let schema = support::table(true);
    let file = support::written(&schema, (0..300).rev(), 64, 16);
    let expected = Expected { rows: file.rows, checksum: file.checksum };
    let rows = teseladb_sql::archive::file::key_rows(&file.bytes, expected).unwrap();
    let want: Vec<(Vec<u8>, Vec<u8>)> =
        (0..300).map(|i| (support::key(i), support::document(i))).collect();
    assert_eq!(rows, want);
    let mut damaged = file.bytes.clone();
    damaged.truncate(damaged.len() / 2);
    assert!(teseladb_sql::archive::file::key_rows(&damaged, expected).is_err());
}

/// contracts/archive.md, «Objetos»: the checksum of a file's documents (XXH64) is checked before
/// a read trusts its rows. A file whose pages all read but that is not the one its manifest entry
/// names (fewer rows, other documents) fails with a checksum error, never giving fewer rows.
#[test]
fn a_file_whose_rows_or_documents_are_not_its_manifest_entrys_fails_the_read() {
    let schema = support::table(true);
    let file = support::written(&schema, 0..300, 64, 16);
    let other = support::written(&schema, 0..299, 64, 16);
    let read = teseladb_sql::archive::file::key_rows;
    let entry = Expected { rows: file.rows, checksum: file.checksum };
    // The manifest names 300 rows; the object holds 299 (a row group lost, an older object).
    assert!(
        matches!(read(&other.bytes, entry), Err(ArchiveError::File(why)) if why.contains("rows"))
    );
    // Same rows, other checksum in the manifest: the documents are not the ones written.
    let wrong = Expected { rows: file.rows, checksum: file.checksum ^ 1 };
    assert_eq!(
        read(&file.bytes, wrong),
        Err(ArchiveError::Checksum { expected: file.checksum ^ 1, found: file.checksum })
    );
}

/// contracts/archive.md, «Lecturas»: a read by `_id` without a local document takes only the
/// files whose Bloom filter admits it. The filter is on `_key` (each row's key in its range: the
/// `_id` encoded as the collection lays its keys out), read with the footer by ranges, without
/// the rest of the file.
#[test]
fn a_files_bloom_filter_on_its_keys_rules_out_a_key_it_does_not_hold() {
    let schema = support::table(true);
    let file = support::written(&schema, 0..300, 64, 16);
    let len = file.bytes.len() as u64;
    // Whether the file may hold `key`, and the bytes the question read.
    let asks = |key: &[u8]| {
        let mut read = 0_u64;
        let mut fetch = |r: std::ops::Range<u64>| {
            read += r.end - r.start;
            Ok::<_, ArchiveError>(file.bytes[r.start as usize..r.end as usize].to_vec())
        };
        let may = teseladb_sql::archive::file::may_hold_key(len, key, &mut fetch).unwrap();
        (may, read)
    };
    for i in [0, 150, 299] {
        assert!(asks(&support::key(i)).0, "key {i} is in the file");
    }
    let absent = (1_000..1_200).filter(|&i| !asks(&support::key(i)).0).count();
    assert!(absent >= 170, "the filter rules out the keys it does not hold: {absent} of 200");
    let (_, read) = asks(&support::key(5_000));
    assert!(read < len, "only the footer and the filters are read: {read} of {len} bytes");
    let mut broken = |_: std::ops::Range<u64>| Err(ArchiveError::File("down".into()));
    assert!(teseladb_sql::archive::file::may_hold_key(len, &support::key(1), &mut broken).is_err());
}

#[test]
fn plain_files_of_as_many_rows_with_values_of_the_same_widths_have_one_length() {
    use teseladb_sql::archive::file::{FileLayout, write_file_plain};
    let schema = support::table(true);
    let layout = FileLayout { row_group_rows: 16, page_rows: 4 };
    let plain = |ids: std::ops::Range<i64>| {
        write_file_plain(&schema, &support::header(), support::rows(ids), layout).unwrap()
    };
    // Other ids, dates, totals and keys, each of the same width as the first file's.
    let (first, second) = (plain(100..140), plain(500..540));

    assert_eq!(first.bytes.len(), second.bytes.len());
    assert_ne!(first.checksum, second.checksum);
    // Each reads as any other file, against its own checksum.
    assert_eq!(check_file(&first.bytes, first.checksum).unwrap(), first.rows);
    assert_eq!(check_file(&second.bytes, second.checksum).unwrap(), second.rows);
    // The compressed file of the same rows holds the same documents.
    let compressed = support::written(&schema, 100..140, 16, 4);
    assert_eq!(compressed.checksum, first.checksum, "the same documents");
}
