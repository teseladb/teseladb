//! The reader of a stream of the exchange format: bytes in as they arrive, the schema and each batch out.

use crate::hash_table::HashMap;
use std::rc::Rc;

use super::format::{BatchMeta, Header, read_message};
use super::{ALIGNMENT, CONTINUATION};
use crate::array::{RecordBatch, RecordBatchOptions, make_array};
use crate::buffer::{Buffer, MutableBuffer};
use crate::data::ArrayData;
use crate::data::transform::MutableArrayData;
use crate::error::ArrowError;
use crate::schema::{DataType, Field, Schema, SchemaRef};

/// The most bytes a message may declare by default, metadata and body together: 2 GiB.
pub const DEFAULT_MAX_MESSAGE: usize = 1 << 31;

/// What a stream gives.
#[derive(Debug)]
pub enum StreamItem {
    /// The schema, first.
    Schema(SchemaRef),
    /// A batch.
    Batch(RecordBatch),
    /// The end marker: nothing follows.
    End,
}

/// Reads a stream from the bytes given to it.
pub struct StreamReader {
    input: Vec<u8>,
    max_message: usize,
    schema: Option<SchemaRef>,
    dict_ids: Vec<i64>,
    dictionaries: HashMap<i64, ArrayData>,
    ended: bool,
}

fn damaged(what: &str) -> ArrowError {
    ArrowError::IpcError(format!("damaged stream of the exchange format: {what}"))
}

/// The buffer cut to whole values of `width` bytes. A damaged length that leaves part of a value would otherwise
/// reach the typed views of the validation, which take whole values only; cut, a buffer too short for its rows
/// fails that validation with an error.
fn whole(buffer: Buffer, width: usize) -> Buffer {
    let rest = buffer.len() % width.max(1);
    if rest == 0 { buffer } else { buffer.slice_with_length(0, buffer.len() - rest) }
}

fn size(value: i64, what: &str) -> Result<usize, ArrowError> {
    usize::try_from(value).map_err(|_| damaged(what))
}

/// The buffers and nodes of one body, taken in order.
struct Parts<'a> {
    body: &'a Buffer,
    meta: &'a BatchMeta,
    node: usize,
    buffer: usize,
    variadic: usize,
    dict_ids: &'a [i64],
    dict_next: usize,
    dictionaries: &'a HashMap<i64, ArrayData>,
}

