//! The writer of a stream of the exchange format.

use super::format::{self, BatchMeta, header};
use super::{ALIGNMENT, CONTINUATION, END_OF_STREAM, flatbuf};
use crate::array::{Array, BinaryViewArray, RecordBatch, StringViewArray};
use crate::buffer::Buffer;
use crate::data::ArrayData;
use crate::data::transform::MutableArrayData;
use crate::error::ArrowError;
use crate::schema::{DataType, Schema, SchemaRef, UnionMode};

/// Writes a schema's batches as a stream.
pub struct StreamWriter {
    schema: SchemaRef,
    finished: bool,
}

fn pad(out: &mut Vec<u8>) {
    while !out.len().is_multiple_of(ALIGNMENT) {
        out.push(0);
    }
}

/// One message of the format: its metadata and its body. A stream writes it after its marker and its metadata's
/// length; Flight carries the two parts in the fields of one `FlightData`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EncodedMessage {
    /// The metadata, a multiple of 8 bytes long.
    pub metadata: Vec<u8>,
    /// The body, a multiple of 8 bytes long.
    pub body: Vec<u8>,
}

impl EncodedMessage {
    fn new(kind: u8, header: flatbuf::Node, body: Vec<u8>) -> EncodedMessage {
        let body_len = i64::try_from(body.len()).expect("a body fits 64 bits");
        EncodedMessage { metadata: flatbuf::finish(format::message(kind, header, body_len)), body }
    }

    /// Writes the message as a stream has it: its marker, its metadata's length, its metadata and its body.
    pub fn encapsulate(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&CONTINUATION.to_le_bytes());
        let len =
            i32::try_from(self.metadata.len()).expect("the metadata of a message fits 32 bits");
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&self.metadata);
        out.extend_from_slice(&self.body);
    }
}

/// The message of a schema.
pub fn schema_message(schema: &Schema) -> Result<EncodedMessage, ArrowError> {
    let (node, _) = format::schema_node(schema)?;
    Ok(EncodedMessage::new(header::SCHEMA, node, Vec::new()))
}

/// The messages of a batch: the dictionaries its columns use, then the batch.
pub fn batch_messages(batch: &RecordBatch) -> Result<Vec<EncodedMessage>, ArrowError> {
    let columns: Vec<ArrayData> = batch.columns().iter().map(|c| c.to_data()).collect();
    let mut dicts = Vec::new();
    for column in &columns {
        dictionaries(column, &mut dicts);
    }
    let mut out = Vec::with_capacity(dicts.len() + 1);
    for (id, values) in dicts.into_iter().enumerate() {
        let mut body = Body::default();
        body.array(values)?;
        let (meta, bytes) = body.finish(values.len());
        let id = i64::try_from(id).expect("an identifier fits 64 bits");
        let header = flatbuf::Node::Table(vec![
            (0, flatbuf::Field::I64(id)),
            (1, flatbuf::Field::Ref(format::batch_node(&meta))),
        ]);
        out.push(EncodedMessage::new(header::DICTIONARY_BATCH, header, bytes));
    }
    let mut body = Body::default();
    for column in &columns {
        body.array(column)?;
    }
    let (meta, bytes) = body.finish(batch.num_rows());
    out.push(EncodedMessage::new(header::RECORD_BATCH, format::batch_node(&meta), bytes));
    Ok(out)
}

/// The buffers and nodes of a batch's body being written.
#[derive(Default)]
struct Body {
    bytes: Vec<u8>,
    meta: BatchMeta,
}

impl Body {
    fn buffer(&mut self, bytes: &[u8]) {
        pad(&mut self.bytes);
        let offset = i64::try_from(self.bytes.len()).expect("a body fits 64 bits");
        let len = i64::try_from(bytes.len()).expect("a buffer fits 64 bits");
        self.meta.buffers.push((offset, len));
        self.bytes.extend_from_slice(bytes);
    }

    /// An array with offset zero holding only its rows: a slice is copied first, so its buffers start where the
    /// format expects and carry none of its parent's other rows.
    fn array(&mut self, data: &ArrayData) -> Result<(), ArrowError> {
        let sliced = data.offset() != 0
            || data.nulls().is_some_and(|n| n.inner().offset() != 0)
            || holds_more_than_its_rows(data);
        if sliced && self.flat_slice(data) {
            return Ok(());
        }
        let copy;
        let data = if sliced {
            copied_slice(data.len());
            let mut builder = MutableArrayData::new(vec![data], true, data.len());
            builder.try_extend(0, 0, data.len())?;
            copy = builder.freeze();
            &copy
        } else {
            data
        };
        // A copy keeps every data buffer its views point into; only the bytes of its own rows are written.
        if view_bytes_unused(data) {
            let compact = match data.data_type() {
                DataType::Utf8View => StringViewArray::from(data.clone()).gc().into_data(),
                _ => BinaryViewArray::from(data.clone()).gc().into_data(),
            };
            return self.tight_array(&compact);
        }
        self.tight_array(data)
    }

