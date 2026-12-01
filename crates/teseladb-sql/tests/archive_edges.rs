//! The cold tier at the edges of its rules (025 FR-061, FR-064, FR-065, FR-067): the keys a read takes when the
//! collection or the scan has no end, the windows the entries leave uncovered, a release after the first, documents
//! whose field is not where a date would be, every comparison of the manifest's bounds, and files that are not the
//! archive's.

mod archive_support;

use std::rc::Rc;

use teseladb_bson::{Document, Value};
use teseladb_columns::array::{Int64Array, RecordBatch};
use teseladb_columns::datatypes::{DataType, Field, Schema};
use teseladb_keys::Hlc;
use teseladb_meta::archive::{ArchiveRule, ArchiveState, ManifestEntry};
use teseladb_parquet::format::arrow::ArrowWriter;
use teseladb_range::archive::{Archive, FIRST, Released, Span};
use teseladb_sql::archive::file::{Expected, check_file, key_rows, may_hold_key};
use teseladb_sql::archive::job::{
    DAY_MS, GARBAGE_AGE_MS, Next, PassInput, cut, garbage, in_window, next_step, split_files,
};
use teseladb_sql::archive::{ArchiveError, Bounds, files_to_read, prune};

fn span(start: &[u8], end: &[u8]) -> Span {
    (start.to_vec(), end.to_vec())
}

fn mark(physical: u64) -> Hlc {
    Hlc { physical, logical: 0 }
}

fn rule(release: bool) -> ArchiveRule {
    ArchiveRule { field: "createdAt".into(), after_seconds: 10 * 86_400, release }
}

fn entry(id: u64, span: Span, window: (i64, i64), released: bool) -> ManifestEntry {
    ManifestEntry {
        id,
        object: format!("p/{id}.parquet"),
        range: 1,
        span,
        window,
        released,
        ..ManifestEntry::default()
    }
}

fn manifest(entries: Vec<ManifestEntry>) -> ArchiveState {
    let mut state = ArchiveState::default();
    for e in entries {
        state.next_entry = state.next_entry.max(e.id + 1);
        state.entries.insert(e.id, e);
    }
    state
}

fn released(collection: &Span, low: i64, high: i64, entry: u64) -> Released {
    Released { span: collection.clone(), low, high, entry, mark: mark(5), indexes_cleared: true }
}

/// A range over `collection` that released `[FIRST, 100)` as entry 1.
fn released_once(collection: &Span) -> (Archive, ArchiveState) {
    let frozen = Archive::default().freeze(collection, "createdAt", 300).expect("freeze");
    let range = frozen.release(collection, released(collection, FIRST, 100, 1)).expect("release");
    (range, manifest(vec![entry(1, collection.clone(), (FIRST, 100), true)]))
}

fn keys_read(range: &Archive, manifest: &ArchiveState, scan: &Span) -> Vec<Span> {
    files_to_read(Some(&rule(true)), range, manifest, mark(10), scan)
        .expect("the files of the read")
        .into_iter()
        .map(|f| f.keys)
        .collect()
}

#[test]
fn a_read_clips_the_keys_of_each_file_whether_or_not_they_have_an_end() {
    let closed = span(b"a", b"z");
    let (range, manifest) = released_once(&closed);
    assert_eq!(keys_read(&range, &manifest, &span(b"b", b"m")), [span(b"b", b"m")]);
    assert_eq!(keys_read(&range, &manifest, &span(b"b", b"zz")), [span(b"b", b"z")]);
    let open = span(b"a", b"");
    let (range, manifest) = released_once(&open);
    assert_eq!(keys_read(&range, &manifest, &span(b"a", b"")), [span(b"a", b"")]);
    assert_eq!(keys_read(&range, &manifest, &span(b"c", b"m")), [span(b"c", b"m")]);
    assert!(
        keys_read(&range, &manifest, &span(b"", b"a")).is_empty(),
        "keys before the collection's"
    );
}

#[test]
fn an_entry_of_a_restored_backup_outside_the_scan_is_not_read() {
    let mut restored =
        ManifestEntry { foreign: true, ..entry(7, span(b"a", b"c"), (FIRST, 100), true) };
    restored.object = "original/7.parquet".into();
    let manifest = manifest(vec![restored]);
    let files =
        files_to_read(Some(&rule(true)), &Archive::default(), &manifest, mark(1), &span(b"x", b""));
    assert_eq!(files, Ok(Vec::new()));
}