impl Parts<'_> {
    fn node(&mut self) -> Result<(usize, usize), ArrowError> {
        let (len, nulls) =
            *self.meta.nodes.get(self.node).ok_or_else(|| damaged("fewer nodes than arrays"))?;
        self.node += 1;
        let (len, nulls) = (size(len, "a node's length")?, size(nulls, "a node's nulls")?);
        if nulls > len {
            return Err(damaged("more nulls than rows"));
        }
        Ok((len, nulls))
    }

    fn buffer(&mut self) -> Result<Buffer, ArrowError> {
        let (offset, len) = *self
            .meta
            .buffers
            .get(self.buffer)
            .ok_or_else(|| damaged("fewer buffers than arrays"))?;
        self.buffer += 1;
        let (offset, len) = (size(offset, "a buffer's offset")?, size(len, "a buffer's length")?);
        if offset.checked_add(len).is_none_or(|end| end > self.body.len()) {
            return Err(damaged("a buffer outside its body"));
        }
        Ok(self.body.slice_with_length(offset, len))
    }

    fn validity(&mut self, len: usize, nulls: usize) -> Result<Option<Buffer>, ArrowError> {
        let bits = self.buffer()?;
        if nulls == 0 {
            return Ok(None);
        }
        if bits.len() < len.div_ceil(8) {
            return Err(damaged("a validity bitmap shorter than its rows"));
        }
        Ok(Some(bits))
    }

    fn array(&mut self, field: &Field) -> Result<ArrayData, ArrowError> {
        self.array_of(field.data_type())
    }

    fn array_of(&mut self, data_type: &DataType) -> Result<ArrayData, ArrowError> {
        let (len, nulls) = self.node()?;
        if let DataType::Null = data_type {
            return ArrayData::try_new(DataType::Null, len, None, 0, Vec::new(), Vec::new());
        }
        if let DataType::Union(fields, mode) = data_type {
            // No validity bitmap: the type ids, the offsets of a dense union, and a child for each field.
            if nulls != 0 {
                return Err(damaged("a union with nulls of its own"));
            }
            let mut buffers = vec![self.buffer()?];
            if *mode == crate::schema::UnionMode::Dense {
                buffers.push(whole(self.buffer()?, 4));
            }
            let children =
                fields.iter().map(|(_, f)| self.array(f)).collect::<Result<Vec<_>, _>>()?;
            return ArrayData::builder(data_type.clone())
                .len(len)
                .buffers(buffers)
                .child_data(children)
                .align_buffers(true)
                .build();
        }
        let validity = self.validity(len, nulls)?;
        let (buffers, children) = match data_type {
            DataType::Dictionary(key, _) => {
                let id = *self
                    .dict_ids
                    .get(self.dict_next)
                    .ok_or_else(|| damaged("a dictionary field without id"))?;
                self.dict_next += 1;
                let values = self
                    .dictionaries
                    .get(&id)
                    .cloned()
                    .ok_or_else(|| damaged("a batch before its dictionary"))?;
                (vec![whole(self.buffer()?, key.primitive_width().unwrap_or(1))], vec![values])
            }
            DataType::Struct(fields) => {
                let children =
                    fields.iter().map(|f| self.array(f)).collect::<Result<Vec<_>, _>>()?;
                (Vec::new(), children)
            }
            DataType::FixedSizeList(child, _) => (Vec::new(), vec![self.array(child)?]),
            DataType::List(child) | DataType::Map(child, _) => {
                let offsets = whole(self.buffer()?, 4);
                (vec![offsets], vec![self.array(child)?])
            }
            DataType::LargeList(child) => {
                let offsets = whole(self.buffer()?, 8);
                (vec![offsets], vec![self.array(child)?])
            }
            DataType::Utf8View | DataType::BinaryView => {
                let count = *self
                    .meta
                    .variadic
                    .get(self.variadic)
                    .ok_or_else(|| damaged("a view without its count"))?;
                self.variadic += 1;
                let count = size(count, "a view's count")?;
                if count > self.meta.buffers.len() {
                    return Err(damaged("more data buffers than buffers"));
                }
                let mut buffers =
                    (0..=count).map(|_| self.buffer()).collect::<Result<Vec<_>, _>>()?;
                buffers[0] = whole(buffers[0].clone(), 16);
                (buffers, Vec::new())
            }
            DataType::Utf8 | DataType::Binary => {
                (vec![whole(self.buffer()?, 4), self.buffer()?], Vec::new())
            }
            DataType::LargeUtf8 | DataType::LargeBinary => {
                (vec![whole(self.buffer()?, 8), self.buffer()?], Vec::new())
            }
            DataType::RunEndEncoded(..) | DataType::ListView(_) | DataType::LargeListView(_) => {
                return Err(ArrowError::NotYetImplemented(format!(
                    "the exchange format of the node does not read {data_type}"
                )));
            }
            other => {
                (vec![whole(self.buffer()?, other.primitive_width().unwrap_or(1))], Vec::new())
            }
        };
        // A writer may align its buffers to 8 bytes only: the few whose type needs more (views and 128-bit values
        // take 16) are copied to aligned memory, the rest stay in the body. The validation is the full one.
        ArrayData::builder(data_type.clone())
            .len(len)
            .null_bit_buffer(validity)
            .buffers(buffers)
            .child_data(children)
            .align_buffers(true)
            .build()
    }
}

