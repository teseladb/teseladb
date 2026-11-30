//! Damaged bytes of a stream of the exchange format give a batch or an error, never a panic (025 FR-092).

use std::rc::Rc;

use teseladb_columns::array::{
    ArrayRef, Int32DictionaryArray, Int64Array, RecordBatch, StringArray, StringViewArray,
};
use teseladb_columns::ipc::{StreamReader, StreamWriter};
use teseladb_columns::schema::{Field, Schema};
use teseladb_sqltest::rand::StdRng;

const CASES: usize = if cfg!(miri) { 50 } else { 20_000 };

fn stream() -> Vec<u8> {
    let columns: Vec<ArrayRef> = vec![
        Rc::new(Int64Array::from(vec![Some(1), None, Some(3)])),
        Rc::new(StringArray::from(vec![Some("a"), Some("bc"), None])),
        Rc::new(StringViewArray::from(vec![Some("a view longer than twelve"), None, Some("x")])),
        Rc::new(vec!["p", "q", "p"].into_iter().collect::<Int32DictionaryArray>()),
    ];
    let fields: Vec<Field> = ["n", "s", "v", "d"]
        .iter()
        .zip(&columns)
        .map(|(n, c)| Field::new(*n, c.data_type().clone(), true))
        .collect();
    let batch = RecordBatch::try_new(Rc::new(Schema::new(fields)), columns).unwrap();
    let mut out = Vec::new();
    let mut w = StreamWriter::try_new(batch.schema(), &mut out).unwrap();
    w.write(&batch, &mut out).unwrap();
    w.finish(&mut out);
    out
}

fn read_all(bytes: &[u8]) {
    let mut r = StreamReader::new(1 << 20);
    r.push(bytes);
    for _ in 0..16 {
        match r.next_item() {
            Ok(Some(teseladb_columns::ipc::StreamItem::End)) | Ok(None) | Err(_) => return,
            Ok(Some(_)) => {}
        }
    }
}

/// The validation of an array refuses, without a panic, offsets that are not whole values.
#[test]
fn offsets_of_a_partial_value_are_an_error_of_the_validation() {
    use teseladb_columns::buffer::Buffer;
    use teseladb_columns::data::ArrayData;
    use teseladb_columns::schema::DataType;
    let offsets = Buffer::from(vec![0u8, 0, 0, 0, 1, 0, 0, 0, 7]);
    let values = Buffer::from(b"a".to_vec());
    let got = ArrayData::try_new(DataType::Utf8, 1, None, 0, vec![offsets, values], Vec::new());
    assert!(got.is_err());
}

#[test]
fn damaged_streams_give_a_batch_or_an_error() {
    let good = stream();
    let mut rng = StdRng::seed_from_u64(0x4950_4331);
    for _ in 0..CASES {
        let mut bytes = good.clone();
        for _ in 0..rng.random_range(1..=6usize) {
            let at = rng.random_range(0..bytes.len());
            bytes[at] = rng.random::<u8>();
        }
        if rng.random_bool(0.1) {
            let keep = rng.random_range(0..=bytes.len());
            bytes.truncate(keep);
        }
        read_all(&bytes);
    }
}

#[test]
fn random_bytes_after_a_marker_give_an_error_or_wait() {
    let mut rng = StdRng::seed_from_u64(0x4950_4332);
    for _ in 0..CASES {
        let len = rng.random_range(0..256usize);
        let mut bytes = vec![0xFF, 0xFF, 0xFF, 0xFF];
        bytes.extend_from_slice(&u32::try_from(len.next_multiple_of(8)).unwrap().to_le_bytes());
        let mut tail = vec![0u8; len];
        rng.fill_bytes(&mut tail);
        bytes.extend_from_slice(&tail);
        read_all(&bytes);
    }
}
