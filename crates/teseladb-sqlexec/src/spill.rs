//! The spill of an operator to the node's temporary store (025 FR-035), as requests to its driver.
//!
//! A batch is written as units, each after its length in four bytes, and the stream of units is cut into chunks of
//! at most [`SPILL_CHUNK_BYTES`], whatever the units: a unit larger than a chunk spans several. The operator asks
//! its driver to append each chunk with [`IoRequest::SpillWrite`] and reads them back one by one with
//! [`IoRequest::SpillRead`]; no step writes or reads more than one chunk.
//!
//! A unit is a run of the rows of a batch as the messages of the exchange format of columns
//! (`teseladb_columns::ipc`): the buffers of its arrays as they are, which its reader checks, every length and every
//! array, as it builds them. A batch whose rows went one by one in the row format paid 14 to 44 ns a row to be
//! encoded, checked and decoded, where copying its buffers takes under one (example `exchange_floor`). Only a schema
//! with a type that format does not write keeps the row format, each row a unit.

use std::collections::VecDeque;

use teseladb_columns::array::ArrayRef;
use teseladb_columns::compute::{cast, concat_batches};
use teseladb_columns::datatypes::{DataType, SchemaRef};
use teseladb_columns::ipc::{StreamItem, StreamReader, batch_messages, schema_message};
use teseladb_columns::record_batch::{RecordBatch, RecordBatchOptions};
use teseladb_columns::row::{RowConverter, SortField};
use teseladb_sqlplan::common::{Result, SqlError};

use crate::cut::rows_bytes;
use crate::error;
use crate::operator::{IoRequest, IoResult, SPILL_CHUNK_BYTES, SpillFile};

/// The most bytes of a unit of rows: a batch of more goes as several units. A frame of an exchange carries a few of
/// them, a chunk of a spill too, and none is larger than what its reader builds at one go.
pub const UNIT_BYTES: usize = 256 * 1024;

/// How a codec writes the rows of a batch.
#[derive(Debug)]
enum Layout {
    /// Runs of rows as messages of the exchange format of columns: the schema as its message, which a reader of
    /// units reads first.
    Columns { schema: Vec<u8> },
    /// Each row in the row format: a schema with a type the exchange format of columns does not write.
    Rows(RowConverter),
}

/// Whether the exchange format of columns writes a column of `data_type`: every type but those its writer
/// refuses, at any depth.
fn written_as_columns(data_type: &DataType) -> bool {
    match data_type {
        DataType::RunEndEncoded(..) | DataType::ListView(_) | DataType::LargeListView(_) => false,
        DataType::List(field)
        | DataType::LargeList(field)
        | DataType::FixedSizeList(field, _)
        | DataType::Map(field, _) => written_as_columns(field.data_type()),
        DataType::Struct(fields) => fields.iter().all(|f| written_as_columns(f.data_type())),
        DataType::Union(fields, _) => fields.iter().all(|(_, f)| written_as_columns(f.data_type())),
        DataType::Dictionary(_, values) => written_as_columns(values),
        _ => true,
    }
}

/// Turns batches of one schema into chunks of the temporary store and back.
#[derive(Debug)]
pub struct SpillCodec {
    schema: SchemaRef,
    layout: Layout,
    unit_bytes: usize,
}

fn malformed() -> SqlError {
    error::internal("the rows of an exchange frame are not whole rows")
}

/// The length of the unit at the start of `bytes` and what follows its four bytes, if they are there.
fn unit_head(bytes: &[u8]) -> Option<(usize, &[u8])> {
    let (head, tail) = bytes.split_at_checked(4)?;
    Some((u32::from_le_bytes([head[0], head[1], head[2], head[3]]) as usize, tail))
}

impl SpillCodec {
    /// A codec of batches with `schema`.
    pub fn try_new(schema: SchemaRef) -> Result<Self> {
        let columns = schema.fields().iter().all(|field| written_as_columns(field.data_type()));
        let message = columns.then(|| schema_message(&schema).ok()).flatten();
        let layout = match message {
            Some(message) => {
                let mut bytes = Vec::new();
                message.encapsulate(&mut bytes);
                Layout::Columns { schema: bytes }
            }
            None => {
                let fields = schema
                    .fields()
                    .iter()
                    .map(|field| SortField::new(field.data_type().clone()))
                    .collect();
                Layout::Rows(RowConverter::new(fields)?)
            }
        };
        Ok(Self { schema, layout, unit_bytes: UNIT_BYTES })
    }

    /// The schema of the batches.
    pub fn schema(&self) -> &SchemaRef {
        &self.schema
    }

    /// Units weigh `bytes` at most with their length, and never more than [`UNIT_BYTES`], unless one is a row
    /// alone: what a frame of an exchange carries, so that a batch is cut into units that fit one.
    pub fn set_unit_bytes(&mut self, bytes: usize) {
        self.unit_bytes = bytes.clamp(1, UNIT_BYTES);
    }

    /// Appends the rows of `batch` to `out` as units, each after its length in four bytes.
    pub fn encode_into(&self, batch: &RecordBatch, out: &mut Vec<u8>) -> Result<()> {
        if batch.num_rows() == 0 {
            return Ok(());
        }
        match &self.layout {
            Layout::Columns { .. } => self.encode_columns(batch, out),
            Layout::Rows(converter) => Self::encode_rows(converter, batch, out),
        }
    }

