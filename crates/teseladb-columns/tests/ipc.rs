//! The stream of the exchange format (025 FR-074): schema, dictionaries, batches and end marker, read as they are
//! written.

use std::rc::Rc;

use teseladb_columns::array::make_array;
use teseladb_columns::array::{
    Array, ArrayRef, BinaryArray, BooleanArray, Date32Array, Decimal128Array, FixedSizeBinaryArray,
    Float64Array, Int32DictionaryArray, Int64Array, ListArray, RecordBatch, StringArray,
    StringViewArray, StructArray, TimestampMicrosecondArray,
};
use teseladb_columns::data::transform::MutableArrayData;
use teseladb_columns::datatypes::Int64Type;
use teseladb_columns::ipc::{
    END_OF_STREAM, StreamItem, StreamReader, StreamWriter, batch_messages,
};
use teseladb_columns::schema::{DataType, Field, Schema};

fn batch_of(columns: Vec<(&str, ArrayRef)>) -> RecordBatch {
    let fields: Vec<Field> =
        columns.iter().map(|(n, a)| Field::new(*n, a.data_type().clone(), true)).collect();
    RecordBatch::try_new(
        Rc::new(Schema::new(fields)),
        columns.into_iter().map(|(_, a)| a).collect(),
    )
    .unwrap()
}

fn write(batches: &[RecordBatch]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut w = StreamWriter::try_new(batches[0].schema(), &mut out).unwrap();
    for b in batches {
        w.write(b, &mut out).unwrap();
    }
    w.finish(&mut out);
    out
}

fn read(bytes: &[u8]) -> (Rc<Schema>, Vec<RecordBatch>) {
    let mut r = StreamReader::default();
    r.push(bytes);
    let mut schema = None;
    let mut batches = Vec::new();
    loop {
        match r.next_item().unwrap().expect("the whole stream was given") {
            StreamItem::Schema(s) => schema = Some(s),
            StreamItem::Batch(b) => batches.push(b),
            StreamItem::End => break,
        }
    }
    (schema.expect("a schema first"), batches)
}

fn the_types() -> RecordBatch {
    let id = FixedSizeBinaryArray::try_from_iter(vec![[1u8; 12], [2u8; 12], [3u8; 12]].into_iter())
        .unwrap();
    let address = StructArray::from(vec![
        (
            Rc::new(Field::new("city", DataType::Utf8, true)),
            Rc::new(StringArray::from(vec![Some("Madrid"), None, Some("Lyon")])) as ArrayRef,
        ),
        (
            Rc::new(Field::new("zip", DataType::Int64, true)),
            Rc::new(Int64Array::from(vec![Some(28001), Some(1), None])) as ArrayRef,
        ),
    ]);
    let tags = ListArray::from_iter_primitive::<Int64Type, _, _>(vec![
        Some(vec![Some(1), Some(2)]),
        None,
        Some(vec![]),
    ]);
    batch_of(vec![
        ("_id", Rc::new(id)),
        ("n", Rc::new(Int64Array::from(vec![Some(1), None, Some(i64::MIN)]))),
        ("x", Rc::new(Float64Array::from(vec![0.5, f64::NAN, -0.0]))),
        ("ok", Rc::new(BooleanArray::from(vec![Some(true), Some(false), None]))),
        ("name", Rc::new(StringArray::from(vec![Some("año"), Some(""), None]))),
        (
            "view",
            Rc::new(StringViewArray::from(vec![
                Some("short"),
                Some("a text longer than twelve bytes"),
                None,
            ])),
        ),
        ("bytes", Rc::new(BinaryArray::from(vec![&b"\x00\x01"[..], b"", b"z"]))),
        ("day", Rc::new(Date32Array::from(vec![0, 20_000, -1]))),
        (
            "at",
            Rc::new(
                TimestampMicrosecondArray::from(vec![Some(1), None, Some(-5)]).with_timezone("UTC"),
            ),
        ),
        (
            "price",
            Rc::new(
                Decimal128Array::from(vec![Some(12_345), None, Some(-1)])
                    .with_precision_and_scale(15, 2)
                    .unwrap(),
            ),
        ),
        ("address", Rc::new(address)),
        ("tags", Rc::new(tags)),
    ])
}

