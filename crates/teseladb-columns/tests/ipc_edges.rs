//! Edges of the exchange stream (025 T043, T212): columns whose offsets start past their values' first byte are
//! written with only their rows, a finished stream keeps answering its end, and a second schema or a message
//! without its marker is refused.

use std::rc::Rc;

use teseladb_columns::array::{
    Array, ArrayRef, Int32Array, LargeListArray, LargeStringArray, ListArray, RecordBatch,
    StringArray,
};
use teseladb_columns::buffer::{Buffer, OffsetBuffer, ScalarBuffer};
use teseladb_columns::ipc::{
    StreamItem, StreamReader, StreamWriter, schema_message, schema_of_message,
};
use teseladb_columns::schema::{DataType, Field, Schema};

fn batch_of(columns: Vec<(&str, ArrayRef)>) -> RecordBatch {
    let fields: Vec<Field> =
        columns.iter().map(|(n, a)| Field::new(*n, a.data_type().clone(), true)).collect();
    RecordBatch::try_new(
        Rc::new(Schema::new(fields)),
        columns.into_iter().map(|(_, a)| a).collect(),
    )
    .expect("a batch")
}

fn write(batch: &RecordBatch) -> Vec<u8> {
    let mut out = Vec::new();
    let mut writer = StreamWriter::try_new(batch.schema(), &mut out).expect("a writer");
    writer.write(batch, &mut out).expect("the batch");
    writer.finish(&mut out);
    out
}

fn read_back(bytes: &[u8]) -> RecordBatch {
    let mut reader = StreamReader::default();
    reader.push(bytes);
    let mut batch = None;
    loop {
        match reader.next_item().expect("an item").expect("the whole stream") {
            StreamItem::Schema(_) => {}
            StreamItem::Batch(b) => batch = Some(b),
            StreamItem::End => break,
        }
    }
    // a finished stream keeps answering its end
    assert!(matches!(reader.next_item(), Ok(Some(StreamItem::End))));
    batch.expect("a batch")
}

#[test]
fn columns_whose_offsets_start_past_zero_are_read_as_they_are_written() {
    let item = Rc::new(Field::new_list_field(DataType::Int32, true));
    let values: ArrayRef = Rc::new(Int32Array::from(vec![9, 5, 6]));
    let columns: Vec<(&str, ArrayRef)> = vec![
        (
            "s",
            Rc::new(StringArray::new(
                OffsetBuffer::new(ScalarBuffer::from(vec![1i32, 3])),
                Buffer::from(b"xab".to_vec()),
                None,
            )),
        ),
        (
            "ls",
            Rc::new(LargeStringArray::new(
                OffsetBuffer::new(ScalarBuffer::from(vec![2i64, 3])),
                Buffer::from(b"xyz".to_vec()),
                None,
            )),
        ),
        (
            "l",
            Rc::new(ListArray::new(
                Rc::clone(&item),
                OffsetBuffer::new(ScalarBuffer::from(vec![1i32, 3])),
                Rc::clone(&values),
                None,
            )),
        ),
        (
            "ll",
            Rc::new(LargeListArray::new(
                item,
                OffsetBuffer::new(ScalarBuffer::from(vec![1i64, 2])),
                values,
                None,
            )),
        ),
    ];
    let batch = batch_of(columns);
    assert_eq!(read_back(&write(&batch)), batch);
}

#[test]
fn a_second_schema_or_a_message_without_its_marker_is_refused() {
    let schema = Schema::new(vec![Field::new("a", DataType::Int32, true)]);
    let mut bytes = Vec::new();
    schema_message(&schema).expect("a message").encapsulate(&mut bytes);
    assert!(schema_of_message(&bytes[4..]).is_err());
    let mut reader = StreamReader::default();
    reader.push(&bytes);
    reader.push(&bytes);
    assert!(matches!(reader.next_item(), Ok(Some(StreamItem::Schema(_)))));
    let error = reader.next_item().expect_err("a second schema");
    assert!(error.to_string().contains("second schema"), "{error}");
}