    /// A slice of a column of numbers, texts or binary values, written from where it starts: its rows of each
    /// buffer, and the offsets of its values counted from the first, with no copy of the slice made first.
    /// Whether it was such a column. The rows an operator gives of a batch at a step are a slice of it, and
    /// copying one before writing it took 4.2 ns a row with a text, against 0.6 for a whole batch (example
    /// `exchange_floor`).
    fn flat_slice(&mut self, data: &ArrayData) -> bool {
        let (offset, len) = (data.offset(), data.len());
        let width = match data.data_type() {
            DataType::Utf8 | DataType::Binary => None,
            DataType::Boolean | DataType::Dictionary(..) => return false,
            other => match other.primitive_width() {
                Some(width) if data.buffers().len() == 1 && data.child_data().is_empty() => {
                    Some(width)
                }
                _ => return false,
            },
        };
        let nulls = data.nulls().filter(|nulls| nulls.null_count() > 0);
        let count = |value: usize| i64::try_from(value).expect("a count fits 64 bits");
        self.meta.nodes.push((count(len), count(nulls.map_or(0, |nulls| nulls.null_count()))));
        match nulls {
            Some(nulls) => {
                let bits = nulls.inner().sliced();
                self.buffer(&bits.as_slice()[..len.div_ceil(8).min(bits.len())]);
            }
            None => self.buffer(&[]),
        }
        match width {
            Some(width) => {
                self.buffer(&data.buffers()[0].as_slice()[offset * width..(offset + len) * width]);
            }
            None => {
                let offsets = &data.buffers()[0].typed_data::<i32>()[offset..=offset + len];
                let (first, last) = (offsets[0], offsets[len]);
                let rebased: Vec<i32> = offsets.iter().map(|at| at - first).collect();
                self.buffer(Buffer::from_vec(rebased).as_slice());
                let (first, last) = (first.max(0) as usize, last.max(0) as usize);
                self.buffer(&data.buffers()[1].as_slice()[first..last]);
            }
        }
        true
    }

    /// An array with offset zero whose buffers and children hold only its rows.
    fn tight_array(&mut self, data: &ArrayData) -> Result<(), ArrowError> {
        let len = i64::try_from(data.len()).expect("a length fits 64 bits");
        let nulls = i64::try_from(data.null_count()).expect("a count fits 64 bits");
        self.meta.nodes.push((len, nulls));
        if let DataType::Null = data.data_type() {
            return Ok(());
        }
        if let DataType::Union(..) = data.data_type() {
            // A union has no validity bitmap: its type ids, its offsets when dense, and its children.
            for b in data.buffers() {
                self.buffer(b.as_slice());
            }
            for child in data.child_data() {
                self.array(child)?;
            }
            return Ok(());
        }
        let validity =
            data.nulls().filter(|n| n.null_count() > 0).map(|n| n.inner().inner().as_slice());
        self.buffer(validity.map_or(&[][..], |v| &v[..data.len().div_ceil(8).min(v.len())]));
        match data.data_type() {
            DataType::Dictionary(..) => self.buffer(data.buffers()[0].as_slice()),
            DataType::Struct(_) | DataType::FixedSizeList(..) => {}
            DataType::List(_) | DataType::LargeList(_) | DataType::Map(..) => {
                self.buffer(data.buffers()[0].as_slice());
            }
            DataType::Utf8View | DataType::BinaryView => {
                for b in data.buffers() {
                    self.buffer(b.as_slice());
                }
                let variadic =
                    i64::try_from(data.buffers().len() - 1).expect("a count fits 64 bits");
                self.meta.variadic.push(variadic);
            }
            DataType::RunEndEncoded(..) | DataType::ListView(_) | DataType::LargeListView(_) => {
                return Err(ArrowError::NotYetImplemented(format!(
                    "the exchange format of the node does not write {}",
                    data.data_type()
                )));
            }
            _ => {
                for b in data.buffers() {
                    self.buffer(b.as_slice());
                }
            }
        }
        if !matches!(data.data_type(), DataType::Dictionary(..)) {
            for child in data.child_data() {
                self.array(child)?;
            }
        }
        Ok(())
    }