#[test]
fn every_type_of_a_column_is_read_as_it_is_written() {
    let batch = the_types();
    let (schema, batches) = read(&write(std::slice::from_ref(&batch)));
    assert_eq!(schema.fields, batch.schema().fields);
    assert_eq!(batches, [batch]);
}

#[test]
fn a_stream_of_several_batches_keeps_their_order_and_ends_with_its_marker() {
    let a = batch_of(vec![("n", Rc::new(Int64Array::from(vec![1, 2])))]);
    let b = batch_of(vec![("n", Rc::new(Int64Array::from(vec![3])))]);
    let empty = batch_of(vec![("n", Rc::new(Int64Array::from(Vec::<i64>::new())))]);
    let bytes = write(&[a.clone(), empty.clone(), b.clone()]);
    assert_eq!(bytes[bytes.len() - 8..], END_OF_STREAM);
    let (_, batches) = read(&bytes);
    assert_eq!(batches, [a, empty, b]);
}

#[test]
fn a_slice_is_written_from_its_first_row() {
    let batch = the_types().slice(1, 2);
    let (_, batches) = read(&write(std::slice::from_ref(&batch)));
    assert_eq!(batches, [batch]);
}

/// The same rows, each column copied into buffers of its own (the data of a text view compacted too): what a
/// slice holds and no more.
fn copied(batch: &RecordBatch) -> RecordBatch {
    let columns = batch
        .columns()
        .iter()
        .map(|column| {
            let data = column.to_data();
            let mut copy = MutableArrayData::new(vec![&data], true, data.len());
            copy.try_extend(0, 0, data.len()).unwrap();
            let data = copy.freeze();
            match data.data_type() {
                DataType::Utf8View => Rc::new(StringViewArray::from(data).gc()) as ArrayRef,
                _ => make_array(data),
            }
        })
        .collect();
    RecordBatch::try_new(batch.schema(), columns).unwrap()
}

/// The body of a batch's message. Bodies are compared by length: the bits past the last row in the last byte of a
/// bitmap belong to no row and may differ.
fn body(batch: &RecordBatch) -> Vec<u8> {
    batch_messages(batch).unwrap().pop().expect("the batch's message").body
}

/// A batch of many rows with long values: texts, bytes, views, flags, lists and a struct of texts.
fn many_rows() -> RecordBatch {
    const ROWS: usize = 200;
    let text: Vec<Option<String>> = (0..ROWS)
        .map(|i| (i % 7 != 3).then(|| format!("value number {i} of a long column")))
        .collect();
    let bytes: Vec<Vec<u8>> = (0..ROWS).map(|i| vec![(i % 251) as u8; 40]).collect();
    let flags: Vec<Option<bool>> = (0..ROWS).map(|i| (i % 5 != 0).then_some(i % 2 == 0)).collect();
    let lists = ListArray::from_iter_primitive::<Int64Type, _, _>(
        (0..ROWS).map(|i| Some((0..i % 9).map(|v| Some(v as i64)).collect::<Vec<_>>())),
    );
    let inner = StructArray::from(vec![(
        Rc::new(Field::new("city", DataType::Utf8, true)),
        Rc::new(StringArray::from(text.clone())) as ArrayRef,
    )]);
    batch_of(vec![
        ("name", Rc::new(StringArray::from(text.clone()))),
        (
            "view",
            Rc::new(StringViewArray::from(text.iter().map(Option::as_deref).collect::<Vec<_>>())),
        ),
        ("bytes", Rc::new(BinaryArray::from(bytes.iter().map(Vec::as_slice).collect::<Vec<_>>()))),
        ("ok", Rc::new(BooleanArray::from(flags))),
        ("tags", Rc::new(lists)),
        ("address", Rc::new(inner)),
    ])
}

