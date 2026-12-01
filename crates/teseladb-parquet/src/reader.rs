//! The reader of a file as a state machine that asks for byte ranges (025 FR-062, FR-067): it does no I/O.
//!
//! The caller asks for the metadata and then for the columns of a row group; each step either is ready or
//! names the ranges of the file it needs, which the caller reads (from the object store, with the archive's
//! decryption) and pushes. Only the footer, the page index and the column chunks asked for are read; every
//! page's CRC is checked and a page that declares more than
//! [`MAX_PAGE_BYTES`](crate::format::file::MAX_PAGE_BYTES) is refused before it is read.

use std::collections::BTreeMap;
use std::ops::Range;
use std::rc::Rc;

use crate::bytes::Bytes;
use crate::format::DecodeResult;
use crate::format::bloom_filter::{BITSET_MAX_LENGTH, Sbbf};
use crate::format::column::reader::get_typed_column_reader;
use crate::format::data_type::AsBytes;
use crate::format::data_type::DataType;
use crate::format::errors::{ParquetError, Result};
use crate::format::file::metadata::{PageIndexPolicy, ParquetMetaData, ParquetMetaDataPushDecoder};
use crate::format::file::properties::ReaderProperties;
use crate::format::file::reader::ChunkReader;
use crate::format::file::reader::RowGroupReader;
use crate::format::file::serialized_reader::SerializedRowGroupReader;
use crate::format::util::push_buffers::PushBuffers;

/// An error of the reader, with its text.
macro_rules! general_err {
    ($($text:tt)*) => {
        ParquetError::General(format!($($text)*))
    };
}

/// What a step of the reader gives: the value, or the ranges of the file it needs first.
#[derive(Debug)]
pub enum Step<T> {
    /// The ranges to read and push with [`Reader::push`] before the step is tried again.
    Need(Vec<Range<u64>>),
    /// The step's value.
    Ready(T),
}

/// The reader of one file of `len` bytes.
#[derive(Debug)]
pub struct Reader {
    /// The length of the file.
    len: u64,
    /// The decoder of the footer and the page index, until the metadata is decoded.
    decoder: Option<ParquetMetaDataPushDecoder>,
    /// The metadata, once decoded.
    metadata: Option<Rc<ParquetMetaData>>,
    /// The bytes of the column chunks and Bloom filters pushed so far.
    chunks: PushBuffers,
    /// The Bloom filters read, by row group and column; `None` for a chunk without one.
    filters: BTreeMap<(usize, usize), Option<Rc<Sbbf>>>,
}

impl Reader {
    /// The reader of a file of `len` bytes. It reads the page index too when the file has one.
    pub fn new(len: u64) -> Self {
        let decoder = ParquetMetaDataPushDecoder::try_new(len)
            .map(|d| d.with_page_index_policy(PageIndexPolicy::Optional))
            .ok();
        Self {
            len,
            decoder,
            metadata: None,
            chunks: PushBuffers::new(len),
            filters: BTreeMap::new(),
        }
    }

    /// The metadata of the file: its schema, row groups, statistics and page index.
    ///
    /// # Errors
    ///
    /// When the footer is not one of the format, or is damaged.
    pub fn metadata(&mut self) -> Result<Step<Rc<ParquetMetaData>>> {
        if let Some(metadata) = &self.metadata {
            return Ok(Step::Ready(Rc::clone(metadata)));
        }
        let decoder = self
            .decoder
            .as_mut()
            .ok_or_else(|| general_err!("a file shorter than the format's footer"))?;
        match decoder.try_decode()? {
            DecodeResult::NeedsData(ranges) => Ok(Step::Need(within(ranges, self.len)?)),
            DecodeResult::Data(metadata) => {
                let metadata = Rc::new(metadata);
                self.metadata = Some(Rc::clone(&metadata));
                self.decoder = None;
                Ok(Step::Ready(metadata))
            }
            DecodeResult::Finished => Err(general_err!("the footer was already decoded")),
        }
    }

