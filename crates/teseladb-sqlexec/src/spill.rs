//! The spill of an operator to the node's temporary store (025 FR-035), as requests to its driver.
//!
//! A batch is written in the row format of `teseladb-columns`, each row as its length and its bytes, and the stream
//! of rows is cut into chunks of at most [`SPILL_CHUNK_BYTES`], whatever the rows: a row larger than a chunk spans
//! several. The operator asks its driver to append each chunk with [`IoRequest::SpillWrite`] and reads them back one
//! by one with [`IoRequest::SpillRead`]; no step writes or reads more than one chunk.

use std::collections::VecDeque;

use teseladb_columns::array::ArrayRef;
use teseladb_columns::compute::cast;
use teseladb_columns::datatypes::SchemaRef;
use teseladb_columns::record_batch::{RecordBatch, RecordBatchOptions};
use teseladb_columns::row::{RowConverter, SortField};
use teseladb_sqlplan::common::{Result, SqlError};

use crate::error;
use crate::operator::{IoRequest, IoResult, SPILL_CHUNK_BYTES, SpillFile};

/// Turns batches of one schema into chunks of the temporary store and back.
#[derive(Debug)]
pub struct SpillCodec {
    schema: SchemaRef,
    converter: RowConverter,
}

impl SpillCodec {
    /// A codec of batches with `schema`.
    pub fn try_new(schema: SchemaRef) -> Result<Self> {
        let fields =
            schema.fields().iter().map(|field| SortField::new(field.data_type().clone())).collect();
        Ok(Self { schema, converter: RowConverter::new(fields)? })
    }

    /// The schema of the batches.
    pub fn schema(&self) -> &SchemaRef {
        &self.schema
    }

    /// Appends the rows of `batch` to `out`, each as its length in four bytes and its bytes.
    pub fn encode_into(&self, batch: &RecordBatch, out: &mut Vec<u8>) -> Result<()> {
        if batch.num_rows() == 0 {
            return Ok(());
        }
        if batch.num_columns() == 0 {
            // A batch without columns (`count(*)` reads none) still has its rows: each is a row of no bytes. The row
            // format counts the rows of the first column, so it would give none.
            for _ in 0..batch.num_rows() {
                out.extend_from_slice(&0_u32.to_le_bytes());
            }
            return Ok(());
        }
        let rows = self.converter.convert_columns(batch.columns())?;
        for row in rows.iter() {
            let data = row.data();
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(data);
        }
        Ok(())
    }

    /// Checks that `bytes`, rows from another node as [`SpillCodec::encode_into`] writes them, are whole rows, each one
    /// well formed for the codec's fields ([`RowConverter::check_row`]): the row decoders take their bytes as well
    /// formed, and a malformed row would stop the node instead of failing the statement. The node's own spill files
    /// are not checked: their rows are the codec's.
    ///
    /// # Errors
    ///
    /// A length past the bytes, or a row that is not one.
    pub fn check_rows(&self, bytes: &[u8]) -> Result<()> {
        let mut rest = bytes;
        while !rest.is_empty() {
            let malformed = || error::internal("the rows of an exchange frame are not whole rows");
            let (head, tail) = rest.split_at_checked(4).ok_or_else(malformed)?;
            let len = u32::from_le_bytes([head[0], head[1], head[2], head[3]]) as usize;
            let (row, tail) = tail.split_at_checked(len).ok_or_else(malformed)?;
            self.converter.check_row(row).map_err(error::internal)?;
            rest = tail;
        }
        Ok(())
    }

    /// The batch of `rows`, each the bytes of one row.
    fn decode_rows(&self, rows: &[&[u8]]) -> Result<RecordBatch> {
        let parser = self.converter.parser();
        let decoded: Vec<ArrayRef> =
            self.converter.convert_rows(rows.iter().map(|bytes| parser.parse(bytes)))?;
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

    /// The next rows of `carry`, at most `max_rows`, if a whole one is there.
    fn decode(&mut self, codec: &SpillCodec) -> Result<Option<RecordBatch>> {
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
        let (codec, bytes) = encoded(&batch(2, "row"));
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
        let mut garbage = 3_u32.to_le_bytes().to_vec();
        garbage.extend_from_slice(&[0xff, 0xff, 0xff]);
        assert!(codec.check_rows(&garbage).is_err(), "a row that is not one");
    }
}