#[test]
fn a_slice_of_a_longer_batch_is_written_with_only_its_rows() {
    let whole = many_rows();
    for (start, rows) in [(0, 0), (0, 1), (0, 17), (0, 199), (3, 10), (150, 50)] {
        let slice = whole.slice(start, rows);
        let written = body(&slice).len();
        assert_eq!(written, body(&copied(&slice)).len(), "rows {start}..+{rows}: only their bytes");
        let (_, batches) = read(&write(std::slice::from_ref(&slice)));
        assert_eq!(batches, [slice], "rows {start}..+{rows} are read back as they were");
    }
    assert!(body(&whole.slice(0, 17)).len() * 5 < body(&whole).len());
}

/// Columns of the rarer types, of four rows: wide offsets, fixed lists, nulls only, byte views and unions.
fn the_rarer_types() -> RecordBatch {
    use teseladb_columns::array::{
        BinaryViewArray, FixedSizeListArray, LargeBinaryArray, LargeListArray, LargeStringArray,
        NullArray, UnionArray,
    };
    use teseladb_columns::buffer::ScalarBuffer;
    use teseladb_columns::datatypes::{Int32Type, UnionFields};
    let long = "a text longer than twelve bytes";
    let lists = vec![Some(vec![Some(1), Some(2)]), None, Some(vec![]), Some(vec![Some(4)])];
    let fixed = vec![
        Some(vec![Some(1), Some(2)]),
        None,
        Some(vec![Some(3), None]),
        Some(vec![Some(5), Some(6)]),
    ];
    let fields = || {
        UnionFields::try_new(
            vec![0, 1],
            vec![Field::new("i", DataType::Int32, true), Field::new("s", DataType::Utf8, true)],
        )
        .unwrap()
    };
    let sparse = UnionArray::try_new(
        fields(),
        ScalarBuffer::from(vec![0i8, 1, 0, 1]),
        None,
        vec![
            Rc::new(teseladb_columns::array::Int32Array::from(vec![Some(1), None, Some(3), None]))
                as ArrayRef,
            Rc::new(StringArray::from(vec![None, Some("b"), None, Some("d")])) as ArrayRef,
        ],
    )
    .unwrap();
    let dense = UnionArray::try_new(
        fields(),
        ScalarBuffer::from(vec![0i8, 1, 0, 1]),
        Some(ScalarBuffer::from(vec![0i32, 0, 1, 1])),
        vec![
            Rc::new(teseladb_columns::array::Int32Array::from(vec![1, 3])) as ArrayRef,
            Rc::new(StringArray::from(vec!["b", "d"])) as ArrayRef,
        ],
    )
    .unwrap();
    batch_of(vec![
        ("large", Rc::new(LargeStringArray::from(vec![Some("a"), None, Some(long), Some("d")]))),
        (
            "large_bytes",
            Rc::new(LargeBinaryArray::from(vec![&b"a"[..], b"", long.as_bytes(), b"d"])),
        ),
        ("large_list", Rc::new(LargeListArray::from_iter_primitive::<Int32Type, _, _>(lists))),
        ("fixed", Rc::new(FixedSizeListArray::from_iter_primitive::<Int32Type, _, _>(fixed, 2))),
        ("nothing", Rc::new(NullArray::new(4))),
        (
            "bytes_view",
            Rc::new(BinaryViewArray::from_iter(vec![
                Some(long.as_bytes()),
                Some(&b"b"[..]),
                None,
                Some(long.as_bytes()),
            ])),
        ),
        ("sparse", Rc::new(sparse)),
        ("dense", Rc::new(dense)),
    ])
}