    /// Pushes the bytes of `ranges`, as a step asked for them.
    ///
    /// # Errors
    ///
    /// When a buffer's length is not its range's.
    pub fn push(&mut self, ranges: Vec<Range<u64>>, data: Vec<Bytes>) -> Result<()> {
        // The decoder is dropped when the metadata is decoded: while it is there, the footer is what is pushed.
        match &mut self.decoder {
            Some(decoder) => decoder.push_ranges(ranges, data),
            _ => self.chunks.push_ranges(ranges, data),
        }
    }

    /// The columns `columns` of row group `row_group`, once their chunks are pushed.
    ///
    /// # Errors
    ///
    /// When the metadata is not decoded yet, or the row group or a column is not in the file.
    pub fn columns(&mut self, row_group: usize, columns: &[usize]) -> Result<Step<Columns>> {
        let metadata = self
            .metadata
            .clone()
            .ok_or_else(|| general_err!("the columns of a file are read after its metadata"))?;
        if row_group >= metadata.num_row_groups() {
            return Err(general_err!(
                "row group {row_group} of a file of {}",
                metadata.num_row_groups()
            ));
        }
        let group = metadata.row_group(row_group);
        let mut missing = Vec::new();
        for &column in columns {
            if column >= group.num_columns() {
                return Err(general_err!(
                    "column {column} of a row group of {}",
                    group.num_columns()
                ));
            }
            let (start, length) = group.column(column).byte_range();
            let range = start..start.saturating_add(length);
            if !self.chunks.has_range(&range) {
                missing.push(range);
            }
        }
        if !missing.is_empty() {
            return Ok(Step::Need(within(missing, self.len)?));
        }
        Ok(Step::Ready(Columns {
            metadata,
            row_group,
            columns: columns.to_vec(),
            chunks: Rc::new(self.chunks.clone()),
        }))
    }

    /// Drops the column chunks pushed so far: the next row group asks for its own.
    pub fn release_chunks(&mut self) {
        self.chunks = PushBuffers::new(self.len);
    }

    /// Whether `value` may be in column `column` of row group `row_group`, by the chunk's Bloom filter
    /// (025 FR-067). The first call for a chunk asks for the byte range of its filter and nothing else; the
    /// filter is kept, so the next values of that chunk ask for nothing. `false` means the value is not in the
    /// row group; `true` that it may be (a chunk without a filter, or one written without the filter's length,
    /// may hold any value).
    ///
    /// # Errors
    ///
    /// When the metadata is not decoded yet, the row group or the column is not in the file, or the filter's
    /// bytes are damaged or declare more than the format's largest filter.
    pub fn may_contain<T: AsBytes + ?Sized>(
        &mut self,
        row_group: usize,
        column: usize,
        value: &T,
    ) -> Result<Step<bool>> {
        Ok(match self.bloom_filter(row_group, column)? {
            Step::Need(ranges) => Step::Need(ranges),
            Step::Ready(None) => Step::Ready(true),
            Step::Ready(Some(filter)) => Step::Ready(filter.check(value)),
        })
    }