/// The type of the dictionary of identifier `id` in a schema, depth first as the identifiers were given.
fn dictionary_type(schema: &Schema, ids: &[i64], id: i64) -> Option<DataType> {
    fn walk(data_type: &DataType, out: &mut Vec<DataType>) {
        match data_type {
            DataType::Dictionary(_, value) => {
                out.push(value.as_ref().clone());
                walk(value, out);
            }
            DataType::Struct(fields) => fields.iter().for_each(|f| walk(f.data_type(), out)),
            DataType::List(c)
            | DataType::LargeList(c)
            | DataType::FixedSizeList(c, _)
            | DataType::Map(c, _) => {
                walk(c.data_type(), out);
            }
            _ => {}
        }
    }
    let mut types = Vec::new();
    schema.fields.iter().for_each(|f| walk(f.data_type(), &mut types));
    ids.iter().position(|i| *i == id).and_then(|at| types.get(at).cloned())
}

/// The schema of a schema message as a stream has it (marker, length, metadata), as Flight carries a flight's
/// schema.
///
/// The metadata is read as its length says, padded to eight bytes or not: older writers stored a file's schema
/// message unpadded. A schema message carries no body.
pub fn schema_of_message(bytes: &[u8]) -> Result<SchemaRef, ArrowError> {
    let word = |at: usize| {
        bytes.get(at..at + 4).map(|w| u32::from_le_bytes(w.try_into().expect("four bytes")))
    };
    if word(0) != Some(CONTINUATION) {
        return Err(damaged("a message without its marker"));
    }
    let meta_len = word(4)
        .and_then(|len| usize::try_from(len).ok())
        .ok_or_else(|| damaged("not a whole schema message"))?;
    let metadata =
        bytes.get(8..8 + meta_len).ok_or_else(|| damaged("not a whole schema message"))?;
    match read_message(metadata)? {
        (Header::Schema(schema, _), 0) => Ok(Rc::new(schema)),
        _ => Err(damaged("not a whole schema message")),
    }
}

impl Default for StreamReader {
    fn default() -> Self {
        StreamReader::new(DEFAULT_MAX_MESSAGE)
    }
}

impl std::fmt::Debug for StreamReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamReader")
            .field("pending", &self.input.len())
            .field("schema", &self.schema.is_some())
            .field("ended", &self.ended)
            .finish()
    }
}

impl StreamReader {
    /// A reader of messages of `max_message` bytes at most.
    pub fn new(max_message: usize) -> StreamReader {
        StreamReader {
            input: Vec::new(),
            max_message,
            schema: None,
            dict_ids: Vec::new(),
            dictionaries: <HashMap<_, _>>::default(),
            ended: false,
        }
    }

    /// Takes the next bytes of the stream.
    pub fn push(&mut self, bytes: &[u8]) {
        self.input.extend_from_slice(bytes);
    }

    /// The bytes taken that no item was made of yet: none once every whole message pushed was given.
    #[must_use]
    pub fn pending(&self) -> usize {
        self.input.len()
    }

    /// The next item, or `None` while it has not arrived whole.
    pub fn next_item(&mut self) -> Result<Option<StreamItem>, ArrowError> {
        let input = std::mem::take(&mut self.input);
        let read = self.read(&input);
        self.input = input;
        let (item, used) = read?;
        self.input.drain(..used);
        Ok(item)
    }