#[test]
fn every_rarer_type_and_every_slice_of_it_is_read_as_it_is_written() {
    let whole = the_rarer_types();
    let (_, batches) = read(&write(std::slice::from_ref(&whole)));
    assert_eq!(batches, std::slice::from_ref(&whole));
    for (start, rows) in [(0, 2), (1, 2), (2, 2), (1, 3)] {
        let slice = whole.slice(start, rows);
        let (_, batches) = read(&write(std::slice::from_ref(&slice)));
        assert_eq!(batches, [slice], "rows {start}..+{rows}");
    }
}

#[test]
fn a_finished_stream_takes_no_batch_and_ends_once() {
    let batch = batch_of(vec![("n", Rc::new(Int64Array::from(vec![1, 2])))]);
    let mut out = Vec::new();
    let mut writer = StreamWriter::try_new(batch.schema(), &mut out).unwrap();
    writer.finish(&mut out);
    let ended = out.len();
    writer.finish(&mut out);
    assert_eq!(out.len(), ended, "the marker is written once");
    assert!(writer.write(&batch, &mut out).is_err());
}

#[test]
fn a_run_or_a_list_view_column_is_not_written() {
    use teseladb_columns::array::{ListViewArray, RunArray};
    use teseladb_columns::datatypes::Int32Type;
    let runs: RunArray<Int32Type> = vec!["a", "a", "b"].into_iter().collect();
    let views = ListViewArray::from_iter_primitive::<Int32Type, _, _>(vec![Some(vec![Some(1)])]);
    for column in [Rc::new(runs) as ArrayRef, Rc::new(views) as ArrayRef] {
        let batch = batch_of(vec![("c", Rc::clone(&column))]);
        assert!(batch_messages(&batch).is_err(), "{}", column.data_type());
    }
}

#[test]
fn a_slice_of_the_types_from_the_first_row_is_read_back_as_it_was() {
    let whole = the_types();
    for rows in 0..=whole.num_rows() {
        let slice = whole.slice(0, rows);
        assert_eq!(
            body(&slice).len(),
            body(&copied(&slice)).len(),
            "{rows} rows: only their bytes"
        );
        let (_, batches) = read(&write(std::slice::from_ref(&slice)));
        assert_eq!(batches, [slice]);
    }
}

#[test]
fn dictionaries_go_before_the_batch_that_uses_them() {
    let dict: Int32DictionaryArray = vec!["a", "b", "a", "c"].into_iter().collect();
    let batch = batch_of(vec![("k", Rc::new(dict))]);
    let bytes = write(std::slice::from_ref(&batch));
    let (schema, batches) = read(&bytes);
    assert!(matches!(schema.field(0).data_type(), DataType::Dictionary(..)));
    assert_eq!(batches, [batch]);
}

/// The dense union is the value column of a service's own information in Flight SQL.
#[test]
fn a_dense_union_is_read_as_it_is_written() {
    use teseladb_columns::array::UnionArray;
    use teseladb_columns::buffer::ScalarBuffer;
    use teseladb_columns::schema::UnionFields;
    let fields = UnionFields::try_new(
        vec![0, 1],
        vec![
            Field::new("string_value", DataType::Utf8, false),
            Field::new("bigint_value", DataType::Int64, false),
        ],
    )
    .unwrap();
    let union = UnionArray::try_new(
        fields,
        ScalarBuffer::from(vec![0i8, 1, 0]),
        Some(ScalarBuffer::from(vec![0i32, 0, 1])),
        vec![
            Rc::new(StringArray::from(vec!["TeselaDB", "0.3"])),
            Rc::new(Int64Array::from(vec![7])),
        ],
    )
    .unwrap();
    let batch = batch_of(vec![("value", Rc::new(union))]);
    let (_, batches) = read(&write(std::slice::from_ref(&batch)));
    assert_eq!(batches, [batch]);
}

#[test]
fn a_schema_message_alone_gives_its_schema() {
    let batch = the_types();
    let mut bytes = Vec::new();
    teseladb_columns::ipc::schema_message(&batch.schema()).unwrap().encapsulate(&mut bytes);
    let schema = teseladb_columns::ipc::schema_of_message(&bytes).unwrap();
    assert_eq!(schema.fields, batch.schema().fields);
    assert!(teseladb_columns::ipc::schema_of_message(&bytes[..bytes.len() - 8]).is_err());
}