    /// The rows of `batch` in runs that weigh at most `unit_bytes` with their length, each as the messages of the
    /// exchange format of columns: the dictionaries its columns use and the batch. Only a row alone may weigh more.
    fn encode_columns(&self, batch: &RecordBatch, out: &mut Vec<u8>) -> Result<()> {
        let rows = batch.num_rows();
        // The rows of a unit by the bytes of their values, a first guess: what a unit weighs corrects it.
        let bytes = rows_bytes(batch, 0, rows).max(1);
        let mut per_unit = (rows.saturating_mul(self.unit_bytes) / bytes).clamp(1, rows);
        let mut from = 0;
        while from < rows {
            let count = per_unit.min(rows - from);
            let at = out.len();
            out.extend_from_slice(&[0; 4]);
            let messages = match count == rows {
                true => batch_messages(batch)?,
                false => batch_messages(&batch.slice(from, count))?,
            };
            for message in messages {
                message.encapsulate(out);
            }
            let weight = out.len() - at;
            if weight > self.unit_bytes && count > 1 {
                // Heavier than a unit may be: fewer rows, by what these weighed, and again.
                out.truncate(at);
                per_unit = (count.saturating_mul(self.unit_bytes) / weight).clamp(1, count - 1);
                continue;
            }
            let len = u32::try_from(weight - 4)
                .map_err(|_| error::internal("a unit of rows of more than 4 GiB"))?;
            out[at..at + 4].copy_from_slice(&len.to_le_bytes());
            from += count;
        }
        Ok(())
    }

    /// Each row of `batch` in the row format, after its length.
    fn encode_rows(converter: &RowConverter, batch: &RecordBatch, out: &mut Vec<u8>) -> Result<()> {
        if batch.num_columns() == 0 {
            // A batch without columns (`count(*)` reads none) still has its rows: each is a row of no bytes. The row
            // format counts the rows of the first column, so it would give none.
            for _ in 0..batch.num_rows() {
                out.extend_from_slice(&0_u32.to_le_bytes());
            }
            return Ok(());
        }
        let rows = converter.convert_columns(batch.columns())?;
        for row in rows.iter() {
            let data = row.data();
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(data);
        }
        Ok(())
    }

    /// Checks that `bytes`, units from another node as [`SpillCodec::encode_into`] writes them, are whole units. A
    /// unit of columns is checked as it is read: its reader checks every length and builds every array through its
    /// validation, so damaged bytes fail the statement. A row of the row format is checked here
    /// ([`RowConverter::check_row`]): the row decoders take their bytes as well formed, and a malformed row would
    /// stop the node instead. The node's own spill files are not checked: their units are the codec's.
    ///
    /// # Errors
    ///
    /// A length past the bytes, or a row that is not one.
    pub fn check_rows(&self, bytes: &[u8]) -> Result<()> {
        let mut rest = bytes;
        while !rest.is_empty() {
            let (len, tail) = unit_head(rest).ok_or_else(malformed)?;
            let (unit, tail) = tail.split_at_checked(len).ok_or_else(malformed)?;
            if let Layout::Rows(converter) = &self.layout {
                converter.check_row(unit).map_err(error::internal)?;
            }
            rest = tail;
        }
        Ok(())
    }

    /// The batch of the unit `unit`, messages of the exchange format of columns, read by `reader`, which keeps the
    /// schema from one unit to the next.
    fn decode_unit(
        &self,
        reader: &mut Option<Box<StreamReader>>,
        unit: &[u8],
    ) -> Result<RecordBatch> {
        let Layout::Columns { schema } = &self.layout else {
            return Err(error::internal("a unit of columns for a codec of rows"));
        };
        if reader.is_none() {
            // No message of a unit is larger than the unit, and a unit's length fits four bytes.
            let mut new = StreamReader::new(u32::MAX as usize);
            new.push(schema);
            if !matches!(new.next_item()?, Some(StreamItem::Schema(_))) {
                return Err(error::internal("the schema of a codec is not read back"));
            }
            *reader = Some(Box::new(new));
        }
        let Some(reader) = reader else {
            return Err(error::internal("a codec without the reader of its units"));
        };
        // The dictionaries of the batch come before it: the reader takes them in and gives the batch, read where
        // the unit is.
        let (Some(StreamItem::Batch(batch)), used) = reader.read(unit)? else {
            return Err(malformed());
        };
        if used != unit.len() {
            return Err(malformed());
        }
        // With the codec's own schema, the one the operators after the exchange or the spill were planned with.
        let options = RecordBatchOptions::new().with_row_count(Some(batch.num_rows()));
        Ok(RecordBatch::try_new_with_options(
            self.schema.clone(),
            batch.columns().to_vec(),
            &options,
        )?)
    }

    /// The rows of `bytes`, the whole units of a frame of an exchange, as one batch; `None` for no rows. The units
    /// are read where they are: a frame is not copied to be read.
    ///
    /// # Errors
    ///
    /// Bytes that are not whole units, or a unit that is not one.
    pub fn decode_frame(&self, bytes: &[u8]) -> Result<Option<RecordBatch>> {
        if matches!(self.layout, Layout::Rows(_)) {
            // A frame holds whole rows: the reader of one chunk gives them all.
            let mut reader = SpillReader::new(SpillFile(0), 1);
            let _ = reader.advance(self, None)?;
            return match reader.advance(self, Some(IoResult::Bytes(bytes.to_vec())))? {
                ReadStep::Batch(batch) => Ok(batch),
                _ => Err(malformed()),
            };
        }
        let mut reader = None;
        let mut batches = Vec::new();
        let mut rest = bytes;
        while !rest.is_empty() {
            let (len, tail) = unit_head(rest).ok_or_else(malformed)?;
            let (unit, tail) = tail.split_at_checked(len).ok_or_else(malformed)?;
            let batch = self.decode_unit(&mut reader, unit)?;
            if batch.num_rows() > 0 {
                batches.push(batch);
            }
            rest = tail;
        }
        Ok(match batches.len() {
            0 => None,
            1 => batches.pop(),
            _ => Some(concat_batches(&self.schema, &batches)?),
        })
    }