    /// The Bloom filter of column `column` of row group `row_group`, once its bytes are pushed; `None` for a
    /// chunk without one. See [`Self::may_contain`].
    ///
    /// # Errors
    ///
    /// As [`Self::may_contain`].
    pub fn bloom_filter(
        &mut self,
        row_group: usize,
        column: usize,
    ) -> Result<Step<Option<Rc<Sbbf>>>> {
        if let Some(filter) = self.filters.get(&(row_group, column)) {
            return Ok(Step::Ready(filter.clone()));
        }
        let metadata = self.metadata.clone().ok_or_else(|| {
            general_err!("the Bloom filters of a file are read after its metadata")
        })?;
        let chunk = metadata
            .row_groups()
            .get(row_group)
            .ok_or_else(|| {
                general_err!("row group {row_group} of a file of {}", metadata.num_row_groups())
            })?
            .columns()
            .get(column)
            .ok_or_else(|| general_err!("column {column} not in row group {row_group}"))?;
        let (Some(offset), Some(length)) =
            (chunk.bloom_filter_offset(), chunk.bloom_filter_length())
        else {
            // A filter written without its length (older writers) would need a step for its header first;
            // the node reads only what it writes, so it is taken as no filter.
            self.filters.insert((row_group, column), None);
            return Ok(Step::Ready(None));
        };
        let start =
            u64::try_from(offset).map_err(|_| general_err!("Bloom filter offset {offset}"))?;
        let length =
            usize::try_from(length).map_err(|_| general_err!("Bloom filter length {length}"))?;
        if length > MAX_FILTER_BYTES {
            return Err(general_err!(
                "a Bloom filter of {length} bytes, over the format's {MAX_FILTER_BYTES}"
            ));
        }
        let range = start..start.saturating_add(length as u64);
        if range.end > self.len {
            return Err(general_err!(
                "a Bloom filter at {range:?} past the end of a file of {}",
                self.len
            ));
        }
        if !self.chunks.has_range(&range) {
            return Ok(Step::Need(vec![range]));
        }
        let bytes = self.chunks.get_bytes(start, length)?;
        let filter = Some(Rc::new(Sbbf::from_bytes(&bytes)?));
        self.filters.insert((row_group, column), filter.clone());
        Ok(Step::Ready(filter))
    }
}

/// `ranges`, when every one ends inside a file of `len` bytes. The footer and the page index carry
/// no checksum: a damaged one can name a page index or a column chunk past the file's end, which is
/// an error of the file (the read's 347), not a range for the store to fail or retry.
fn within(ranges: Vec<Range<u64>>, len: u64) -> Result<Vec<Range<u64>>> {
    match ranges.iter().find(|r| r.start > r.end || r.end > len) {
        Some(r) => Err(general_err!("a range {r:?} outside a file of {len} bytes")),
        None => Ok(ranges),
    }
}

/// The largest Bloom filter read: its header (at most 20 bytes) and the format's largest bitset.
const MAX_FILTER_BYTES: usize = BITSET_MAX_LENGTH + 64;

/// The columns of a row group whose chunks are in memory.
#[derive(Debug)]
pub struct Columns {
    metadata: Rc<ParquetMetaData>,
    row_group: usize,
    columns: Vec<usize>,
    chunks: Rc<PushBuffers>,
}

impl Columns {
    /// The number of rows of the row group.
    pub fn num_rows(&self) -> usize {
        usize::try_from(self.metadata.row_group(self.row_group).num_rows()).unwrap_or(0)
    }

    /// Appends the values of column `column` to `values`, and its definition levels to `levels` when given
    /// (one per row: the value is there when the level is the column's highest); returns the values read.
    ///
    /// # Errors
    ///
    /// When the column was not asked for, its type is not `T`, or a page is damaged, too large or of a codec
    /// the node does not read.
    pub fn read<T: DataType>(
        &self,
        column: usize,
        values: &mut Vec<T::T>,
        levels: Option<&mut Vec<i16>>,
    ) -> Result<usize> {
        if !self.columns.contains(&column) {
            return Err(general_err!("column {column} was not asked for"));
        }
        let group = self.metadata.row_group(self.row_group);
        let descriptor = group.column(column).column_descr();
        if descriptor.physical_type() != T::get_physical_type() {
            return Err(ParquetError::General(format!(
                "column {column} holds {}, not {}",
                descriptor.physical_type(),
                T::get_physical_type()
            )));
        }
        let reader = SerializedRowGroupReader::new(
            Rc::clone(&self.chunks),
            group,
            self.metadata.page_index_for_row_group(self.row_group),
            Rc::new(ReaderProperties::builder().build()),
        )?;
        let mut column_reader = get_typed_column_reader::<T>(reader.get_column_reader(column)?);
        let before = values.len();
        column_reader.read_records(self.num_rows(), levels, None, values)?;
        Ok(values.len() - before)
    }
}