#[test]
fn a_schema_message_carries_list_views() {
    let item = Rc::new(Field::new("item", DataType::Int32, true));
    let schema = Schema::new(vec![
        Field::new("a", DataType::ListView(item.clone()), true),
        Field::new("b", DataType::LargeListView(item), false),
    ]);
    let mut bytes = Vec::new();
    teseladb_columns::ipc::schema_message(&schema).unwrap().encapsulate(&mut bytes);
    let read = teseladb_columns::ipc::schema_of_message(&bytes).unwrap();
    assert_eq!(read.fields, schema.fields);
}

#[test]
fn a_schema_message_alone_need_not_be_padded_to_eight_bytes() {
    // Older writers stored a file's schema message with its metadata unpadded.
    let batch = the_types();
    let mut bytes = Vec::new();
    teseladb_columns::ipc::schema_message(&batch.schema()).unwrap().encapsulate(&mut bytes);
    let meta_len = u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
    assert_eq!(bytes.len(), 8 + meta_len);
    assert_eq!(bytes[bytes.len() - 4..], [0; 4], "the metadata ends in padding");
    bytes.truncate(bytes.len() - 4);
    bytes[4..8].copy_from_slice(&((meta_len - 4) as u32).to_le_bytes());
    let schema = teseladb_columns::ipc::schema_of_message(&bytes).unwrap();
    assert_eq!(schema.fields, batch.schema().fields);
}

#[test]
fn the_stream_is_read_as_its_bytes_arrive() {
    let bytes = write(&[the_types()]);
    let mut r = StreamReader::default();
    let mut items = Vec::new();
    for byte in &bytes {
        r.push(std::slice::from_ref(byte));
        while let Some(item) = r.next_item().unwrap() {
            let end = matches!(item, StreamItem::End);
            items.push(item);
            if end {
                break;
            }
        }
        if matches!(items.last(), Some(StreamItem::End)) {
            break;
        }
    }
    assert!(matches!(items[0], StreamItem::Schema(_)));
    assert!(matches!(&items[1], StreamItem::Batch(b) if *b == the_types()));
    assert!(matches!(items[2], StreamItem::End));
}

#[test]
fn every_message_is_aligned_to_eight_bytes() {
    let bytes = write(&[the_types()]);
    let mut at = 0;
    while at < bytes.len() {
        assert_eq!(at % 8, 0);
        let meta = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().unwrap()) as usize;
        if meta == 0 {
            break;
        }
        assert_eq!(meta % 8, 0);
        // The body length is the fourth field of the message; the reader checks it, here it is enough to find the
        // next marker after the metadata at an 8-byte boundary.
        let next = (at + 8 + meta..bytes.len())
            .step_by(8)
            .find(|i| bytes[*i..*i + 4] == [0xFF; 4])
            .unwrap();
        at = next;
    }
}

#[test]
fn a_batch_of_another_schema_is_refused_by_the_writer() {
    let mut out = Vec::new();
    let a = batch_of(vec![("n", Rc::new(Int64Array::from(vec![1])))]);
    let b = batch_of(vec![("m", Rc::new(Int64Array::from(vec![1])))]);
    let mut w = StreamWriter::try_new(a.schema(), &mut out).unwrap();
    assert!(w.write(&b, &mut out).is_err());
}

#[test]
fn a_stream_without_its_marker_or_with_a_batch_first_is_refused() {
    let bytes = write(&[the_types()]);
    let mut r = StreamReader::default();
    r.push(&bytes[4..]);
    assert!(r.next_item().is_err());
    // The batch without the schema before it.
    let schema_len = 8 + u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
    let mut r = StreamReader::default();
    r.push(&bytes[schema_len..]);
    assert!(r.next_item().is_err());
}