    /// The batch of `rows`, each the bytes of one row.
    fn decode_rows(&self, rows: &[&[u8]]) -> Result<RecordBatch> {
        let Layout::Rows(converter) = &self.layout else {
            return Err(error::internal("rows of the row format for a codec of columns"));
        };
        let parser = converter.parser();
        let decoded: Vec<ArrayRef> =
            converter.convert_rows(rows.iter().map(|bytes| parser.parse(bytes)))?;
        // The row format gives a dictionary back as its values, also inside a list or a struct: such a column is
        // made the schema's type again, the one the operators after the exchange or the spill were planned with.
        let columns = decoded
            .into_iter()
            .zip(self.schema.fields().iter())
            .map(|(column, field)| {
                if column.data_type() == field.data_type() {
                    Ok(column)
                } else {
                    Ok(cast(column.as_ref(), field.data_type())?)
                }
            })
            .collect::<Result<Vec<ArrayRef>>>()?;
        let options = RecordBatchOptions::new().with_row_count(Some(rows.len()));
        Ok(RecordBatch::try_new_with_options(self.schema.clone(), columns, &options)?)
    }
}

/// The bytes of a file a writer gathers before it writes them as a chunk ([`SpillWriter::gather`]): large enough that
/// a file of hundreds of megabytes is written in hundreds of requests, small enough that an operator with tens of
/// files open holds a few megabytes waiting.
pub const GATHER_BYTES: usize = SPILL_CHUNK_BYTES / 4;

/// Bytes waiting to be written, cut into chunks of at most [`SPILL_CHUNK_BYTES`].
#[derive(Debug, Default)]
pub struct SpillWriter {
    chunks: VecDeque<(SpillFile, Vec<u8>)>,
    /// What was gathered for each file and does not fill a chunk yet, in the order the files came.
    gathered: Vec<(SpillFile, Vec<u8>)>,
    written: Vec<(SpillFile, u32)>,
    waiting: bool,
    bytes: u64,
}

impl SpillWriter {
    /// Queues `bytes` to append to `file`, in chunks.
    pub fn queue(&mut self, file: SpillFile, bytes: Vec<u8>) {
        if bytes.is_empty() {
            return;
        }
        self.bytes += bytes.len() as u64;
        if bytes.len() <= SPILL_CHUNK_BYTES {
            self.chunks.push_back((file, bytes));
            return;
        }
        for piece in bytes.chunks(SPILL_CHUNK_BYTES) {
            self.chunks.push_back((file, piece.to_vec()));
        }
    }

    /// Queues `bytes` to append to `file` after what was gathered for it before: a chunk of [`GATHER_BYTES`] goes to be
    /// written when it is full, and the rest waits for more bytes or for [`SpillWriter::flush`]. An operator that
    /// writes many small pieces to several files (a hash join's partitions: a few rows of each batch to each) writes
    /// whole chunks so, and not a request a piece. The chunks of a file keep the order of its pieces; a file is
    /// read back only after the flush.
    pub fn gather(&mut self, file: SpillFile, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        self.bytes += bytes.len() as u64;
        let at = match self.gathered.iter().position(|(held, _)| *held == file) {
            Some(at) => at,
            None => {
                self.gathered.push((file, Vec::new()));
                self.gathered.len() - 1
            }
        };
        let held = &mut self.gathered[at].1;
        held.extend_from_slice(bytes);
        while held.len() >= GATHER_BYTES {
            let rest = held.split_off(GATHER_BYTES);
            self.chunks.push_back((file, std::mem::replace(held, rest)));
        }
    }

    /// Queues what was gathered for each file and does not fill a chunk, so that every byte gathered is written.
    pub fn flush(&mut self) {
        for (file, rest) in self.gathered.drain(..) {
            if !rest.is_empty() {
                self.chunks.push_back((file, rest));
            }
        }
    }

    /// The bytes gathered that wait for their chunk to fill, which the operator holds in memory.
    pub fn gathered_bytes(&self) -> usize {
        self.gathered.iter().map(|(_, held)| held.len()).sum()
    }

    /// Whether chunks wait to be written, or a write waits for its result.
    pub fn is_busy(&self) -> bool {
        self.waiting || !self.chunks.is_empty()
    }

    /// The bytes queued so far.
    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    /// The chunks written to `file`.
    pub fn chunks_of(&self, file: SpillFile) -> u32 {
        self.written.iter().find(|(written, _)| *written == file).map_or(0, |(_, count)| *count)
    }

    /// Takes the result of the last write, if one was waiting, and gives the next request, if a chunk waits.
    pub fn advance(&mut self, result: Option<IoResult>) -> Result<Option<IoRequest>> {
        if self.waiting {
            match result {
                Some(IoResult::Written { file, .. }) => {
                    self.waiting = false;
                    match self.written.iter_mut().find(|(written, _)| *written == file) {
                        Some((_, count)) => *count += 1,
                        None => self.written.push((file, 1)),
                    }
                }
                Some(other) => return Err(io_failure(other)),
                None => return Err(SqlError::Internal("a spill write gave no result".into())),
            }
        }
        Ok(self.chunks.pop_front().map(|(file, chunk)| {
            self.waiting = true;
            IoRequest::SpillWrite { file, chunk }
        }))
    }
}