#[test]
fn every_archive_error_says_what_it_is() {
    assert_eq!(ArchiveError::MissingEntry(4).to_string(), "the manifest has no entry 4");
    assert_eq!(ArchiveError::File("short".into()).to_string(), "an archive file: short");
    assert_eq!(
        ArchiveError::Checksum { expected: 1, found: 2 }.to_string(),
        "an archive file holds documents of checksum 2, not 1"
    );
    let as_error: &dyn std::error::Error = &ArchiveError::MissingEntry(4);
    assert!(as_error.source().is_none());
}

/// Day 100 at noon.
const NOW: i64 = 100 * DAY_MS + DAY_MS / 2;

fn pass<'a>(
    rule: &'a ArchiveRule,
    manifest: &'a ArchiveState,
    range: &'a Archive,
) -> PassInput<'a> {
    PassInput {
        rule,
        manifest,
        range,
        span: span(b"c", b"d"),
        now_ms: NOW,
        range_reads_archive_commands: true,
        has_indexes: false,
    }
}

#[test]
fn a_rule_older_than_any_date_cuts_at_the_start_of_a_day_long_ago() {
    let at = cut(NOW, u64::MAX);
    assert!(at < 0, "{at}");
    assert_eq!(at.rem_euclid(DAY_MS), 0);
}

#[test]
fn a_copy_archives_from_the_end_of_the_entries_that_cover_without_a_gap() {
    let collection = span(b"c", b"d");
    let copy = rule(false);
    let range = Archive::default();
    let gap = manifest(vec![
        entry(1, collection.clone(), (FIRST, 50 * DAY_MS), false),
        entry(2, collection.clone(), (60 * DAY_MS, 70 * DAY_MS), false),
        entry(3, span(b"x", b"y"), (50 * DAY_MS, 90 * DAY_MS), false),
    ]);
    assert_eq!(
        next_step(&pass(&copy, &gap, &range)),
        Next::Archive { window: (50 * DAY_MS, 90 * DAY_MS) }
    );
    let overlapping = manifest(vec![
        entry(1, collection.clone(), (FIRST, 50 * DAY_MS), false),
        entry(2, collection, (40 * DAY_MS, 80 * DAY_MS), false),
    ]);
    assert_eq!(
        next_step(&pass(&copy, &overlapping, &range)),
        Next::Archive { window: (80 * DAY_MS, 90 * DAY_MS) }
    );
}

#[test]
fn a_release_after_the_first_starts_at_its_own_window() {
    let collection = span(b"c", b"d");
    let release = rule(true);
    let frozen = Archive::default().freeze(&collection, "createdAt", 90 * DAY_MS).unwrap();
    let range = frozen.release(&collection, released(&collection, FIRST, 50 * DAY_MS, 1)).unwrap();
    let entries = manifest(vec![
        entry(1, collection.clone(), (FIRST, 50 * DAY_MS), true),
        entry(2, collection, (50 * DAY_MS, 90 * DAY_MS), true),
    ]);
    assert_eq!(
        next_step(&pass(&release, &entries, &range)),
        Next::Release { entry: 2, window: (50 * DAY_MS, 90 * DAY_MS), no_indexes: true }
    );
}

#[test]
fn a_field_that_is_not_a_date_at_the_end_of_its_path_keeps_the_document_local() {
    let window = (0, 100 * DAY_MS);
    let doc = Document::new()
        .with("meta", Document::new().with("at", Value::DateTime(DAY_MS)))
        .with("flat", 5)
        .to_bytes()
        .unwrap();
    assert!(in_window(&doc, "meta.at", window));
    assert!(!in_window(&doc, "meta", window), "the path ends at a document");
    assert!(!in_window(&doc, "flat.at", window), "the path goes through a number");
    assert!(!in_window(&doc, "meta.at.more", window), "the path goes past the date");
    assert!(!in_window(b"not a document", "meta.at", window));
}

#[test]
fn a_document_larger_than_a_file_is_a_file_alone_and_garbage_waits_a_whole_hour() {
    assert_eq!(split_files(&[200, 10, 300], 100), vec![0..1, 1..2, 2..3]);
    let none = ArchiveState::default();
    let listed =
        vec![("a".to_owned(), NOW - GARBAGE_AGE_MS), ("b".to_owned(), NOW - GARBAGE_AGE_MS + 1)];
    assert_eq!(garbage(&listed, &none, NOW), vec!["a".to_owned()]);
}

fn bounds(min: Document, max: Document) -> Bounds {
    Bounds::from_entry(&min.to_bytes().unwrap(), &max.to_bytes().unwrap())
}

fn condition(field: &str, op: &str, value: impl Into<Value>) -> Document {
    Document::new().with(field, Document::new().with(op, value.into()))
}