    fn finish(mut self, length: usize) -> (BatchMeta, Vec<u8>) {
        pad(&mut self.bytes);
        self.meta.length = i64::try_from(length).expect("a length fits 64 bits");
        (self.meta, self.bytes)
    }
}

#[cfg(test)]
thread_local! {
    /// The rows of the slices this thread's writers copied before they wrote them ([`copied_slice`]).
    static COPIED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Counts, in the tests, the rows of a slice copied before it is written.
#[inline]
fn copied_slice(rows: usize) {
    #[cfg(test)]
    COPIED.with(|copied| copied.set(copied.get() + rows as u64));
    #[cfg(not(test))]
    let _ = rows;
}

/// Whether an array with offset zero keeps more than its rows: a slice that starts at its parent's first row has
/// offset zero but its parent's whole buffers and children, which the format would carry as they are.
fn holds_more_than_its_rows(data: &ArrayData) -> bool {
    let len = data.len();
    let buffer_over = |index: usize, needed: usize| data.buffers()[index].len() > needed;
    let children_over = |needed: usize| data.child_data().iter().any(|c| c.len() > needed);
    match data.data_type() {
        DataType::Boolean => buffer_over(0, len.div_ceil(8)),
        DataType::Utf8 | DataType::Binary => {
            let (start, end) = value_range(data.buffer::<i32>(0), len);
            start > 0 || buffer_over(0, (len + 1) * 4) || buffer_over(1, end)
        }
        DataType::LargeUtf8 | DataType::LargeBinary => {
            let (start, end) = value_range(data.buffer::<i64>(0), len);
            start > 0 || buffer_over(0, (len + 1) * 8) || buffer_over(1, end)
        }
        DataType::List(_) | DataType::Map(..) => {
            let (start, end) = value_range(data.buffer::<i32>(0), len);
            start > 0 || buffer_over(0, (len + 1) * 4) || children_over(end)
        }
        DataType::LargeList(_) => {
            let (start, end) = value_range(data.buffer::<i64>(0), len);
            start > 0 || buffer_over(0, (len + 1) * 8) || children_over(end)
        }
        DataType::FixedSizeList(_, size) => {
            children_over(len * usize::try_from(*size).expect("a list size is not negative"))
        }
        DataType::Struct(_) => children_over(len),
        DataType::Union(_, UnionMode::Sparse) => buffer_over(0, len) || children_over(len),
        DataType::Union(_, UnionMode::Dense) => buffer_over(0, len) || buffer_over(1, len * 4),
        DataType::Utf8View | DataType::BinaryView => buffer_over(0, len * 16),
        DataType::FixedSizeBinary(size) => {
            buffer_over(0, len * usize::try_from(*size).expect("a width is not negative"))
        }
        DataType::Dictionary(key, _) => {
            key.primitive_width().is_some_and(|width| buffer_over(0, len * width))
        }
        other => match other.primitive_width() {
            Some(width) if !data.buffers().is_empty() => buffer_over(0, len * width),
            _ => false,
        },
    }
}

/// Whether the data buffers of a view array hold bytes none of its views points to.
fn view_bytes_unused(data: &ArrayData) -> bool {
    if !matches!(data.data_type(), DataType::Utf8View | DataType::BinaryView) {
        return false;
    }
    let held: usize = data.buffers()[1..].iter().map(|b| b.len()).sum();
    if held == 0 {
        return false;
    }
    let used: usize = data.buffer::<u128>(0)[..data.len()]
        .iter()
        .map(|&view| view as u32 as usize)
        .filter(|&len| len > MAX_INLINE_VIEW_LEN)
        .sum();
    used < held
}

/// The longest value a view holds inline, without a data buffer.
const MAX_INLINE_VIEW_LEN: usize = 12;

/// The first and the end offset of the values of `len` rows; an empty offsets buffer has none.
fn value_range<O: Copy + TryInto<usize>>(offsets: &[O], len: usize) -> (usize, usize) {
    let at = |row: usize| offsets.get(row).and_then(|&o| o.try_into().ok()).unwrap_or(0);
    (at(0), at(len))
}

/// The dictionaries of an array, depth first in the order the schema numbers its dictionary fields.
fn dictionaries<'a>(data: &'a ArrayData, out: &mut Vec<&'a ArrayData>) {
    if let DataType::Dictionary(..) = data.data_type() {
        out.push(&data.child_data()[0]);
        dictionaries(&data.child_data()[0], out);
        return;
    }
    for child in data.child_data() {
        dictionaries(child, out);
    }
}