/// The error a failed disk operation ends the statement with.
pub fn io_failure(result: IoResult) -> SqlError {
    match result {
        IoResult::Failed { code, message } if code == error::OUT_OF_DISK_SPACE => {
            error::out_of_disk_space(message)
        }
        IoResult::Failed { message, .. } => error::internal(message),
        other => SqlError::Internal(format!("a disk operation gave {other:?}")),
    }
}

/// Reads a file of the temporary store back as batches, one chunk per request, and at most
/// [`SpillReader::set_max_rows`] rows per batch: the rows of a chunk not given yet come out at the next calls, before
/// the next chunk is read, so a step decodes no more rows than its budget pays for.
#[derive(Debug)]
pub struct SpillReader {
    file: SpillFile,
    chunks: u32,
    next: u32,
    waiting: bool,
    carry: Vec<u8>,
    /// The bytes of `carry` already given as rows.
    consumed: usize,
    max_rows: usize,
    deleted: bool,
    /// Whether the file stays in the store once read ([`SpillReader::keeping`]).
    keep: bool,
    /// The reader of the units of columns, with the schema read, once the first unit came. It is kept apart so
    /// that a reader is no larger than it was: the states of a sort and of an aggregation hold one.
    stream: Option<Box<StreamReader>>,
    /// The rows of a unit over those asked for, which come out at the next calls.
    held: Option<RecordBatch>,
}

/// What a reader needs or gives.
#[derive(Debug)]
pub enum ReadStep {
    /// The driver must execute this request.
    Io(IoRequest),
    /// The rows of the chunk just read, if it completed any.
    Batch(Option<RecordBatch>),
    /// The file was read and removed, or read and kept by a [`SpillReader::keeping`].
    Done,
}

impl SpillReader {
    /// A reader of the `chunks` chunks of `file`.
    pub fn new(file: SpillFile, chunks: u32) -> Self {
        Self {
            file,
            chunks,
            next: 0,
            waiting: false,
            carry: Vec::new(),
            consumed: 0,
            max_rows: usize::MAX,
            deleted: false,
            keep: false,
            stream: None,
            held: None,
        }
    }

    /// A reader of the `chunks` chunks of `file` that leaves the file in the store once read, for another pass.
    pub fn keeping(file: SpillFile, chunks: u32) -> Self {
        Self { keep: true, ..Self::new(file, chunks) }
    }

    /// Whether a request is out and the next call must take its result.
    pub fn is_waiting(&self) -> bool {
        self.waiting
    }

    /// The most rows the next batches give, at least one.
    pub fn set_max_rows(&mut self, rows: usize) {
        self.max_rows = rows.max(1);
    }

    /// Takes the result of the last request and gives what comes next.
    pub fn advance(&mut self, codec: &SpillCodec, result: Option<IoResult>) -> Result<ReadStep> {
        if self.waiting {
            self.waiting = false;
            match result {
                Some(IoResult::Bytes(bytes)) => {
                    self.next += 1;
                    // Only the bytes of a row cut by the end of the last chunk are left: moving them is cheap.
                    self.carry.drain(..self.consumed);
                    self.consumed = 0;
                    self.carry.extend_from_slice(&bytes);
                    return Ok(ReadStep::Batch(self.decode(codec)?));
                }
                Some(IoResult::Deleted) => {
                    self.deleted = true;
                    return Ok(ReadStep::Done);
                }
                Some(other) => return Err(io_failure(other)),
                None => return Err(SqlError::Internal("a spill read gave no result".into())),
            }
        }
        if self.deleted {
            return Ok(ReadStep::Done);
        }
        // The rows of the last chunk not given yet come before the next chunk.
        if let Some(batch) = self.decode(codec)? {
            return Ok(ReadStep::Batch(Some(batch)));
        }
        if self.next < self.chunks {
            self.waiting = true;
            return Ok(ReadStep::Io(IoRequest::SpillRead { file: self.file, chunk: self.next }));
        }
        if self.consumed < self.carry.len() {
            return Err(error::internal("a spill file ends in the middle of a row"));
        }
        if self.keep {
            // The file is read again later; its last reader removes it.
            self.deleted = true;
            return Ok(ReadStep::Done);
        }
        self.waiting = true;
        Ok(ReadStep::Io(IoRequest::SpillDelete { file: self.file }))
    }

    /// The next rows of `carry`, at most `max_rows`, if a whole unit of them is there.
    fn decode(&mut self, codec: &SpillCodec) -> Result<Option<RecordBatch>> {
        match codec.layout {
            Layout::Columns { .. } => self.decode_units(codec),
            Layout::Rows(_) => self.decode_rows(codec),
        }
    }

    /// The rows of the whole units of `carry`, until they are `max_rows`: what a unit holds over them is kept for
    /// the next calls.
    fn decode_units(&mut self, codec: &SpillCodec) -> Result<Option<RecordBatch>> {
        if let Some(held) = self.held.take() {
            return Ok(Some(self.within(held)));
        }
        let mut batches = Vec::new();
        let mut rows = 0;
        while rows < self.max_rows {
            let rest = &self.carry[self.consumed..];
            let Some((len, tail)) = unit_head(rest) else { break };
            let Some(unit) = tail.get(..len) else { break };
            let batch = codec.decode_unit(&mut self.stream, unit)?;
            self.consumed += 4 + len;
            rows += batch.num_rows();
            if batch.num_rows() > 0 {
                batches.push(batch);
            }
        }
        let batch = match batches.len() {
            0 => return Ok(None),
            1 => batches.remove(0),
            _ => concat_batches(codec.schema(), &batches)?,
        };
        Ok(Some(self.within(batch)))
    }