#[test]
fn bounds_of_every_comparable_type_rule_a_file_out() {
    let oid = |b: u8| Value::ObjectId([b; 12]);
    let ids = bounds(Document::new().with("_id", oid(1)), Document::new().with("_id", oid(3)));
    assert!(!prune(&condition("_id", "$gt", oid(5)), &ids));
    assert!(prune(&condition("_id", "$eq", oid(2)), &ids));
    let flags = bounds(
        Document::new().with("f", Value::Boolean(false)),
        Document::new().with("f", Value::Boolean(false)),
    );
    assert!(!prune(&condition("f", "$eq", Value::Boolean(true)), &flags));
    let big = 1_i64 << 60;
    let longs = bounds(Document::new().with("n", big), Document::new().with("n", big + 10));
    assert!(!prune(&condition("n", "$lt", big), &longs), "64-bit integers compare exactly");
    let ints = bounds(
        Document::new().with("n", Value::Int32(1)),
        Document::new().with("n", Value::Int32(3)),
    );
    assert!(!prune(&condition("n", "$gte", 3.5), &ints));
    assert!(prune(&condition("n", "$ne", Value::Int32(2)), &ints), "other values are in the file");
    assert!(prune(&condition("n", "$foo", 9), &ints), "an operator the bounds say nothing of");
}

#[test]
fn and_and_or_with_parts_that_are_not_conditions_keep_the_file() {
    let file = bounds(Document::new().with("n", 10_i64), Document::new().with("n", 20_i64));
    let out = Value::Document(condition("n", "$gt", 50_i64));
    let kept = Value::Document(condition("n", "$gt", 15_i64));
    let and = |parts: Vec<Value>| Document::new().with("$and", Value::Array(parts));
    let or = |parts: Vec<Value>| Document::new().with("$or", Value::Array(parts));
    assert!(prune(&and(vec![Value::Int32(5)]), &file), "a part that is not a document");
    assert!(!prune(&and(vec![kept.clone(), out.clone()]), &file));
    assert!(!prune(&or(vec![out.clone(), out.clone()]), &file));
    assert!(prune(&or(vec![out.clone(), Value::Int32(5)]), &file));
    assert!(prune(&or(vec![out, kept]), &file));
    assert!(
        prune(&Document::new().with("n", 50_i64), &file),
        "a field equal to a value, not a condition"
    );
    assert!(prune(&Document::new().with("$and", 5), &file), "an $and that is not a list");
    let unread = Bounds::from_entry(b"not a document", b"");
    assert_eq!(unread, Bounds::default());
    assert!(prune(&condition("n", "$gt", 50_i64), &unread));
}

/// A file of the format without the archive's columns or metadata: one column `n` of three rows.
fn foreign_file() -> Vec<u8> {
    let schema = Rc::new(Schema::new(vec![Field::new("n", DataType::Int64, false)]));
    let batch = RecordBatch::try_new(
        Rc::clone(&schema),
        vec![Rc::new(Int64Array::from(vec![1_i64, 2, 3]))],
    )
    .expect("a batch");
    let mut bytes = Vec::new();
    let mut writer = ArrowWriter::try_new(&mut bytes, schema, None).expect("a writer");
    writer.write(&batch).expect("written");
    writer.close().expect("closed");
    bytes
}

#[test]
fn bytes_that_are_not_a_file_of_the_format_fail_as_a_file_error() {
    assert!(matches!(check_file(b"not parquet", 0), Err(ArchiveError::File(_))));
    assert!(matches!(
        key_rows(b"not parquet", Expected { rows: 0, checksum: 0 }),
        Err(ArchiveError::File(_))
    ));
    let mut fetch =
        |r: std::ops::Range<u64>| Ok::<_, ArchiveError>(vec![0; (r.end - r.start) as usize]);
    assert!(matches!(may_hold_key(64, b"k", &mut fetch), Err(ArchiveError::File(_))));
}

/// A file of the format with `columns` and the archive's checksum `checksum` in its metadata.
fn file_with(columns: Vec<(&str, teseladb_columns::array::ArrayRef)>, checksum: u64) -> Vec<u8> {
    use teseladb_parquet::format::file::metadata::KeyValue;
    use teseladb_parquet::format::file::properties::WriterProperties;
    use teseladb_sql::archive::file::META_CHECKSUM;
    let batch = RecordBatch::try_from_iter(columns).expect("a batch");
    let props = WriterProperties::builder()
        .set_key_value_metadata(Some(vec![KeyValue::new(
            META_CHECKSUM.to_owned(),
            checksum.to_string(),
        )]))
        .build();
    let mut bytes = Vec::new();
    let mut writer =
        ArrowWriter::try_new(&mut bytes, batch.schema(), Some(props)).expect("a writer");
    writer.write(&batch).expect("written");
    writer.close().expect("closed");
    bytes
}