impl StreamWriter {
    /// Starts a stream of batches of `schema`, writing its schema message to `out`.
    pub fn try_new(schema: SchemaRef, out: &mut Vec<u8>) -> Result<StreamWriter, ArrowError> {
        schema_message(&schema)?.encapsulate(out);
        Ok(StreamWriter { schema, finished: false })
    }

    /// Writes a batch, after the dictionaries of its columns.
    pub fn write(&mut self, batch: &RecordBatch, out: &mut Vec<u8>) -> Result<(), ArrowError> {
        if self.finished {
            return Err(ArrowError::IpcError("the stream has ended".into()));
        }
        if batch.schema_ref().fields != self.schema.fields {
            return Err(ArrowError::SchemaError(
                "a batch of another schema than the stream's".into(),
            ));
        }
        for message in batch_messages(batch)? {
            message.encapsulate(out);
        }
        Ok(())
    }

    /// Ends the stream with its marker.
    pub fn finish(&mut self, out: &mut Vec<u8>) {
        if !self.finished {
            out.extend_from_slice(&END_OF_STREAM);
            self.finished = true;
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use std::rc::Rc;

    use super::*;
    use crate::array::{
        ArrayRef, BinaryArray, Float64Array, Int64Array, ListArray, StringArray,
        TimestampMillisecondArray,
    };
    use crate::datatypes::Int32Type;
    use crate::ipc::{StreamItem, StreamReader};
    use crate::schema::Field;

    fn batch(columns: Vec<(&str, ArrayRef)>) -> RecordBatch {
        let fields: Vec<Field> = columns
            .iter()
            .map(|(name, a)| Field::new(*name, a.data_type().clone(), true))
            .collect();
        let arrays = columns.into_iter().map(|(_, array)| array).collect();
        RecordBatch::try_new(Rc::new(Schema::new(fields)), arrays).expect("a batch")
    }

    fn back(batch: &RecordBatch) -> RecordBatch {
        let mut bytes = Vec::new();
        schema_message(&batch.schema()).expect("a schema").encapsulate(&mut bytes);
        for message in batch_messages(batch).expect("messages") {
            message.encapsulate(&mut bytes);
        }
        let mut reader = StreamReader::default();
        reader.push(&bytes);
        assert!(matches!(reader.next_item(), Ok(Some(StreamItem::Schema(_)))));
        match reader.next_item().expect("a stream") {
            Some(StreamItem::Batch(batch)) => batch,
            _ => panic!("the messages hold a batch"),
        }
    }

    /// The rows an operator gives of a batch at a step are a slice of it. A slice of numbers, texts and binary
    /// values is written from where it starts, with no copy made of it first; one of another kind of column, a
    /// list here, is copied as before.
    #[test]
    fn a_slice_of_numbers_and_texts_is_written_without_a_copy_of_it() {
        let rows = 1_000_i64;
        let flat = batch(vec![
            ("n", Rc::new(Int64Array::from_iter((0..rows).map(|n| (n % 7 != 0).then_some(n))))),
            ("f", Rc::new(Float64Array::from_iter_values((0..rows).map(|n| n as f64 / 4.0)))),
            ("at", Rc::new(TimestampMillisecondArray::from_iter_values(0..rows))),
            (
                "s",
                Rc::new(StringArray::from_iter(
                    (0..rows).map(|n| (n % 5 != 0).then(|| format!("text {n}"))),
                )),
            ),
            (
                "b",
                Rc::new(BinaryArray::from_iter_values(
                    (0..rows).map(|n| vec![n as u8; (n % 9) as usize]),
                )),
            ),
        ]);
        for (from, count) in [(1, 999), (333, 200), (0, 10), (990, 10), (500, 0)] {
            let slice = flat.slice(from, count);
            COPIED.with(|copied| copied.set(0));
            assert_eq!(back(&slice), slice, "rows {from}..+{count}");
            assert_eq!(COPIED.with(std::cell::Cell::get), 0, "rows {from}..+{count} copied first");
        }
        let lists = ListArray::from_iter_primitive::<Int32Type, _, _>(
            (0..rows as i32).map(|n| Some(vec![Some(n), Some(n + 1)])),
        );
        let nested = batch(vec![("l", Rc::new(lists))]);
        let slice = nested.slice(10, 20);
        assert_eq!(back(&slice), slice);
        assert_eq!(COPIED.with(std::cell::Cell::get), 20, "the rows of a slice of lists");
    }
}