    /// The first `max_rows` rows of `batch`; the rest is held for the next calls.
    fn within(&mut self, batch: RecordBatch) -> RecordBatch {
        if batch.num_rows() <= self.max_rows {
            return batch;
        }
        self.held = Some(batch.slice(self.max_rows, batch.num_rows() - self.max_rows));
        batch.slice(0, self.max_rows)
    }

    /// The next rows of `carry` in the row format, at most `max_rows`, if a whole one is there.
    fn decode_rows(&mut self, codec: &SpillCodec) -> Result<Option<RecordBatch>> {
        let mut rows = Vec::new();
        let mut at = self.consumed;
        while self.carry.len() - at >= 4 && rows.len() < self.max_rows {
            let len = u32::from_le_bytes([
                self.carry[at],
                self.carry[at + 1],
                self.carry[at + 2],
                self.carry[at + 3],
            ]) as usize;
            if self.carry.len() - at - 4 < len {
                break;
            }
            rows.push(at + 4..at + 4 + len);
            at += 4 + len;
        }
        if rows.is_empty() {
            return Ok(None);
        }
        let slices: Vec<&[u8]> = rows.iter().map(|range| &self.carry[range.clone()]).collect();
        let batch = codec.decode_rows(&slices)?;
        self.consumed = at;
        Ok(Some(batch))
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use std::rc::Rc;

    use teseladb_columns::array::{Int64Array, StringArray};
    use teseladb_columns::datatypes::{DataType, Field, Schema};

    use super::*;
    use crate::driver::MemorySpillStore;

    fn batch(rows: i64, text: &str) -> RecordBatch {
        let schema = Rc::new(Schema::new(vec![
            Field::new("n", DataType::Int64, true),
            Field::new("s", DataType::Utf8, true),
        ]));
        RecordBatch::try_new(
            schema,
            vec![
                Rc::new(Int64Array::from_iter((0..rows).map(|n| (n % 5 != 0).then_some(n)))),
                Rc::new(StringArray::from_iter_values((0..rows).map(|n| format!("{text}{n}")))),
            ],
        )
        .expect("a batch")
    }

    fn round_trip(original: &RecordBatch) -> (Vec<RecordBatch>, MemorySpillStore) {
        round_trip_by(original, usize::MAX)
    }

    fn round_trip_by(
        original: &RecordBatch,
        max_rows: usize,
    ) -> (Vec<RecordBatch>, MemorySpillStore) {
        let codec = SpillCodec::try_new(original.schema()).expect("a codec");
        let mut bytes = Vec::new();
        codec.encode_into(original, &mut bytes).expect("encodes");
        let mut writer = SpillWriter::default();
        writer.queue(SpillFile(3), bytes);
        let mut store = MemorySpillStore::default();
        let mut result = None;
        while let Some(request) = writer.advance(result.take()).expect("writes") {
            result = Some(store.execute(request));
        }
        let mut reader = SpillReader::new(SpillFile(3), writer.chunks_of(SpillFile(3)));
        reader.set_max_rows(max_rows);
        let mut out = Vec::new();
        let mut result = None;
        loop {
            match reader.advance(&codec, result.take()).expect("reads") {
                ReadStep::Io(request) => result = Some(store.execute(request)),
                ReadStep::Batch(batch) => out.extend(batch),
                ReadStep::Done => break,
            }
        }
        (out, store)
    }

    #[test]
    fn batches_come_back_from_the_store_as_they_went() {
        let original = batch(10_000, "row ");
        let (out, store) = round_trip(&original);
        let schema = original.schema();
        let back = teseladb_columns::compute::concat_batches(&schema, &out).expect("concat");
        assert_eq!(back, original);
        assert_eq!(store.open_files(), 0, "the file is removed once read");
    }

    /// Every row `reader` gives, reading through `store`.
    fn read_all(
        reader: &mut SpillReader,
        codec: &SpillCodec,
        store: &mut MemorySpillStore,
    ) -> Vec<RecordBatch> {
        let mut out = Vec::new();
        let mut result = None;
        loop {
            match reader.advance(codec, result.take()).expect("reads") {
                ReadStep::Io(request) => result = Some(store.execute(request)),
                ReadStep::Batch(batch) => out.extend(batch),
                ReadStep::Done => return out,
            }
        }
    }

    #[test]
    fn a_keeping_reader_leaves_the_file_for_another_pass_and_the_last_reader_removes_it() {
        let original = batch(5_000, "row ");
        let codec = SpillCodec::try_new(original.schema()).expect("a codec");
        let mut bytes = Vec::new();
        codec.encode_into(&original, &mut bytes).expect("encodes");
        let mut writer = SpillWriter::default();
        writer.queue(SpillFile(9), bytes);
        let mut store = MemorySpillStore::default();
        let mut result = None;
        while let Some(request) = writer.advance(result.take()).expect("writes") {
            result = Some(store.execute(request));
        }
        let chunks = writer.chunks_of(SpillFile(9));
        let schema = original.schema();
        for _ in 0..2 {
            let out = read_all(&mut SpillReader::keeping(SpillFile(9), chunks), &codec, &mut store);
            let back = teseladb_columns::compute::concat_batches(&schema, &out).expect("concat");
            assert_eq!(back, original);
            assert_eq!(store.open_files(), 1, "a keeping reader leaves the file");
        }
        let out = read_all(&mut SpillReader::new(SpillFile(9), chunks), &codec, &mut store);
        assert_eq!(out.iter().map(RecordBatch::num_rows).sum::<usize>(), 5_000);
        assert_eq!(store.open_files(), 0);
    }

    /// The row format gives a dictionary back as its values: the codec gives the batch its schema's types back, so a
    /// column cast to a dictionary in a fragment reaches the coordinator as one (sqllogictest aggregate.slt:7369,
    /// nullif.slt and dictionary.slt against a node).
    #[test]
    fn a_dictionary_column_comes_back_as_a_dictionary() {
        use teseladb_columns::array::{Array, DictionaryArray, ListArray};
        use teseladb_columns::datatypes::Int32Type;
        let words: DictionaryArray<Int32Type> =
            vec![Some("foo"), None, Some("bar"), Some("foo")].into_iter().collect();
        let lists =
            teseladb_columns::compute::cast(
                &ListArray::from_iter_primitive::<teseladb_columns::datatypes::Int32Type, _, _>(
                    vec![Some(vec![Some(1), Some(2)]), None, Some(vec![]), Some(vec![Some(3)])],
                ),
                &DataType::List(Rc::new(Field::new_list_field(
                    DataType::Dictionary(Box::new(DataType::Int32), Box::new(DataType::Int32)),
                    true,
                ))),
            )
            .expect("a list of dictionaries");
        let schema = Rc::new(Schema::new(vec![
            Field::new("d", words.data_type().clone(), true),
            Field::new("l", lists.data_type().clone(), true),
        ]));
        let original = RecordBatch::try_new(schema, vec![Rc::new(words), lists]).expect("a batch");
        let (out, store) = round_trip(&original);
        let back = teseladb_columns::compute::concat_batches(&original.schema(), &out)
            .expect("batches of the schema");
        assert_eq!(back, original);
        assert_eq!(store.open_files(), 0);
    }

    #[test]
    fn a_batch_without_columns_comes_back_with_its_rows() {
        let options = RecordBatchOptions::new().with_row_count(Some(1_234));
        let original =
            RecordBatch::try_new_with_options(Rc::new(Schema::empty()), Vec::new(), &options)
                .expect("a batch");
        let (out, store) = round_trip_by(&original, 100);
        assert_eq!(out.iter().map(RecordBatch::num_rows).sum::<usize>(), 1_234);
        assert!(out.iter().all(|batch| batch.num_columns() == 0 && batch.num_rows() <= 100));
        assert_eq!(store.open_files(), 0);
    }

    #[test]
    fn a_chunk_is_read_back_in_batches_of_at_most_the_rows_asked_for() {
        let original = batch(100_000, "row ");
        let (out, store) = round_trip_by(&original, 7);
        assert!(out.iter().all(|batch| batch.num_rows() <= 7));
        let back =
            teseladb_columns::compute::concat_batches(&original.schema(), &out).expect("concat");
        assert_eq!(back, original);
        assert_eq!(store.open_files(), 0);
    }

    #[test]
    fn no_chunk_is_larger_than_a_mebibyte_even_with_rows_larger_than_one() {
        let long = "y".repeat(3 << 20);
        let original = batch(3, &long);
        let (out, store) = round_trip(&original);
        assert!(store.largest_chunk <= SPILL_CHUNK_BYTES, "{}", store.largest_chunk);
        let back =
            teseladb_columns::compute::concat_batches(&original.schema(), &out).expect("concat");
        assert_eq!(back, original);
    }

    #[test]
    fn a_full_disk_ends_with_out_of_disk_space() {
        let mut writer = SpillWriter::default();
        writer.queue(SpillFile(0), vec![1; 100]);
        let mut store = MemorySpillStore::default();
        store.disk_bytes = Some(10);
        let request = writer.advance(None).expect("a request").expect("a write");
        let error = writer.advance(Some(store.execute(request))).expect_err("the disk is full");
        assert_eq!(error::code_of(&error), Some(error::OUT_OF_DISK_SPACE));
    }

    fn encoded(original: &RecordBatch) -> (SpillCodec, Vec<u8>) {
        let codec = SpillCodec::try_new(original.schema()).expect("a codec");
        let mut bytes = Vec::new();
        codec.encode_into(original, &mut bytes).expect("encodes");
        (codec, bytes)
    }

    #[test]
    fn an_empty_batch_writes_no_bytes_and_nothing_is_queued() {
        let (codec, bytes) = encoded(&batch(0, "x"));
        assert!(bytes.is_empty());
        assert_eq!(codec.schema().fields().len(), 2);
        let mut writer = SpillWriter::default();
        writer.queue(SpillFile(1), bytes);
        assert!(!writer.is_busy());
        assert_eq!(writer.bytes(), 0);
        assert_eq!(writer.advance(None).expect("nothing to do"), None);
        assert_eq!(writer.chunks_of(SpillFile(1)), 0);
    }

    #[test]
    fn a_writer_is_busy_while_a_chunk_waits_or_its_write_is_out() {
        let mut writer = SpillWriter::default();
        writer.queue(SpillFile(2), vec![7; 10]);
        assert!(writer.is_busy());
        assert_eq!(writer.bytes(), 10);
        let request = writer.advance(None).expect("a request").expect("a write");
        assert!(writer.is_busy(), "its write is out");
        assert!(matches!(request, IoRequest::SpillWrite { file: SpillFile(2), .. }));
        let written = IoResult::Written { file: SpillFile(2), chunk: 0 };
        assert_eq!(writer.advance(Some(written)).expect("written"), None);
        assert!(!writer.is_busy());
        assert_eq!(writer.chunks_of(SpillFile(2)), 1);
        assert_eq!(writer.chunks_of(SpillFile(9)), 0, "a file never written has no chunk");
    }

    /// A hash join that spills writes a few rows of each batch to each of its partitions' files. Queued a piece at a
    /// time, a join of ten million rows with five million made 620,000 requests of 1.3 KB and waited for each (025
    /// campaign, profiled pass j1-one-core); gathered, the pieces of a file go out in whole chunks.
    #[test]
    fn small_pieces_gathered_for_a_file_are_written_in_whole_chunks_in_their_order() {
        const PIECE: usize = 1_300;
        const PIECES: usize = 1_000;
        let files = [SpillFile(1), SpillFile(2), SpillFile(3)];
        let piece = |file: SpillFile, n: usize| vec![(file.0 as u8) ^ (n % 251) as u8; PIECE];
        let mut writer = SpillWriter::default();
        let mut store = MemorySpillStore::default();
        let mut requests = 0;
        let mut drain = |writer: &mut SpillWriter, store: &mut MemorySpillStore| {
            let mut result = None;
            while let Some(request) = writer.advance(result.take()).expect("writes") {
                requests += 1;
                result = Some(store.execute(request));
            }
        };
        for n in 0..PIECES {
            for file in files {
                writer.gather(file, &piece(file, n));
            }
            drain(&mut writer, &mut store);
        }
        assert_eq!(writer.bytes(), (files.len() * PIECES * PIECE) as u64);
        // What does not fill a chunk waits, without a request, for more bytes or for the flush.
        assert!(!writer.is_busy());
        assert!(
            writer.gathered_bytes() > 0 && writer.gathered_bytes() < files.len() * GATHER_BYTES
        );
        writer.flush();
        assert_eq!(writer.gathered_bytes(), 0);
        drain(&mut writer, &mut store);
        let whole = PIECES * PIECE / GATHER_BYTES;
        assert_eq!(requests, files.len() * (whole + 1), "whole chunks and the rest of each file");
        for file in files {
            assert_eq!(writer.chunks_of(file) as usize, whole + 1);
            let mut back = Vec::new();
            for chunk in 0..writer.chunks_of(file) {
                match store.execute(IoRequest::SpillRead { file, chunk }) {
                    IoResult::Bytes(bytes) => back.extend_from_slice(&bytes),
                    other => panic!("{other:?}"),
                }
            }
            let written: Vec<u8> = (0..PIECES).flat_map(|n| piece(file, n)).collect();
            assert!(back == written, "the bytes of {file:?} in the order they were gathered");
        }
        assert!(store.largest_chunk <= GATHER_BYTES);
    }

    #[test]
    fn the_chunks_of_each_file_are_counted_apart() {
        let mut writer = SpillWriter::default();
        writer.queue(SpillFile(1), vec![1; SPILL_CHUNK_BYTES + 1]);
        writer.queue(SpillFile(2), vec![2; 3]);
        assert_eq!(writer.bytes(), (SPILL_CHUNK_BYTES + 4) as u64);
        let mut store = MemorySpillStore::default();
        let mut result = None;
        while let Some(request) = writer.advance(result.take()).expect("writes") {
            result = Some(store.execute(request));
        }
        assert_eq!((writer.chunks_of(SpillFile(1)), writer.chunks_of(SpillFile(2))), (2, 1));
    }

    #[test]
    fn a_write_out_without_its_result_or_with_another_is_an_internal_error() {
        let mut writer = SpillWriter::default();
        writer.queue(SpillFile(0), vec![1; 4]);
        writer.advance(None).expect("a request");
        assert!(matches!(writer.advance(None), Err(SqlError::Internal(_))));
        let mut writer = SpillWriter::default();
        writer.queue(SpillFile(0), vec![1; 4]);
        writer.advance(None).expect("a request");
        let failed = IoResult::Failed { code: 5, message: "the device failed".into() };
        let error = writer.advance(Some(failed)).expect_err("a failed write");
        assert_eq!(error::code_of(&error), Some(error::INTERNAL_ERROR));
    }

    #[test]
    fn a_disk_answer_of_another_kind_is_an_internal_error_without_a_code() {
        let error = io_failure(IoResult::Deleted);
        assert!(matches!(error, SqlError::Internal(_)), "{error}");
        assert_eq!(error::code_of(&error), None);
        let full =
            io_failure(IoResult::Failed { code: error::OUT_OF_DISK_SPACE, message: "x".into() });
        assert_eq!(error::code_of(&full), Some(error::OUT_OF_DISK_SPACE));
    }

    #[test]
    fn a_read_out_without_its_result_or_with_a_failure_ends_the_statement() {
        let (codec, _) = encoded(&batch(1, "x"));
        let mut reader = SpillReader::new(SpillFile(4), 1);
        assert!(!reader.is_waiting());
        assert!(matches!(
            reader.advance(&codec, None),
            Ok(ReadStep::Io(IoRequest::SpillRead { .. }))
        ));
        assert!(reader.is_waiting());
        assert!(matches!(reader.advance(&codec, None), Err(SqlError::Internal(_))));
        let mut reader = SpillReader::new(SpillFile(4), 1);
        reader.advance(&codec, None).expect("a read");
        let full = IoResult::Failed { code: error::OUT_OF_DISK_SPACE, message: "full".into() };
        let error = reader.advance(&codec, Some(full)).expect_err("failed");
        assert_eq!(error::code_of(&error), Some(error::OUT_OF_DISK_SPACE));
    }

    #[test]
    fn a_file_that_ends_in_the_middle_of_a_row_is_an_internal_error() {
        // Two units of a row each: the second is cut.
        let (codec, mut bytes) = encoded(&batch(1, "row"));
        codec.encode_into(&batch(1, "row"), &mut bytes).expect("encodes");
        let cut = bytes[..bytes.len() - 1].to_vec();
        let mut reader = SpillReader::new(SpillFile(5), 1);
        assert!(matches!(reader.advance(&codec, None), Ok(ReadStep::Io(_))));
        let first = reader.advance(&codec, Some(IoResult::Bytes(cut))).expect("the whole row");
        assert!(matches!(first, ReadStep::Batch(Some(ref b)) if b.num_rows() == 1));
        let error = reader.advance(&codec, None).expect_err("the last row is cut");
        assert_eq!(error::code_of(&error), Some(error::INTERNAL_ERROR));
    }

    #[test]
    fn a_reader_of_no_chunks_removes_its_file_and_stays_done() {
        let (codec, _) = encoded(&batch(1, "x"));
        let mut reader = SpillReader::new(SpillFile(6), 0);
        let step = reader.advance(&codec, None).expect("a delete");
        assert!(matches!(step, ReadStep::Io(IoRequest::SpillDelete { file: SpillFile(6) })));
        assert!(matches!(reader.advance(&codec, Some(IoResult::Deleted)), Ok(ReadStep::Done)));
        assert!(matches!(reader.advance(&codec, None), Ok(ReadStep::Done)), "still done");
    }

    #[test]
    fn a_reader_asked_for_no_rows_still_gives_one_at_a_time() {
        let (out, _) = round_trip_by(&batch(5, "x"), 0);
        assert_eq!(out.len(), 5);
        assert!(out.iter().all(|b| b.num_rows() == 1));
    }

    #[test]
    fn rows_from_another_node_are_checked_whole() {
        let (codec, bytes) = encoded(&batch(3, "row"));
        codec.check_rows(&bytes).expect("whole rows");
        codec.check_rows(&[]).expect("no rows");
        let short_head = &bytes[..2];
        assert_eq!(
            error::code_of(&codec.check_rows(short_head).expect_err("a cut length")),
            Some(1)
        );
        let short_row = &bytes[..bytes.len() - 1];
        assert!(codec.check_rows(short_row).is_err(), "a length past the bytes");
        // A unit that is not one fails as it is read, which checks every length and every array: bytes that are
        // no message, and a message cut short under a length that says it is whole.
        let read = |unit: &[u8]| {
            let mut bytes = (unit.len() as u32).to_le_bytes().to_vec();
            bytes.extend_from_slice(unit);
            codec.check_rows(&bytes).expect("a whole unit");
            let mut reader = SpillReader::new(SpillFile(0), 1);
            let _ = reader.advance(&codec, None).expect("a request");
            reader.advance(&codec, Some(IoResult::Bytes(bytes)))
        };
        assert!(read(&[0xff, 0xff, 0xff]).is_err(), "bytes that are no message");
        assert!(read(&bytes[4..bytes.len() / 2]).is_err(), "a message cut short");
        assert!(matches!(read(&bytes[4..]), Ok(ReadStep::Batch(Some(b))) if b.num_rows() == 3));
    }

    /// The reason of the units of columns: a batch goes as the buffers of its arrays, and a row of two numbers
    /// takes its sixteen bytes. In the row format, each row after its length, it took twenty-two, and 14 ns to
    /// encode, check and decode where its buffers are copied in under one (example `exchange_floor`).
    #[test]
    fn a_batch_goes_as_the_buffers_of_its_columns() {
        let rows = 8_192;
        let schema = Rc::new(Schema::new(vec![
            Field::new("a", DataType::Int64, false),
            Field::new("b", DataType::Int64, false),
        ]));
        let numbers = || Rc::new(Int64Array::from_iter_values(0..rows as i64));
        let original = RecordBatch::try_new(schema, vec![numbers(), numbers()]).expect("a batch");
        let (codec, bytes) = encoded(&original);
        assert!(bytes.len() < rows * 16 + 1_024, "{} bytes for {rows} rows", bytes.len());
        codec.check_rows(&bytes).expect("whole units");
        let (out, _) = round_trip(&original);
        assert_eq!(out, vec![original]);
    }

    /// A batch of more bytes than a unit holds goes as several units, none much over what was asked, and they come
    /// back as its rows in their order: the frames of an exchange carry whole units.
    #[test]
    fn a_batch_larger_than_a_unit_goes_as_several() {
        let original = batch(10_000, "row ");
        let mut codec = SpillCodec::try_new(original.schema()).expect("a codec");
        codec.set_unit_bytes(4_096);
        let mut bytes = Vec::new();
        codec.encode_into(&original, &mut bytes).expect("encodes");
        let mut units = 0;
        let mut rest = bytes.as_slice();
        while let Some((len, tail)) = unit_head(rest) {
            assert!(len < 3 * 4_096, "a unit of {len} bytes");
            rest = &tail[len..];
            units += 1;
        }
        assert!(units > 10, "{units} units");
        let mut reader = SpillReader::new(SpillFile(0), 1);
        let _ = reader.advance(&codec, None).expect("a request");
        let step = reader.advance(&codec, Some(IoResult::Bytes(bytes))).expect("the rows");
        let ReadStep::Batch(Some(back)) = step else { panic!("the rows of the chunk") };
        assert_eq!(back, original);
    }
}
