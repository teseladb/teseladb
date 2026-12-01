//! Rows read from a selection of a column written in each encoding (025 T043, T212): texts and bytes read as views
//! or as plain arrays, fixed-size bytes and decimals, with nulls, short and long values, several pages and both
//! policies of selection, give exactly the rows selected — as the original's readers skip and read them.

use std::rc::Rc;

use teseladb_columns::array::{
    Array, ArrayRef, BinaryArray, BooleanArray, Decimal128Array, FixedSizeBinaryArray, Int32Array,
    LargeStringArray, RecordBatch, StringArray,
};
use teseladb_columns::compute::cast::cast;
use teseladb_columns::compute::{concat, filter};
use teseladb_columns::datatypes::{DataType, Field, Schema};
use teseladb_parquet::bytes::Bytes;
use teseladb_parquet::format::arrow::ArrowWriter;
use teseladb_parquet::format::arrow::arrow_reader::{
    ArrowReaderOptions, ParquetRecordBatchReaderBuilder, RowSelection, RowSelectionPolicy,
    RowSelector,
};
use teseladb_parquet::format::basic::Encoding;
use teseladb_parquet::format::file::properties::WriterProperties;

const ROWS: usize = 700;

fn text(i: usize) -> Option<String> {
    if i % 7 == 3 {
        return None;
    }
    // Short values, values past twelve bytes and some past 128, repeated so that a dictionary has work.
    Some(match i % 5 {
        0 => format!("v{}", i % 11),
        1 => format!("a value longer than twelve bytes {}", i % 13),
        2 => "é".repeat(70 + i % 3),
        _ => format!("{i}"),
    })
}

fn columns() -> Vec<(ArrayRef, Option<DataType>)> {
    let texts: Vec<Option<String>> = (0..ROWS).map(text).collect();
    let strings: ArrayRef = Rc::new(StringArray::from(texts.clone()));
    let large: ArrayRef = Rc::new(LargeStringArray::from(texts.clone()));
    let bytes: ArrayRef = Rc::new(BinaryArray::from(
        texts.iter().map(|t| t.as_deref().map(str::as_bytes)).collect::<Vec<_>>(),
    ));
    let fixed: ArrayRef = Rc::new(
        FixedSizeBinaryArray::try_from_sparse_iter_with_size(
            (0..ROWS).map(|i| (i % 7 != 3).then_some([(i % 9) as u8, (i % 4) as u8, 1])),
            3,
        )
        .expect("fixed bytes"),
    );
    let decimals: ArrayRef = Rc::new(
        Decimal128Array::from(
            (0..ROWS).map(|i| (i % 7 != 3).then_some(i as i128 * 37 - 900)).collect::<Vec<_>>(),
        )
        .with_precision_and_scale(20, 2)
        .expect("decimals"),
    );
    let ints: ArrayRef = Rc::new(Int32Array::from(
        (0..ROWS).map(|i| (i % 7 != 3).then_some(i as i32 % 50)).collect::<Vec<_>>(),
    ));
    vec![
        (Rc::clone(&strings), Some(DataType::Utf8View)),
        (strings, None),
        (large, None),
        (Rc::clone(&bytes), Some(DataType::BinaryView)),
        (bytes, None),
        (fixed, None),
        (decimals, None),
        (ints, None),
    ]
}

fn encodings(t: &DataType) -> Vec<(Encoding, bool)> {
    match t {
        DataType::Utf8 | DataType::LargeUtf8 | DataType::Binary => vec![
            (Encoding::PLAIN, false),
            (Encoding::PLAIN, true),
            (Encoding::DELTA_LENGTH_BYTE_ARRAY, false),
            (Encoding::DELTA_BYTE_ARRAY, false),
        ],
        DataType::FixedSizeBinary(_) | DataType::Decimal128(_, _) => vec![
            (Encoding::PLAIN, false),
            (Encoding::PLAIN, true),
            (Encoding::BYTE_STREAM_SPLIT, false),
            (Encoding::DELTA_BYTE_ARRAY, false),
        ],
        _ => vec![
            (Encoding::PLAIN, false),
            (Encoding::PLAIN, true),
            (Encoding::DELTA_BINARY_PACKED, false),
        ],
    }
}

fn written(column: &ArrayRef, encoding: Encoding, dictionary: bool) -> Bytes {
    let schema = Rc::new(Schema::new(vec![Field::new("c", column.data_type().clone(), true)]));
    let batch = RecordBatch::try_new(Rc::clone(&schema), vec![Rc::clone(column)]).expect("a batch");
    let properties = WriterProperties::builder()
        .set_dictionary_enabled(dictionary)
        .set_encoding(encoding)
        .set_data_page_row_count_limit(64)
        .set_write_batch_size(32)
        .build();
    let mut out = Vec::new();
    let mut writer = ArrowWriter::try_new(&mut out, schema, Some(properties)).expect("a writer");
    writer.write(&batch).expect("written");
    writer.close().expect("closed");
    Bytes::from(out)
}

fn selection() -> (RowSelection, BooleanArray) {
    let selectors = vec![
        RowSelector::skip(5),
        RowSelector::select(10),
        RowSelector::skip(130),
        RowSelector::select(3),
        RowSelector::skip(1),
        RowSelector::select(140),
        RowSelector::skip(200),
        RowSelector::select(211),
    ];
    let mut mask = Vec::with_capacity(ROWS);
    for s in &selectors {
        mask.extend(std::iter::repeat_n(!s.skip, s.row_count));
    }
    (RowSelection::from(selectors), BooleanArray::from(mask))
}

#[test]
fn a_selection_reads_exactly_the_selected_rows_of_every_encoding() {
    let (selected, mask) = selection();
    for (column, read_as) in columns() {
        let expected = filter(column.as_ref(), &mask).expect("expected rows");
        for (encoding, dictionary) in encodings(column.data_type()) {
            let file = written(&column, encoding, dictionary);
            for policy in [RowSelectionPolicy::Selectors, RowSelectionPolicy::Mask] {
                let mut options = ArrowReaderOptions::new();
                if let Some(t) = &read_as {
                    options = options.with_schema(Rc::new(Schema::new(vec![Field::new(
                        "c",
                        t.clone(),
                        true,
                    )])));
                }
                let reader =
                    ParquetRecordBatchReaderBuilder::try_new_with_options(file.clone(), options)
                        .expect("a reader")
                        .with_row_selection(selected.clone())
                        .with_row_selection_policy(policy)
                        .with_batch_size(50)
                        .build()
                        .expect("built");
                let parts: Vec<ArrayRef> =
                    reader.map(|b| Rc::clone(b.expect("a batch").column(0))).collect();
                let pieces: Vec<&dyn Array> = parts.iter().map(|p| p.as_ref()).collect();
                let got = concat(&pieces).expect("joined");
                let what = format!(
                    "{} as {read_as:?} {encoding:?} dictionary {dictionary} {policy:?}",
                    column.data_type()
                );
                if let Some(t) = &read_as {
                    assert_eq!(got.data_type(), t, "{what}");
                }
                let got = cast(&got, column.data_type()).expect("the written type");
                assert_eq!(got.as_ref(), expected.as_ref(), "{what}");
            }
        }
    }
}
