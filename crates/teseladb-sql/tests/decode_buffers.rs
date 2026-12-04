//! The decoder of column blocks over plain buffers (010 FR-033, the piece `typed`): a column of numbers of one
//! width or of texts kept as buffers decodes to the arrays the same documents give kept as the elements of a
//! document, whole and in the part of a run a scan took, with every document holding a value and with some that do
//! not.

use std::rc::Rc;

use teseladb_bson::{Document, RawDoc, Value};
use teseladb_columns::datatypes::{DataType, Field, Schema, SchemaRef, TimeUnit};
use teseladb_columns::record_batch::RecordBatch;
use teseladb_keys::columns::{ColumnsBuilder, ColumnsView, Pieces};
use teseladb_sql::source::BatchDecoder;

const DOCS: i64 = 200;

fn schema() -> SchemaRef {
    Rc::new(Schema::new(vec![
        Field::new("total", DataType::Int64, true),
        Field::new("price", DataType::Float64, true),
        Field::new("at", DataType::Timestamp(TimeUnit::Millisecond, Some("UTC".into())), true),
        Field::new("country", DataType::Utf8, true),
        Field::new("note", DataType::Utf8, true),
    ]))
}

/// The column block of `DOCS` documents: every one holds `total`, `at` and `country`; one in five has no `price`
/// and one in three no `note`.
fn block(pieces: Pieces) -> Vec<u8> {
    let mut builder = ColumnsBuilder::with_pieces(pieces);
    for n in 0..DOCS {
        let mut document = Document::new()
            .with("total", n * 3)
            .with("at", Value::DateTime(1_700_000_000_000 + n))
            .with("country", ["ES", "FR", "añil"][n as usize % 3]);
        if n % 5 != 0 {
            document.push("price", n as f64 / 4.0);
        }
        if n % 3 != 0 {
            document.push("note", format!("n{n}"));
        }
        let bytes = document.to_bytes().expect("a document");
        builder.add(RawDoc::from_bytes(&bytes).expect("a document"));
    }
    builder.finish().expect("a block with columns")
}

/// The batch of rows `rows` of `payload`.
fn decoded(payload: &[u8], rows: std::ops::Range<usize>) -> RecordBatch {
    let view = ColumnsView::parse(payload).expect("a block").rows(rows);
    let mut decoder = BatchDecoder::new(schema(), None);
    decoder.push_columns(&view).expect("the block gives every column");
    decoder.finish().expect("a batch")
}

#[test]
fn plain_buffers_decode_to_the_arrays_of_the_same_documents() {
    let typed = block(Pieces { typed: true, ..Pieces::NONE });
    let plain = block(Pieces::NONE);
    assert!(ColumnsView::parse(&typed).expect("a block").pieces().typed);

    for rows in [0..DOCS as usize, 30..77, 0..1, 199..200, 64..64] {
        let (got, want) = (decoded(&typed, rows.clone()), decoded(&plain, rows.clone()));
        assert_eq!(got.num_rows(), rows.len());
        assert_eq!(got, want, "{rows:?}");
    }
}

/// Two blocks pushed one after the other go on in the same arrays.
#[test]
fn plain_buffers_of_several_blocks_go_on_in_one_batch() {
    let typed = block(Pieces { typed: true, ..Pieces::NONE });
    let plain = block(Pieces::NONE);
    let twice = |payload: &[u8]| {
        let mut decoder = BatchDecoder::new(schema(), None);
        for rows in [10..50, 120..200] {
            let view = ColumnsView::parse(payload).expect("a block").rows(rows);
            decoder.push_columns(&view).expect("the block gives every column");
        }
        decoder.finish().expect("a batch")
    };
    let got = twice(&typed);
    assert_eq!(got.num_rows(), 120);
    assert_eq!(got, twice(&plain));
}

/// A value is read at the place of its document when it is a number of one width, however the block keeps it, or
/// a text kept as plain buffers. A text kept as an element of a document is found only by walking those before it.
#[test]
fn the_columns_of_a_block_are_read_at_their_place_when_none_must_be_walked() {
    let typed = block(Pieces { typed: true, ..Pieces::NONE });
    let plain = block(Pieces::NONE);
    let view = |payload| ColumnsView::parse(payload).expect("a block");
    let decoder = BatchDecoder::new(schema(), None);
    assert!(decoder.reads_at_place(&view(&typed)));
    assert!(!decoder.reads_at_place(&view(&plain)), "its texts are elements");
    let numbers = Rc::new(Schema::new(vec![
        Field::new("total", DataType::Int64, true),
        Field::new("at", DataType::Timestamp(TimeUnit::Millisecond, Some("UTC".into())), true),
    ]));
    let decoder = BatchDecoder::new(numbers, None);
    assert!(decoder.reads_at_place(&view(&plain)), "numbers sit at a fixed stride");
}

/// The documents that the conditions of a filter kept become rows and the others none: the arrays are those of
/// the whole block with the other rows filtered out.
#[test]
fn the_documents_kept_decode_to_the_rows_of_the_whole_block_filtered() {
    for pieces in [Pieces::NONE, Pieces { typed: true, ..Pieces::NONE }] {
        let payload = block(pieces);
        let keep: Vec<bool> = (0..DOCS).map(|n| n % 7 == 3).collect();
        let view = ColumnsView::parse(&payload).expect("a block");
        let mut decoder = BatchDecoder::new(schema(), None);
        let marks: teseladb_sql::source::Marks = keep.iter().copied().collect();
        decoder.push_columns_where(&view, &marks).expect("the block gives every column");
        let got = decoder.finish().expect("a batch");

        let whole = decoded(&payload, 0..DOCS as usize);
        let mask = teseladb_columns::array::BooleanArray::from(keep.clone());
        let want = teseladb_columns::compute::filter_record_batch(&whole, &mask).expect("filtered");
        assert_eq!(got.num_rows(), keep.iter().filter(|kept| **kept).count());
        assert_eq!(got, want);
    }
}
