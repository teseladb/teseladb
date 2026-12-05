//! A vector column filled from the documents (026 FR-050): each BSON vector or array of numbers is written straight
//! into the column's buffer of Float32, with no value of its own for each row. A value of another length or of
//! another type is NULL and counts as a value that did not fit.

// The counting allocator wraps the system's, as in `decode_allocations.rs`.
#![allow(unsafe_code)]

mod archive_support;

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

use archive_support::{header, key, read_of, run};
use teseladb_bson::{Document, Value};
use teseladb_columns::array::{Array, AsArray, RecordBatch};
use teseladb_columns::compute::concat_batches;
use teseladb_columns::datatypes::{DataType, Field, Float32Type, Schema, SchemaRef};
use teseladb_sql::archive::ArchiveScan;
use teseladb_sql::archive::file::{ArchiveRow, FileLayout, write_file};
use teseladb_sql::catalog::TableName;
use teseladb_sql::schema::{Source, SqlSchema};
use teseladb_sql::source::{BatchDecoder, CollectionSource, TableKind, scan_request};
use teseladb_sql::types::{variable_vector_type, vector_type};

struct Counting;

thread_local! {
    static ALLOCATIONS: Cell<u64> = const { Cell::new(0) };
}

// SAFETY: every call goes to the system allocator unchanged; the count is a thread-local cell that allocates
// nothing.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.with(|c| c.set(c.get() + 1));
        // SAFETY: the caller's contract, passed on.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the caller's contract, passed on.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        ALLOCATIONS.with(|c| c.set(c.get() + 1));
        // SAFETY: the caller's contract, passed on.
        unsafe { System.realloc(ptr, layout, size) }
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

fn allocations() -> u64 {
    ALLOCATIONS.with(Cell::get)
}

fn schema() -> SchemaRef {
    Rc::new(Schema::new(vec![
        Field::new("fixed", vector_type(3), true),
        Field::new("variable", variable_vector_type(), true),
    ]))
}

fn float32(components: &[f32]) -> Value {
    let mut bytes = vec![0x27, 0];
    components.iter().for_each(|c| bytes.extend_from_slice(&c.to_le_bytes()));
    Value::Binary { subtype: 9, bytes }
}

fn numbers(values: &[i32]) -> Value {
    Value::Array(values.iter().map(|v| Value::Int32(*v)).collect())
}

fn document(fixed: Option<Value>, variable: Option<Value>) -> Vec<u8> {
    let mut document = Document::new().with("_id", 1_i64);
    if let Some(fixed) = fixed {
        document = document.with("fixed", fixed);
    }
    if let Some(variable) = variable {
        document = document.with("variable", variable);
    }
    document.to_bytes().expect("a document")
}

/// The rows of a vector column: each vector's components, or `None` for NULL.
fn rows(batch: &RecordBatch, column: usize) -> Vec<Option<Vec<f32>>> {
    let array = batch.column(column);
    (0..array.len())
        .map(|row| {
            if array.is_null(row) {
                return None;
            }
            let value = match array.data_type() {
                DataType::FixedSizeList(..) => array.as_fixed_size_list().value(row),
                _ => array.as_list::<i32>().value(row),
            };
            Some(value.as_primitive::<Float32Type>().values().to_vec())
        })
        .collect()
}

#[test]
fn each_document_fills_its_vector_or_is_null() {
    let mut decoder = BatchDecoder::new(schema(), None);
    let documents = [
        document(Some(float32(&[1.0, 2.0, 3.0])), Some(float32(&[1.0]))),
        document(Some(numbers(&[4, 5, 6])), Some(numbers(&[1, 2, 3, 4]))),
        document(Some(Value::Binary { subtype: 9, bytes: vec![0x03, 0, 1, 0xff, 2] }), None),
        document(Some(float32(&[1.0, 2.0])), Some(Value::String("[1]".into()))),
        document(Some(Value::String("[1, 2, 3]".into())), Some(Value::Null)),
        document(None, Some(float32(&[]))),
    ];
    for bytes in &documents {
        decoder.push_stored_row(bytes).expect("a document");
    }
    // The vector of two components in a column of three, and the two texts, did not fit.
    assert_eq!(decoder.mismatches(), 3);
    let batch = decoder.finish().expect("a batch");
    assert_eq!(
        rows(&batch, 0),
        vec![
            Some(vec![1.0, 2.0, 3.0]),
            Some(vec![4.0, 5.0, 6.0]),
            Some(vec![1.0, -1.0, 2.0]),
            None,
            None,
            None
        ]
    );
    assert_eq!(
        rows(&batch, 1),
        vec![Some(vec![1.0]), Some(vec![1.0, 2.0, 3.0, 4.0]), None, None, None, Some(vec![])]
    );
    // The same documents validated whole read the same.
    let mut checked = BatchDecoder::new(schema(), None);
    for bytes in &documents {
        checked.push_row(bytes).expect("a document");
    }
    assert_eq!(checked.finish().expect("a batch"), batch);
}

