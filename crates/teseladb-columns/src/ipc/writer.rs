//! The writer of a stream of the exchange format.

use super::format::{self, BatchMeta, header};
use super::{ALIGNMENT, CONTINUATION, END_OF_STREAM, flatbuf};
use crate::array::RecordBatch;
use crate::data::ArrayData;
use crate::data::transform::MutableArrayData;
use crate::error::ArrowError;
use crate::schema::{DataType, SchemaRef};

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

/// Writes a message: its marker, its metadata's length, its metadata and its body.
fn message(out: &mut Vec<u8>, kind: u8, header: flatbuf::Node, body: &[u8]) {
    let body_len = i64::try_from(body.len()).expect("a body fits 64 bits");
    let metadata = flatbuf::finish(format::message(kind, header, body_len));
    out.extend_from_slice(&CONTINUATION.to_le_bytes());
    let len = i32::try_from(metadata.len()).expect("the metadata of a message fits 32 bits");
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&metadata);
    out.extend_from_slice(body);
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

    /// An array with offset zero: a slice is copied first, so its buffers start where the format expects.
    fn array(&mut self, data: &ArrayData) -> Result<(), ArrowError> {
        let sliced = data.offset() != 0 || data.nulls().is_some_and(|n| n.inner().offset() != 0);
        if sliced {
            let mut copy = MutableArrayData::new(vec![data], true, data.len());
            copy.try_extend(0, 0, data.len())?;
            return self.array(&copy.freeze());
        }
        let len = i64::try_from(data.len()).expect("a length fits 64 bits");
        let nulls = i64::try_from(data.null_count()).expect("a count fits 64 bits");
        self.meta.nodes.push((len, nulls));
        if let DataType::Null = data.data_type() {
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
            DataType::Union(..)
            | DataType::RunEndEncoded(..)
            | DataType::ListView(_)
            | DataType::LargeListView(_) => {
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
        let (node, _) = format::schema_node(&schema)?;
        message(out, header::SCHEMA, node, &[]);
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
        let columns: Vec<ArrayData> = batch.columns().iter().map(|c| c.to_data()).collect();
        let mut dicts = Vec::new();
        for column in &columns {
            dictionaries(column, &mut dicts);
        }
        for (id, values) in dicts.into_iter().enumerate() {
            let mut body = Body::default();
            body.array(values)?;
            let (meta, bytes) = body.finish(values.len());
            let id = i64::try_from(id).expect("an identifier fits 64 bits");
            let header = flatbuf::Node::Table(vec![
                (0, flatbuf::Field::I64(id)),
                (1, flatbuf::Field::Ref(format::batch_node(&meta))),
            ]);
            message(out, header::DICTIONARY_BATCH, header, &bytes);
        }
        let mut body = Body::default();
        for column in &columns {
            body.array(column)?;
        }
        let (meta, bytes) = body.finish(batch.num_rows());
        message(out, header::RECORD_BATCH, format::batch_node(&meta), &bytes);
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