    /// The next item of the whole messages at the start of `bytes`, read where they are, and how many of the bytes
    /// were read: the messages of dictionaries the reader took in, and the one that gave the item. `None` when no
    /// whole message that gives an item is there. The bytes are not kept: whoever holds whole messages, as a frame
    /// of an exchange does, reads them without handing them over first.
    pub fn read(&mut self, bytes: &[u8]) -> Result<(Option<StreamItem>, usize), ArrowError> {
        let mut used = 0;
        loop {
            if self.ended {
                return Ok((Some(StreamItem::End), used));
            }
            let rest = &bytes[used..];
            if rest.len() < 8 {
                return Ok((None, used));
            }
            let word =
                |at: usize| u32::from_le_bytes(rest[at..at + 4].try_into().expect("four bytes"));
            if word(0) != CONTINUATION {
                return Err(damaged("a message without its marker"));
            }
            let meta_len = usize::try_from(word(4)).map_err(|_| damaged("a length"))?;
            if meta_len == 0 {
                self.ended = true;
                return Ok((Some(StreamItem::End), used + 8));
            }
            if meta_len > self.max_message || !meta_len.is_multiple_of(ALIGNMENT) {
                return Err(damaged("a metadata length"));
            }
            if rest.len() < 8 + meta_len {
                return Ok((None, used));
            }
            let (header, body_len) = read_message(&rest[8..8 + meta_len])?;
            let body_len = size(body_len, "a body length")?;
            if body_len > self.max_message - meta_len {
                return Err(damaged("a body over the limit"));
            }
            let total = 8 + meta_len + body_len;
            if rest.len() < total {
                return Ok((None, used));
            }
            // The body in memory aligned as the columns' buffers are, so that its buffers are taken without copying.
            let mut aligned = MutableBuffer::with_capacity(body_len);
            aligned.extend_from_slice(&rest[8 + meta_len..total]);
            let body = Buffer::from(aligned);
            used += total;
            if let Some(item) = self.take(header, &body)? {
                return Ok((Some(item), used));
            }
        }
    }

    fn parts<'a>(&'a self, body: &'a Buffer, meta: &'a BatchMeta) -> Parts<'a> {
        Parts {
            body,
            meta,
            node: 0,
            buffer: 0,
            variadic: 0,
            dict_ids: &self.dict_ids,
            dict_next: 0,
            dictionaries: &self.dictionaries,
        }
    }

    fn take(&mut self, header: Header, body: &Buffer) -> Result<Option<StreamItem>, ArrowError> {
        match header {
            Header::Schema(schema, ids) => {
                if self.schema.is_some() {
                    return Err(damaged("a second schema"));
                }
                let schema = Rc::new(schema);
                self.schema = Some(schema.clone());
                self.dict_ids = ids;
                Ok(Some(StreamItem::Schema(schema)))
            }
            Header::Dictionary { id, batch, delta } => {
                let schema =
                    self.schema.clone().ok_or_else(|| damaged("a dictionary before the schema"))?;
                let value_type = dictionary_type(&schema, &self.dict_ids, id)
                    .ok_or_else(|| damaged("an unknown dictionary"))?;
                let values = {
                    let mut parts = self.parts(body, &batch);
                    let values = parts.array_of(&value_type)?;
                    if values.len() != size(batch.length, "a dictionary's length")? {
                        return Err(damaged("a dictionary of another length than its batch"));
                    }
                    values
                };
                let values = match (delta, self.dictionaries.get(&id)) {
                    (true, Some(old)) => {
                        let mut both = MutableArrayData::new(
                            vec![old, &values],
                            false,
                            old.len() + values.len(),
                        );
                        both.try_extend(0, 0, old.len())?;
                        both.try_extend(1, 0, values.len())?;
                        both.freeze()
                    }
                    _ => values,
                };
                self.dictionaries.insert(id, values);
                Ok(None)
            }
            Header::Batch(meta) => {
                let schema =
                    self.schema.clone().ok_or_else(|| damaged("a batch before the schema"))?;
                let rows = size(meta.length, "a batch's length")?;
                let columns = {
                    let mut parts = self.parts(body, &meta);
                    schema
                        .fields
                        .iter()
                        .map(|f| parts.array(f).map(make_array))
                        .collect::<Result<Vec<_>, _>>()?
                };
                let options = RecordBatchOptions::new().with_row_count(Some(rows));
                RecordBatch::try_new_with_options(schema, columns, &options)
                    .map(|b| Some(StreamItem::Batch(b)))
            }
        }
    }
}