#[test]
fn a_vector_column_allocates_for_its_values_alone() {
    let documents: Vec<Vec<u8>> = (0..4000)
        .map(|n| {
            let n = n as f32;
            document(Some(float32(&[n, n + 1.0, n + 2.0])), Some(float32(&[n, n])))
        })
        .collect();
    let decode = |count: usize| {
        let mut decoder = BatchDecoder::new(schema(), None);
        let before = allocations();
        for bytes in &documents[..count] {
            decoder.push_stored_row(bytes).expect("a document");
        }
        let batch = decoder.finish().expect("a batch");
        (allocations() - before, batch)
    };
    let (of_half, _) = decode(2000);
    let (of_all, batch) = decode(4000);
    // Twice the rows grow the buffers once or twice more each: nothing for each row.
    assert!(of_all <= of_half + 16, "{of_all} allocations for 4,000 rows, {of_half} for 2,000");
    assert_eq!(rows(&batch, 0)[3999], Some(vec![3999.0, 4000.0, 4001.0]));
    assert_eq!(rows(&batch, 1)[17], Some(vec![17.0, 17.0]));
}

/// A collection archived with vector columns (025 contracts/archive.md): its file keeps them and the scan of the
/// cold tier reads the same rows as the documents give.
#[test]
fn an_archived_file_keeps_the_vector_columns() {
    let table: SchemaRef = Rc::new(
        SqlSchema::new(
            vec![
                Field::new("fixed", vector_type(3), true),
                Field::new("variable", variable_vector_type(), true),
            ],
            Source::Declared,
        )
        .table_schema(),
    );
    let documents: Vec<Vec<u8>> = (0..40)
        .map(|n| {
            let fixed = (n % 7 != 0).then(|| float32(&[n as f32, 1.0, 2.0]));
            let variable = (n % 5 != 0).then(|| numbers(&vec![n; (n % 4) as usize]));
            let mut document = Document::new().with("_id", i64::from(n));
            if let Some(fixed) = fixed {
                document = document.with("fixed", fixed);
            }
            if let Some(variable) = variable {
                document = document.with("variable", variable);
            }
            document.to_bytes().expect("a document")
        })
        .collect();
    let mut decoder = BatchDecoder::new(Rc::clone(&table), None);
    for bytes in &documents {
        decoder.push_row(bytes).expect("a document");
    }
    let from_documents = decoder.finish().expect("a batch");
    let rows: Vec<ArchiveRow> = documents
        .iter()
        .enumerate()
        .map(|(i, doc)| ArchiveRow { key: key(i as i64), doc: doc.clone() })
        .collect();
    let layout = FileLayout { row_group_rows: 16, page_rows: 8 };
    let file = write_file(&table, &header(), rows, layout).expect("an archive file");
    let store = HashMap::from([("file".to_owned(), file.bytes.clone())]);
    let read = read_of("file", file.bytes.len(), (b"k", b"l"));
    let out = run(ArchiveScan::new(vec![read], Rc::clone(&table), None, None), &store);
    assert_eq!(out.error, None, "the archive scan failed");
    let from_archive = concat_batches(&table, &out.batches).expect("the archive's batches");
    assert_eq!(from_archive, from_documents);
}

#[test]
fn a_vector_column_is_read_from_the_documents_and_never_from_column_blocks() {
    let table = SqlSchema::new(
        vec![Field::new("fixed", vector_type(3), true), Field::new("n", DataType::Int64, true)],
        Source::Declared,
    )
    .table_schema();
    let source = CollectionSource::new(
        TableName::new("shop", "items"),
        Rc::new(table),
        TableKind::Collection,
    );
    // `_id`, `fixed`, `n`, `_doc`: the vector column needs the documents.
    assert!(!scan_request(&source, Some(&[1]), &[], None).columns_serve);
    assert!(scan_request(&source, Some(&[2]), &[], None).columns_serve);
}