fn binaries(values: Vec<Option<&[u8]>>) -> teseladb_columns::array::ArrayRef {
    Rc::new(teseladb_columns::array::BinaryArray::from(values))
}

#[test]
fn a_file_with_the_checksum_but_not_the_keys_or_documents_of_the_archive_fails() {
    let numbers: teseladb_columns::array::ArrayRef = Rc::new(Int64Array::from(vec![1_i64, 2, 3]));
    let err = check_file(&file_with(vec![("n", numbers)], 0), 0).expect_err("no documents");
    assert!(err.to_string().contains("no documents"), "{err}");
    let docs_only = file_with(vec![("_doc", binaries(vec![Some(b"a".as_slice())]))], 0);
    let err = key_rows(&docs_only, Expected { rows: 1, checksum: 0 }).expect_err("no keys");
    assert!(err.to_string().contains("no column _key"), "{err}");
    // A row without its key.
    let keyless = file_with(
        vec![
            ("_key", binaries(vec![Some(b"k1".as_slice()), None])),
            ("_doc", binaries(vec![Some(b"a".as_slice()), Some(b"b".as_slice())])),
        ],
        0,
    );
    let err = key_rows(&keyless, Expected { rows: 2, checksum: 0 }).expect_err("a row without key");
    assert!(err.to_string().contains("without its key"), "{err}");
}

#[test]
fn a_file_whose_documents_are_not_those_its_metadata_sums_fails_its_checksum() {
    let file = file_with(
        vec![
            ("_key", binaries(vec![Some(b"k1".as_slice())])),
            ("_doc", binaries(vec![Some(b"a".as_slice())])),
        ],
        7,
    );
    // The documents sum to another number than the metadata's 7, whatever the entry expects.
    let found = teseladb_sql::archive::file::checksum([b"a".as_slice()]);
    assert_ne!(found, 7);
    assert!(matches!(
        check_file(&file, found),
        Err(ArchiveError::Checksum { expected, found: got }) if expected == found && got == found
    ));
    assert!(matches!(
        key_rows(&file, Expected { rows: 1, checksum: found }),
        Err(ArchiveError::Checksum { .. })
    ));
}

#[test]
fn a_file_without_the_archive_s_checksum_or_keys_is_told_apart() {
    let file = foreign_file();
    let err = check_file(&file, 0).expect_err("no checksum");
    assert!(err.to_string().contains("no checksum"), "{err}");
    let mut fetch = |r: std::ops::Range<u64>| {
        Ok::<_, ArchiveError>(file[r.start as usize..r.end as usize].to_vec())
    };
    assert_eq!(
        may_hold_key(file.len() as u64, b"k", &mut fetch),
        Ok(true),
        "a file without a key column may hold any key"
    );
}

/// The error a scan of `bytes` as object `o` of `table`, for the columns `projection`, ends with.
fn scan_error(bytes: Vec<u8>, table: Schema, projection: &[usize]) -> String {
    use archive_support::{read_of, run};
    use teseladb_sql::archive::ArchiveScan;
    let read = read_of("o", bytes.len(), (b"", b""));
    let store = std::collections::HashMap::from([("o".to_owned(), bytes)]);
    let scan = ArchiveScan::new(vec![read], Rc::new(table), Some(projection), None);
    run(scan, &store).error.expect("the scan fails")
}

fn ids(values: Vec<i64>) -> teseladb_columns::array::ArrayRef {
    Rc::new(Int64Array::from(values))
}

fn document_bytes(total: i64) -> Vec<u8> {
    Document::new().with("total", total).to_bytes().unwrap()
}

fn table_of(fields: Vec<(&str, DataType, bool)>) -> Schema {
    Schema::new(
        fields
            .into_iter()
            .map(|(name, t, nullable)| Field::new(name, t, nullable))
            .collect::<Vec<_>>(),
    )
}

#[test]
fn a_scan_of_a_file_without_the_archive_s_keys_or_documents_fails_as_corrupt() {
    let doc = document_bytes(5);
    // No `_key`: the rows cannot be cut to the read's keys.
    let keyless =
        file_with(vec![("_id", ids(vec![1])), ("_doc", binaries(vec![Some(doc.as_slice())]))], 0);
    let table = || {
        table_of(vec![
            ("_id", DataType::Int64, true),
            ("total", DataType::Int64, true),
            ("_doc", DataType::Binary, false),
        ])
    };
    let error = scan_error(keyless, table(), &[0]);
    assert!(error.contains("without the keys of its rows"), "{error}");
    // No `_doc`, and a column the file lacks, which only the documents give.
    let docless =
        file_with(vec![("_key", binaries(vec![Some(b"k".as_slice())])), ("_id", ids(vec![1]))], 0);
    let error = scan_error(docless, table(), &[0, 1]);
    assert!(error.contains("without its documents"), "{error}");
}

#[test]
fn a_scan_of_a_row_whose_document_is_missing_or_not_bson_fails_as_corrupt() {
    let table =
        || table_of(vec![("_id", DataType::Int64, true), ("_doc", DataType::Binary, false)]);
    let key = || binaries(vec![Some(b"k".as_slice())]);
    let missing = file_with(vec![("_key", key()), ("_doc", binaries(vec![None]))], 0);
    let error = scan_error(missing, table(), &[0]);
    assert!(error.contains("a row without its document"), "{error}");
    let garbage =
        file_with(vec![("_key", key()), ("_doc", binaries(vec![Some(b"xx".as_slice())]))], 0);
    let error = scan_error(garbage, table(), &[0]);
    assert!(error.contains("not BSON"), "{error}");
}

#[test]
fn documents_without_a_value_for_a_column_that_holds_no_null_fail_the_scan() {
    // `_id` comes from the documents, which have none, into a column that may not be NULL.
    let doc = document_bytes(5);
    let file = file_with(
        vec![
            ("_key", binaries(vec![Some(b"k".as_slice())])),
            ("_doc", binaries(vec![Some(doc.as_slice())])),
        ],
        0,
    );
    let table = table_of(vec![("_id", DataType::Int64, false), ("_doc", DataType::Binary, false)]);
    let error = scan_error(file, table, &[0]);
    assert!(error.contains("do not make a batch"), "{error}");
}

/// A valid file of the archive whose bytes `corrupt` changes.
fn corrupted(corrupt: impl Fn(&mut Vec<u8>)) -> Vec<u8> {
    let mut bytes = archive_support::written(&archive_support::table(true), 0..20, 10, 5).bytes;
    corrupt(&mut bytes);
    bytes
}

#[test]
fn a_file_whose_magic_footer_length_or_metadata_is_corrupt_fails_every_read() {
    let wrecks: [(&str, Vec<u8>); 3] = [
        (
            "magic",
            corrupted(|b| {
                let end = b.len();
                b[end - 4..].copy_from_slice(b"XXXX");
            }),
        ),
        (
            "footer length",
            corrupted(|b| {
                let end = b.len();
                b[end - 8..end - 4].copy_from_slice(&u32::MAX.to_le_bytes());
            }),
        ),
        (
            "metadata",
            corrupted(|b| {
                let end = b.len();
                let len = u32::from_le_bytes(b[end - 8..end - 4].try_into().unwrap()) as usize;
                let start = end - 8 - len;
                b[start..end - 8].fill(0xff);
            }),
        ),
    ];
    let table = archive_support::table(true);
    for (what, bytes) in wrecks {
        assert!(matches!(check_file(&bytes, 0), Err(ArchiveError::File(_))), "{what}");
        assert!(
            matches!(
                key_rows(&bytes, Expected { rows: 20, checksum: 0 }),
                Err(ArchiveError::File(_))
            ),
            "{what}"
        );
        let mut fetch = |r: std::ops::Range<u64>| {
            let end = (r.end as usize).min(bytes.len());
            Ok::<_, ArchiveError>(bytes[(r.start as usize).min(end)..end].to_vec())
        };
        assert!(may_hold_key(bytes.len() as u64, b"k", &mut fetch).is_err(), "{what}");
        let error = scan_error(bytes.clone(), table.as_ref().clone(), &[0]);
        assert!(error.contains("does not read"), "{what}: {error}");
    }
}

#[test]
fn a_file_that_is_not_the_one_its_manifest_entry_names_is_not_read() {
    use archive_support::{read_of, run};
    use teseladb_sql::archive::{ArchiveScan, FileRead};
    let file = archive_support::written(&archive_support::table(true), 0..20, 10, 5);
    let read = FileRead {
        checksum: Some(file.checksum.wrapping_add(1)),
        ..read_of("o", file.bytes.len(), (b"", b""))
    };
    let store = std::collections::HashMap::from([("o".to_owned(), file.bytes)]);
    let scan = ArchiveScan::new(vec![read], archive_support::table(true), Some(&[0]), None);
    let error = run(scan, &store).error.expect("refused");
    assert!(error.contains("not the file of its manifest entry"), "{error}");
}
