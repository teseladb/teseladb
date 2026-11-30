// Licensed to the Apache Software Foundation (ASF) under one
// or more contributor license agreements.  See the NOTICE file
// distributed with this work for additional information
// regarding copyright ownership.  The ASF licenses this file
// to you under the Apache License, Version 2.0 (the
// "License"); you may not use this file except in compliance
// with the License.  You may obtain a copy of the License at
//
//   http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing,
// software distributed under the License is distributed on an
// "AS IS" BASIS, WITHOUT WARRANTIES OR CONDITIONS OF ANY
// KIND, either express or implied.  See the License for the
// specific language governing permissions and limitations
// under the License.

use crate::bytes::Bytes;
#[cfg(feature = "arrow")]
use crate::format::arrow::ProjectionMask;
use crate::format::errors::{ParquetError, Result};
use crate::format::file::FOOTER_SIZE;
#[cfg(feature = "arrow")]
use crate::format::file::metadata::dictionary::decode_dictionary_page;
use crate::format::file::metadata::page_index::{PageIndex, PageIndexProvider};
use crate::format::file::metadata::parser::decode_metadata;
use crate::format::file::metadata::thrift::parquet_schema_from_bytes;
use crate::format::file::metadata::{
    FooterTail, ParquetMetaData, ParquetMetaDataOptions, ParquetMetaDataPushDecoder,
};
use crate::format::file::reader::ChunkReader;
use crate::format::schema::types::SchemaDescriptor;
use std::collections::BTreeSet;
use std::iter::FusedIterator;
use std::rc::Rc;
use std::slice::Iter;
use std::{io::Read, ops::Range};
#[cfg(feature = "arrow")]
use teseladb_columns::array::ArrayRef;

use crate::format::DecodeResult;

/// Reads [`ParquetMetaData`] from a byte stream, with either synchronous or
/// asynchronous I/O.
///
/// There are two flavors of APIs:
/// * Synchronous: [`Self::try_parse()`], [`Self::try_parse_sized()`], [`Self::parse_and_finish()`], etc.
/// * Asynchronous (requires `async` and `arrow` features): [`Self::try_load()`], etc
///
///  See the [`ParquetMetaDataPushDecoder`] for an API that does not require I/O.
///
/// # Format Notes
///
/// Parquet metadata is not necessarily contiguous in a Parquet file: a portion is stored
/// in the footer (the last bytes of the file), but other portions (such as the
/// PageIndex) can be stored elsewhere.
/// See [`crate::format::file::metadata::ParquetMetaDataWriter#output-format`] for more details of
/// Parquet metadata.
///
/// This reader handles reading the footer as well as the non contiguous parts
/// of the metadata (`PageIndex` and `ColumnIndex`). It does not handle reading Bloom Filters.
///
/// # Example
/// ```no_run
/// # use teseladb_parquet::format::file::metadata::{PageIndexPolicy, ParquetMetaDataReader};
/// # fn open_parquet_file(path: &str) -> teseladb_parquet::bytes::Bytes { unimplemented!(); }
/// // read parquet metadata including page indexes from a file
/// let file = open_parquet_file("some_path.parquet");
/// let mut reader = ParquetMetaDataReader::new()
///     .with_page_index_policy(PageIndexPolicy::Required);
/// reader.try_parse(&file).unwrap();
/// let metadata = reader.finish().unwrap();
/// assert!(metadata.page_index().is_some());
/// ```
#[derive(Default, Debug)]
pub struct ParquetMetaDataReader {
    metadata: Option<ParquetMetaData>,
    column_index: PageIndexPolicy,
    offset_index: PageIndexPolicy,
    column_index_mask: ColumnChunkMask,
    offset_index_mask: ColumnChunkMask,
    prefetch_hint: Option<usize>,
    metadata_options: Option<Rc<ParquetMetaDataOptions>>,
    // Size of the serialized thrift metadata plus the 8 byte footer. Only set if
    // `self.parse_metadata` is called.
    metadata_size: Option<usize>,
}

/// Describes the policy for reading page indexes
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PageIndexPolicy {
    /// Do not read the page index.
    #[default]
    Skip,
    /// Read the page index if it exists, otherwise do not error.
    Optional,
    /// Require offset indexes for every selected column chunk when any selected
    /// page index ranges exist.
    ///
    /// For compatibility, a file with no page index ranges is accepted. This is only
    /// enforced for the offset index; this is the same as [`Self::Optional`] for the
    /// column index.
    Required,
}

impl From<bool> for PageIndexPolicy {
    fn from(value: bool) -> Self {
        match value {
            true => Self::Required,
            false => Self::Skip,
        }
    }
}

/// A cheaply cloneable struct to specify column chunks for which metadata is required.
///
/// Column chunks are identified by row group index and leaf column index (the index of the
/// column in [`SchemaDescriptor::columns`], not the index of a root or Arrow field). This struct
/// allows for specifying vertical slices of column chunk data (via [`Self::columns`]),
/// horizontal slices (via [`Self::row_groups`]), or the intersection of the two
/// (via [`Self::row_groups_and_columns`]).
///
/// Because Parquet collection cannot contain more than [`i32::MAX`] values, user provided indices
/// outside that range will be discarded.
///
/// At present this is only used to select elements of the [Page Index] for decoding.
///
/// # Examples
///
/// To select columns 0 and 1 from all row groups:
/// ```rust
/// # use teseladb_parquet::format::file::metadata::ColumnChunkMask;
/// let mask = ColumnChunkMask::columns([0, 1]);
/// ```
///
/// To select all columns from row group 2:
/// ```rust
/// # use teseladb_parquet::format::file::metadata::ColumnChunkMask;
/// let mask = ColumnChunkMask::row_groups([2]);
/// ```
///
/// To select columns 1 and 3 from row group 0:
/// ```rust
/// # use teseladb_parquet::format::file::metadata::ColumnChunkMask;
/// let mask = ColumnChunkMask::row_groups_and_columns([0], [1, 3]);
/// ```
///
/// [Page Index]: https://parquet.apache.org/docs/file-format/pageindex/
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct ColumnChunkMask {
    // `row_groups` and `columns` are optional `u32` slices, with elements
    // sorted in ascending order (to permit binary searching for member indices).
    // `None` means all indices are included, while an empty slice means none are.
    // Indices are stored as `u32` because Parquet/Thrift collections cannot contain
    // more than i32::MAX entries.
    row_groups: Option<Rc<[u32]>>,
    columns: Option<Rc<[u32]>>,
}

impl ColumnChunkMask {
    /// Select all row groups and columns.
    pub fn all() -> Self {
        Self::default()
    }

    /// Select no row groups or columns.
    pub fn none() -> Self {
        Self { row_groups: Some(Rc::from([])), columns: Some(Rc::from([])) }
    }

    /// Select only the listed columns.
    ///
    /// Passing an empty iterator selects no columns.
    pub fn columns(columns: impl IntoIterator<Item = usize>) -> Self {
        Self { row_groups: None, columns: Self::iter_to_set(columns) }
    }

    /// Select only the listed row groups.
    ///
    /// Passing an empty iterator selects no row groups.
    pub fn row_groups(row_groups: impl IntoIterator<Item = usize>) -> Self {
        Self { row_groups: Self::iter_to_set(row_groups), columns: None }
    }

    /// Select only the listed row groups and columns.
    ///
    /// An empty iterator for either dimension selects no column chunks.
    pub fn row_groups_and_columns(
        row_groups: impl IntoIterator<Item = usize>,
        columns: impl IntoIterator<Item = usize>,
    ) -> Self {
        Self { row_groups: Self::iter_to_set(row_groups), columns: Self::iter_to_set(columns) }
    }

    /// Returns whether row group `idx` is selected and within the bounds `[0, num_row_groups)`.
    pub fn includes_row_group(&self, idx: usize, num_row_groups: usize) -> bool {
        idx < num_row_groups && Self::includes_index(self.row_groups.as_ref(), idx)
    }

    /// Returns whether column `idx` is selected and within the bounds `[0, num_columns)`.
    pub fn includes_column(&self, idx: usize, num_columns: usize) -> bool {
        idx < num_columns && Self::includes_index(self.columns.as_ref(), idx)
    }

    fn includes_index(keep: Option<&Rc<[u32]>>, idx: usize) -> bool {
        // return false for out-of-bounds index
        let Ok(idx) = i32::try_from(idx) else {
            return false;
        };
        let idx = idx as u32;
        keep.is_none_or(|keep| keep.binary_search(&idx).is_ok())
    }

    /// Returns `true` when this mask selects every column chunk.
    pub fn is_all(&self) -> bool {
        self.row_groups.is_none() && self.columns.is_none()
    }

    /// Returns `true` when either configured axis is empty (and thus would select no column chunks).
    ///
    /// This does not consider the dimensions of a particular Parquet file, so may return `false`
    /// when [`Self::column_indices`] or [`Self::row_group_indices`] returns an empty iterator due
    /// to all elements exceeding the provided upper bound.
    pub fn is_none(&self) -> bool {
        self.row_groups.as_ref().is_some_and(|i| i.is_empty())
            || self.columns.as_ref().is_some_and(|i| i.is_empty())
    }

    /// Creates a mask selecting the leaf columns in an Arrow projection.
    #[cfg(feature = "arrow")]
    pub fn from_projection(projection: &ProjectionMask, schema: &SchemaDescriptor) -> Self {
        Self::columns((0..schema.num_columns()).filter(|&i| projection.leaf_included(i)))
    }

    /// Returns an iterator over the row group indices selected by this mask. If the mask is `all`
    /// then all indices in the range `[0, num_row_groups)` are returned.
    pub fn row_group_indices(&self, num_row_groups: usize) -> impl Iterator<Item = usize> + '_ {
        Self::axis_indices(self.row_groups.as_deref(), num_row_groups)
    }

    /// Returns an iterator over the column indices selected by this mask. If the mask is `all`
    /// then all indices in the range `[0, num_columns)` are returned.
    pub fn column_indices(&self, num_columns: usize) -> impl Iterator<Item = usize> + '_ {
        Self::axis_indices(self.columns.as_deref(), num_columns)
    }

    fn axis_indices(axis: Option<&[u32]>, len: usize) -> AxisIndices<'_> {
        match axis {
            None => AxisIndices::All(0..len),
            Some(indices) => {
                let end = indices.partition_point(|&i| (i as usize) < len);
                AxisIndices::Selected(indices[..end].iter())
            }
        }
    }

    // Used during initialization, this helper takes an iterator over `usize` elements,
    // discards out-of-range values and then sorts.
    fn iter_to_set(indices: impl IntoIterator<Item = usize>) -> Option<Rc<[u32]>> {
        Some(
            indices
                .into_iter()
                .filter_map(|i| i32::try_from(i).ok()) // remove out-of-bounds values
                .map(|i| i as u32) // store as u32. safe because 0 <= i <= i32::MAX
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>()
                .into(),
        )
    }
}

// helper for ColumnChunkMask selected index traversal
enum AxisIndices<'a> {
    All(Range<usize>),
    Selected(Iter<'a, u32>),
}

impl Iterator for AxisIndices<'_> {
    type Item = usize;

    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Self::All(indices) => indices.next(),
            Self::Selected(indices) => indices.next().map(|&i| i as usize),
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        match self {
            Self::All(indices) => indices.size_hint(),
            Self::Selected(indices) => indices.size_hint(),
        }
    }
}

impl ExactSizeIterator for AxisIndices<'_> {}
impl FusedIterator for AxisIndices<'_> {}

impl ParquetMetaDataReader {
    /// Create a new [`ParquetMetaDataReader`]
    pub fn new() -> Self {
        Default::default()
    }

    /// Create a new [`ParquetMetaDataReader`] populated with a [`ParquetMetaData`] struct
    /// obtained via other means.
    pub fn new_with_metadata(metadata: ParquetMetaData) -> Self {
        Self { metadata: Some(metadata), ..Default::default() }
    }

    /// Sets the [`PageIndexPolicy`] for the column and offset indexes
    pub fn with_page_index_policy(self, policy: PageIndexPolicy) -> Self {
        self.with_column_index_policy(policy).with_offset_index_policy(policy)
    }

    /// Sets the [`PageIndexPolicy`] for the column index
    pub fn with_column_index_policy(mut self, policy: PageIndexPolicy) -> Self {
        self.column_index = policy;
        self
    }

    /// Sets the [`PageIndexPolicy`] for the offset index
    pub fn with_offset_index_policy(mut self, policy: PageIndexPolicy) -> Self {
        self.offset_index = policy;
        self
    }

    /// Selects the row groups and leaf columns for which both page index structures are read.
    ///
    /// The mask applies only to index structures whose policy is not [`PageIndexPolicy::Skip`].
    /// This reader fetches one byte range covering the selected indexes, so a sparse mask
    /// primarily reduces decoding and memory rather than necessarily reducing I/O.
    pub fn with_page_index_mask(self, mask: ColumnChunkMask) -> Self {
        self.with_column_index_mask(mask.clone()).with_offset_index_mask(mask)
    }

    /// Selects the row groups and leaf columns for which column indexes are read.
    ///
    /// The mask applies only when the column index policy is not [`PageIndexPolicy::Skip`].
    /// [`PageIndexPolicy::Required`] validates only selected column chunks.
    pub fn with_column_index_mask(mut self, mask: ColumnChunkMask) -> Self {
        self.column_index_mask = mask;
        self
    }

    /// Selects the row groups and leaf columns for which offset indexes are read.
    ///
    /// The mask applies only when the offset index policy is not [`PageIndexPolicy::Skip`].
    /// [`PageIndexPolicy::Required`] validates only selected column chunks.
    pub fn with_offset_index_mask(mut self, mask: ColumnChunkMask) -> Self {
        self.offset_index_mask = mask;
        self
    }

    /// Sets the [`ParquetMetaDataOptions`] to use when decoding
    pub fn with_metadata_options(mut self, options: Option<ParquetMetaDataOptions>) -> Self {
        self.metadata_options = options.map(Rc::new);
        self
    }

    /// Provide a hint as to the number of bytes needed to fully parse the [`ParquetMetaData`].
    /// Only used for the asynchronous [`Self::try_load()`] method.
    ///
    /// By default, the reader will first fetch the last 8 bytes of the input file to obtain the
    /// size of the footer metadata. A second fetch will be performed to obtain the needed bytes.
    /// After parsing the footer metadata, a third fetch will be performed to obtain the bytes
    /// needed to decode the page index structures, if they have been requested. To avoid
    /// unnecessary fetches, `prefetch` can be set to an estimate of the number of bytes needed
    /// to fully decode the [`ParquetMetaData`], which can reduce the number of fetch requests and
    /// reduce latency. Setting `prefetch` too small will not trigger an error, but will result
    /// in extra fetches being performed.
    pub fn with_prefetch_hint(mut self, prefetch: Option<usize>) -> Self {
        self.prefetch_hint = prefetch;
        self
    }

    /// Indicates whether this reader has a [`ParquetMetaData`] internally.
    pub fn has_metadata(&self) -> bool {
        self.metadata.is_some()
    }

    /// Return the parsed [`ParquetMetaData`] struct, leaving `None` in its place.
    pub fn finish(&mut self) -> Result<ParquetMetaData> {
        self.metadata.take().ok_or_else(|| general_err!("could not parse parquet metadata"))
    }

    /// Given a [`ChunkReader`], parse and return the [`ParquetMetaData`] in a single pass.
    ///
    /// If `reader` is [`Bytes`] based, then the buffer must contain sufficient bytes to complete
    /// the request, and must include the Parquet footer. If page indexes are desired, the buffer
    /// must contain the entire file, or [`Self::try_parse_sized()`] should be used.
    ///
    /// This call will consume `self`.
    ///
    /// # Example
    /// ```no_run
    /// # use teseladb_parquet::format::file::metadata::{PageIndexPolicy, ParquetMetaDataReader};
    /// # fn open_parquet_file(path: &str) -> teseladb_parquet::bytes::Bytes { unimplemented!(); }
    /// // read parquet metadata including page indexes
    /// let file = open_parquet_file("some_path.parquet");
    /// let metadata = ParquetMetaDataReader::new()
    ///     .with_page_index_policy(PageIndexPolicy::Required)
    ///     .parse_and_finish(&file).unwrap();
    /// ```
    pub fn parse_and_finish<R: ChunkReader>(mut self, reader: &R) -> Result<ParquetMetaData> {
        self.try_parse(reader)?;
        self.finish()
    }

    /// Attempts to parse the footer metadata (and optionally page indexes) given a [`ChunkReader`].
    ///
    /// If `reader` is [`Bytes`] based, then the buffer must contain sufficient bytes to complete
    /// the request, and must include the Parquet footer. If page indexes are desired, the buffer
    /// must contain the entire file, or [`Self::try_parse_sized()`] should be used.
    pub fn try_parse<R: ChunkReader>(&mut self, reader: &R) -> Result<()> {
        self.try_parse_sized(reader, reader.len())
    }

    /// Same as [`Self::try_parse()`], but provide the original file size in the case that `reader`
    /// is a [`Bytes`] struct that does not contain the entire file. This information is necessary
    /// when the page indexes are desired. `reader` must have access to the Parquet footer.
    ///
    /// Using this function also allows for retrying with a larger buffer.
    ///
    /// # Errors
    ///
    /// This function will return [`ParquetError::NeedMoreData`] in the event `reader` does not
    /// provide enough data to fully parse the metadata (see example below). The returned error
    /// will be populated with a `usize` field indicating the number of bytes required from the
    /// tail of the file to completely parse the requested metadata.
    ///
    /// Other errors returned include [`ParquetError::General`] and [`ParquetError::EOF`].
    ///
    /// # Example
    /// ```no_run
    /// # use teseladb_parquet::format::file::metadata::{PageIndexPolicy, ParquetMetaDataReader};
    /// # use teseladb_parquet::format::errors::ParquetError;
    /// # use teseladb_parquet::format::file::reader::Length;
    /// # fn get_bytes(file: &teseladb_parquet::bytes::Bytes, range: std::ops::Range<u64>) -> teseladb_parquet::bytes::Bytes { unimplemented!(); }
    /// # fn open_parquet_file(path: &str) -> teseladb_parquet::bytes::Bytes { unimplemented!(); }
    /// let file = open_parquet_file("some_path.parquet");
    /// let len = file.len() as u64;
    /// // Speculatively read 1 kilobyte from the end of the file
    /// let bytes = get_bytes(&file, len - 1024..len);
    /// let mut reader = ParquetMetaDataReader::new().with_page_index_policy(PageIndexPolicy::Required);
    /// match reader.try_parse_sized(&bytes, len) {
    ///     Ok(_) => (),
    ///     Err(ParquetError::NeedMoreData(needed)) => {
    ///         // Read the needed number of bytes from the end of the file
    ///         let bytes = get_bytes(&file, len - needed as u64..len);
    ///         reader.try_parse_sized(&bytes, len).unwrap();
    ///     }
    ///     _ => panic!("unexpected error")
    /// }
    /// let metadata = reader.finish().unwrap();
    /// ```
    ///
    /// Note that it is possible for the file metadata to be completely read, but there are
    /// insufficient bytes available to read the page indexes. [`Self::has_metadata()`] can be used
    /// to test for this. In the event the file metadata is present, re-parsing of the file
    /// metadata can be skipped by using [`Self::read_page_indexes_sized()`], as shown below.
    /// ```no_run
    /// # use teseladb_parquet::format::file::metadata::{PageIndexPolicy, ParquetMetaDataReader};
    /// # use teseladb_parquet::format::errors::ParquetError;
    /// # use teseladb_parquet::format::file::reader::Length;
    /// # fn get_bytes(file: &teseladb_parquet::bytes::Bytes, range: std::ops::Range<u64>) -> teseladb_parquet::bytes::Bytes { unimplemented!(); }
    /// # fn open_parquet_file(path: &str) -> teseladb_parquet::bytes::Bytes { unimplemented!(); }
    /// let file = open_parquet_file("some_path.parquet");
    /// let len = file.len() as u64;
    /// // Speculatively read 1 kilobyte from the end of the file
    /// let mut bytes = get_bytes(&file, len - 1024..len);
    /// let mut reader = ParquetMetaDataReader::new().with_page_index_policy(PageIndexPolicy::Required);
    /// // Loop until `bytes` is large enough
    /// loop {
    ///     match reader.try_parse_sized(&bytes, len) {
    ///         Ok(_) => break,
    ///         Err(ParquetError::NeedMoreData(needed)) => {
    ///             // Read the needed number of bytes from the end of the file
    ///             bytes = get_bytes(&file, len - needed as u64..len);
    ///             // If file metadata was read only read page indexes, otherwise continue loop
    ///             if reader.has_metadata() {
    ///                 reader.read_page_indexes_sized(&bytes, len).unwrap();
    ///                 break;
    ///             }
    ///         }
    ///         _ => panic!("unexpected error")
    ///     }
    /// }
    /// let metadata = reader.finish().unwrap();
    /// ```
    pub fn try_parse_sized<R: ChunkReader>(&mut self, reader: &R, file_size: u64) -> Result<()> {
        self.metadata = match self.parse_metadata(reader) {
            Ok(metadata) => Some(metadata),
            Err(ParquetError::NeedMoreData(needed)) => {
                // If reader is the same length as `file_size` then presumably there is no more to
                // read, so return an EOF error.
                return if file_size == reader.len() || needed as u64 > file_size {
                    Err(eof_err!(
                        "Parquet file too small. Size is {} but need {}",
                        file_size,
                        needed
                    ))
                } else {
                    // Ask for a larger buffer
                    Err(ParquetError::NeedMoreData(needed))
                };
            }
            Err(e) => return Err(e),
        };

        // we can return if page indexes aren't requested
        if self.column_index == PageIndexPolicy::Skip && self.offset_index == PageIndexPolicy::Skip
        {
            return Ok(());
        }

        self.read_page_indexes_sized(reader, file_size)
    }

    /// Read the page index structures when a [`ParquetMetaData`] has already been obtained.
    /// See [`Self::new_with_metadata()`] and [`Self::has_metadata()`].
    ///
    /// # Behavior on multiple calls
    ///
    /// On success, this method replaces any existing page index in the metadata. Index types
    /// configured as [`PageIndexPolicy::Skip`] are cleared; other index types contain only the
    /// indexes selected by their configured masks and available according to their policies. If
    /// neither index type is populated, the page index is cleared.
    pub fn read_page_indexes<R: ChunkReader>(&mut self, reader: &R) -> Result<()> {
        self.read_page_indexes_sized(reader, reader.len())
    }

    /// Reads the page index structures described by the stored [`ParquetMetaData`], returning the
    /// metadata together with the decoded page index.
    ///
    /// Unlike [`Self::read_page_indexes`], this returns the newly decoded [`PageIndex`] separately;
    /// any page index already attached to the returned metadata is unchanged. This is useful for
    /// populating an external page index cache. The configured page index policies and masks
    /// determine which indexes are returned. The page index is `None` when no indexes were
    /// requested or found.
    ///
    /// This operation consumes `self`, but returns the stored [`ParquetMetaData`] as the first
    /// tuple element. Use [`Self::new_with_metadata`] to construct the reader.
    ///
    /// # Example
    ///
    /// Read the footer metadata first, then load selected page indexes separately when they are
    /// needed:
    ///
    /// ```no_run
    /// # use teseladb_parquet::format::errors::Result;
    /// use teseladb_parquet::format::file::metadata::page_index::PageIndexProvider;
    /// use teseladb_parquet::format::file::metadata::{
    ///     ColumnChunkMask, PageIndexPolicy, ParquetMetaDataReader,
    /// };
    /// # fn open_parquet_file() -> teseladb_parquet::bytes::Bytes { unimplemented!() }
    /// # fn example() -> Result<()> {
    /// let file = open_parquet_file();
    /// let metadata = ParquetMetaDataReader::new()
    ///     .with_page_index_policy(PageIndexPolicy::Skip)
    ///     .parse_and_finish(&file)?;
    /// assert!(metadata.page_index().is_none());
    ///
    /// let mask = ColumnChunkMask::columns([0]);
    /// let (metadata, page_index) = ParquetMetaDataReader::new_with_metadata(metadata)
    ///     .with_column_index_policy(PageIndexPolicy::Required)
    ///     .with_offset_index_policy(PageIndexPolicy::Required)
    ///     .with_column_index_mask(mask.clone())
    ///     .with_offset_index_mask(mask)
    ///     .read_page_index_and_finish(&file)?;
    ///
    /// // The metadata is returned unchanged and the selected indexes can be cached separately.
    /// assert!(metadata.page_index().is_none());
    /// let page_index = page_index.expect("page indexes are required");
    /// assert!(page_index.column_index(0, 0).is_some());
    /// assert!(page_index.offset_index(0, 0).is_some());
    /// # Ok(())
    /// # }
    /// ```
    pub fn read_page_index_and_finish<R: ChunkReader>(
        self,
        reader: &R,
    ) -> Result<(ParquetMetaData, Option<PageIndex>)> {
        self.read_page_index_sized_and_finish(reader, reader.len())
    }

    /// Reads the page index structures described by the stored [`ParquetMetaData`], returning the
    /// metadata and decoded page index, and using `file_size` as the size of the original Parquet
    /// file.
    ///
    /// This variant supports a [`Bytes`] reader containing only a suffix of the file. It returns
    /// [`ParquetError::NeedMoreData`] if that suffix does not contain the requested page indexes.
    /// See [`Self::read_page_index_and_finish`] for ownership and configuration details.
    pub fn read_page_index_sized_and_finish<R: ChunkReader>(
        mut self,
        reader: &R,
        file_size: u64,
    ) -> Result<(ParquetMetaData, Option<PageIndex>)> {
        self.read_page_index_sized_impl(reader, file_size)
    }

    fn read_page_index_sized_impl<R: ChunkReader>(
        &mut self,
        reader: &R,
        file_size: u64,
    ) -> Result<(ParquetMetaData, Option<PageIndex>)> {
        let Some(metadata) = self.metadata.take() else {
            return Err(general_err!(
                "Tried to read page indexes without ParquetMetaData metadata"
            ));
        };

        let push_decoder = ParquetMetaDataPushDecoder::try_new_with_metadata(file_size, metadata)?
            .with_offset_index_policy(self.offset_index)
            .with_column_index_policy(self.column_index)
            .with_offset_index_mask(self.offset_index_mask.clone())
            .with_column_index_mask(self.column_index_mask.clone())
            .with_metadata_options(self.metadata_options.clone());
        let mut push_decoder = self.prepare_push_decoder(push_decoder);

        let range = match needs_page_index_data(&mut push_decoder)? {
            NeedsIndexData::No(page_index) => return Ok(page_index),
            NeedsIndexData::Yes(range) => range,
        };

        let file_range = file_size.saturating_sub(reader.len())..file_size;
        if !(file_range.contains(&range.start) && file_range.contains(&range.end)) {
            return if range.end > file_size {
                Err(eof_err!(
                    "Parquet file too small. Range {range:?} is beyond file bounds {file_size}",
                ))
            } else {
                Err(ParquetError::NeedMoreData((file_size - range.start).try_into()?))
            };
        }

        if let Some(metadata_size) = self.metadata_size {
            let metadata_range = file_size.saturating_sub(metadata_size as u64)..file_size;
            if range.end > metadata_range.start {
                return Err(eof_err!(
                    "Parquet file too small. Page index range {range:?} overlaps with file metadata {metadata_range:?}",
                ));
            }
        }

        let bytes_needed = usize::try_from(range.end - range.start)?;
        let bytes = reader.get_bytes(range.start - file_range.start, bytes_needed)?;
        push_decoder.push_range(range, bytes)?;
        parse_page_index_data(&mut push_decoder)
    }

    /// Read the page index structures when a [`ParquetMetaData`] has already been obtained.
    /// This variant is used when `reader` cannot access the entire Parquet file (e.g. it is
    /// a [`Bytes`] struct containing the tail of the file).
    /// See [`Self::new_with_metadata()`] and [`Self::has_metadata()`]. Like
    /// [`Self::try_parse_sized()`] this function may return [`ParquetError::NeedMoreData`].
    ///
    /// See [`Self::read_page_indexes()`] for a description of the replacement behavior on
    /// multiple calls.
    pub fn read_page_indexes_sized<R: ChunkReader>(
        &mut self,
        reader: &R,
        file_size: u64,
    ) -> Result<()> {
        let (mut metadata, page_index) = self.read_page_index_sized_impl(reader, file_size)?;
        metadata
            .set_page_index(page_index.map(|index| Rc::new(index) as Rc<dyn PageIndexProvider>));
        self.metadata = Some(metadata);
        Ok(())
    }

    /// Given a [`MetadataFetch`], parse and return the [`ParquetMetaData`] in a single pass.
    ///
    /// This call will consume `self`.
    ///
    /// See [`Self::with_prefetch_hint`] for a discussion of how to reduce the number of fetches
    /// performed by this function.

    /// Given a [`MetadataSuffixFetch`], parse and return the [`ParquetMetaData`] in a single pass.
    ///
    /// This call will consume `self`.
    ///
    /// See [`Self::with_prefetch_hint`] for a discussion of how to reduce the number of fetches
    /// performed by this function.
    /// Attempts to (asynchronously) parse the footer metadata (and optionally page indexes)
    /// given a [`MetadataFetch`].
    ///
    /// See [`Self::with_prefetch_hint`] for a discussion of how to reduce the number of fetches
    /// performed by this function.

    /// Attempts to (asynchronously) parse the footer metadata (and optionally page indexes)
    /// given a [`MetadataSuffixFetch`].
    ///
    /// See [`Self::with_prefetch_hint`] for a discussion of how to reduce the number of fetches
    /// performed by this function.

    /// Asynchronously fetch the page index structures when a [`ParquetMetaData`] has already
    /// been obtained. See [`Self::new_with_metadata()`].
    ///
    /// See [`Self::read_page_indexes()`] for a description of the replacement behavior on
    /// multiple calls.

    /// Asynchronously loads the page index structures described by the stored [`ParquetMetaData`],
    /// returning the metadata together with the decoded page index.
    ///
    /// Unlike [`Self::load_page_index`], this returns the newly decoded [`PageIndex`] separately;
    /// any page index already attached to the returned metadata is unchanged. This is useful for
    /// populating an external page index cache. The page index is `None` when no indexes were
    /// requested or found. This operation consumes `self`, but returns the stored metadata as the
    /// first tuple element.

    /// Reads and decodes the dictionary page of a column chunk into an Arrow array.
    ///
    /// Returns `Ok(None)` if the column chunk has no dictionary page, or if
    /// its physical type is not `BYTE_ARRAY` (the only physical type
    /// currently supported).
    ///
    /// The returned array contains raw `Binary` values, even for columns
    /// annotated as strings. Callers can compare byte slices directly or
    /// convert values to UTF-8 explicitly.
    ///
    /// This can be used to inspect dictionary values when selecting or pruning
    /// row groups before reading their data pages.
    ///
    /// Note this does not verify that the *entire* column chunk is
    /// dictionary-encoded (i.e. that the dictionary contains every value in
    /// the chunk) -- callers that need that guarantee should check
    /// [`crate::format::file::metadata::ColumnChunkMetaData::page_encoding_stats_mask`].
    #[cfg(feature = "arrow")]
    pub fn read_column_dictionary<R: ChunkReader>(
        reader: &R,
        metadata: &ParquetMetaData,
        row_group_idx: usize,
        column_idx: usize,
    ) -> Result<Option<ArrayRef>> {
        let Some(range) = dictionary_page_byte_range(metadata, row_group_idx, column_idx)? else {
            return Ok(None);
        };
        let length = usize::try_from(range.end - range.start)?;
        let buffer = reader.get_bytes(range.start, length)?;
        decode_dictionary_page(buffer, metadata, row_group_idx, column_idx).map(Some)
    }

    // One-shot parse of footer.
    // Side effect: this will set `self.metadata_size`
    fn parse_metadata<R: ChunkReader>(&mut self, chunk_reader: &R) -> Result<ParquetMetaData> {
        // check file is large enough to hold footer
        let file_size = chunk_reader.len();
        if file_size < (FOOTER_SIZE as u64) {
            return Err(ParquetError::NeedMoreData(FOOTER_SIZE));
        }

        let mut footer = [0_u8; FOOTER_SIZE];
        chunk_reader.get_read(file_size - FOOTER_SIZE as u64)?.read_exact(&mut footer)?;

        let footer = FooterTail::try_new(&footer)?;
        let metadata_len = footer.metadata_length();
        let footer_metadata_len = FOOTER_SIZE + metadata_len;
        self.metadata_size = Some(footer_metadata_len);

        if footer_metadata_len as u64 > file_size {
            return Err(ParquetError::NeedMoreData(footer_metadata_len));
        }

        let start = file_size - footer_metadata_len as u64;
        let bytes = chunk_reader.get_bytes(start, metadata_len)?;
        self.decode_footer_metadata(bytes, file_size, footer)
    }

    /// Size of the serialized thrift metadata plus the 8 byte footer. Only set if
    /// `self.parse_metadata` is called.
    pub fn metadata_size(&self) -> Option<usize> {
        self.metadata_size
    }

    /// Decodes [`ParquetMetaData`] from the provided bytes.
    ///
    /// Typically, this is used to decode the metadata from the end of a parquet
    /// file. The format of `buf` is the Thrift compact binary protocol, as specified
    /// by the [Parquet Spec].
    ///
    /// It does **NOT** include the 8-byte footer.
    ///
    /// This method handles using either `decode_metadata` or
    /// `decode_metadata_with_encryption` depending on whether the encryption
    /// feature is enabled.
    ///
    /// [Parquet Spec]: https://github.com/apache/parquet-format#metadata
    pub(crate) fn decode_footer_metadata(
        &self,
        buf: Bytes,
        file_size: u64,
        footer_tail: FooterTail,
    ) -> Result<ParquetMetaData> {
        // The push decoder expects the metadata to be at the end of the file
        // (... data ...) + (metadata) + (footer)
        // so we need to provide the starting offset of the metadata
        // within the file.
        let ending_offset = file_size.checked_sub(FOOTER_SIZE as u64).ok_or_else(|| {
            general_err!("file size {file_size} is smaller than footer size {}", FOOTER_SIZE)
        })?;

        let starting_offset = ending_offset.checked_sub(buf.len() as u64).ok_or_else(|| {
            general_err!(
                "file size {file_size} is smaller than buffer size {} + footer size {}",
                buf.len(),
                FOOTER_SIZE
            )
        })?;

        let range = starting_offset..ending_offset;

        let push_decoder =
            ParquetMetaDataPushDecoder::try_new_with_footer_tail(file_size, footer_tail)?
                // NOTE: DO NOT enable page indexes here, they are handled separately
                .with_page_index_policy(PageIndexPolicy::Skip)
                .with_metadata_options(self.metadata_options.clone());

        let mut push_decoder = self.prepare_push_decoder(push_decoder);
        push_decoder.push_range(range, buf)?;
        match push_decoder.try_decode()? {
            DecodeResult::Data(metadata) => Ok(metadata),
            DecodeResult::Finished => {
                Err(general_err!("could not parse parquet metadata -- previously finished"))
            }
            DecodeResult::NeedsData(ranges) => {
                Err(general_err!("could not parse parquet metadata, needs ranges {:?}", ranges))
            }
        }
    }

    fn prepare_push_decoder(
        &self,
        push_decoder: ParquetMetaDataPushDecoder,
    ) -> ParquetMetaDataPushDecoder {
        push_decoder
    }

    /// Decodes [`ParquetMetaData`] from the provided bytes.
    ///
    /// Typically this is used to decode the metadata from the end of a parquet
    /// file. The format of `buf` is the Thrift compact binary protocol, as specified
    /// by the [Parquet Spec].
    ///
    /// [Parquet Spec]: https://github.com/apache/parquet-format#metadata
    pub fn decode_metadata(buf: &[u8]) -> Result<ParquetMetaData> {
        decode_metadata(buf, None)
    }

    /// Decodes [`ParquetMetaData`] from the provided bytes.
    ///
    /// Like [`Self::decode_metadata`] but this also accepts
    /// metadata parsing options.
    pub fn decode_metadata_with_options(
        buf: &[u8],
        options: Option<&ParquetMetaDataOptions>,
    ) -> Result<ParquetMetaData> {
        decode_metadata(buf, options)
    }

    /// Decodes the schema from the Parquet footer in `buf`. Returned as
    /// a [`SchemaDescriptor`].
    pub fn decode_schema(buf: &[u8]) -> Result<Rc<SchemaDescriptor>> {
        Ok(Rc::new(parquet_schema_from_bytes(buf)?))
    }
}

/// The bounds needed to read page indexes
// this is an internal enum, so it is ok to allow differences in enum size
enum NeedsIndexData<T> {
    /// no additional data is needed (e.g. the indexes weren't requested)
    No(T),
    /// Additional data is needed, with the range that are required
    Yes(Range<u64>),
}

/// Determines a single combined range of bytes needed to read the page indexes, or returns the
/// metadata and decoded page index if no additional data is needed.
fn needs_page_index_data(
    push_decoder: &mut ParquetMetaDataPushDecoder,
) -> Result<NeedsIndexData<(ParquetMetaData, Option<PageIndex>)>> {
    match push_decoder.try_decode_page_index()? {
        DecodeResult::NeedsData(ranges) => {
            let range = ranges
                .into_iter()
                .reduce(|a, b| a.start.min(b.start)..a.end.max(b.end))
                .ok_or_else(|| general_err!("Internal error: no ranges provided"))?;
            Ok(NeedsIndexData::Yes(range))
        }
        DecodeResult::Data(page_index) => Ok(NeedsIndexData::No(page_index)),
        DecodeResult::Finished => Err(general_err!("Internal error: decoder was finished")),
    }
}

/// Given a push decoder that has had the needed ranges pushed to it, decode and return the metadata
/// and page indexes.
fn parse_page_index_data(
    push_decoder: &mut ParquetMetaDataPushDecoder,
) -> Result<(ParquetMetaData, Option<PageIndex>)> {
    match push_decoder.try_decode_page_index()? {
        DecodeResult::NeedsData(_) => Err(general_err!(
            "Internal error: decoder still needs data after reading required range"
        )),
        DecodeResult::Data(page_index) => Ok(page_index),
        DecodeResult::Finished => Err(general_err!("Internal error: decoder was finished")),
    }
}

/// Returns the `[start, end)` byte range of a column chunk's dictionary
/// page, or `None` if the column chunk has no dictionary page or is not a
/// `BYTE_ARRAY` column (the only physical type [`decode_dictionary_page`]
/// currently supports).
#[cfg(feature = "arrow")]
fn dictionary_page_byte_range(
    metadata: &ParquetMetaData,
    row_group_idx: usize,
    column_idx: usize,
) -> Result<Option<Range<u64>>> {
    let column_metadata = metadata.row_group(row_group_idx).column(column_idx);
    let column_descriptor = column_metadata.column_descr();

    if column_descriptor.physical_type() != crate::format::basic::Type::BYTE_ARRAY {
        return Ok(None);
    }
    let Some(start) = column_metadata.dictionary_page_offset() else {
        return Ok(None);
    };
    let start: u64 = start
        .try_into()
        .map_err(|_| ParquetError::General("Dictionary page offset is invalid".to_string()))?;
    let end: u64 = column_metadata
        .data_page_offset()
        .try_into()
        .map_err(|_| ParquetError::General("Data page offset is invalid".to_string()))?;
    if end < start {
        return Err(ParquetError::General(
            "Data page offset precedes dictionary page offset".to_string(),
        ));
    }

    Ok(Some(start..end))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::file::reader::Length;
    use crate::format::util::test_common::file_util::get_test_file;
    use std::ops::Range;

    #[test]
    fn test_parse_metadata_size_smaller_than_footer() {
        let test_file = crate::format::util::test_common::file_util::tempfile().unwrap();
        let err = ParquetMetaDataReader::new().parse_metadata(&test_file).unwrap_err();
        assert!(matches!(err, ParquetError::NeedMoreData(FOOTER_SIZE)));
    }

    #[test]
    fn test_parse_metadata_corrupt_footer() {
        let data = Bytes::from(vec![1, 2, 3, 4, 5, 6, 7, 8]);
        let reader_result = ParquetMetaDataReader::new().parse_metadata(&data);
        assert_eq!(
            reader_result.unwrap_err().to_string(),
            "Parquet error: Invalid Parquet file. Corrupt footer"
        );
    }

    #[test]
    fn test_parse_metadata_invalid_start() {
        let test_file = Bytes::from(vec![255, 0, 0, 0, b'P', b'A', b'R', b'1']);
        let err = ParquetMetaDataReader::new().parse_metadata(&test_file).unwrap_err();
        assert!(matches!(err, ParquetError::NeedMoreData(263)));
    }

    #[test]
    #[ignore = "needs the shared test files of the format in tests/parquet-testing/data (not in the repository)"]
    fn test_try_parse() {
        let file = get_test_file("alltypes_tiny_pages.parquet");
        let len = file.len();

        let mut reader =
            ParquetMetaDataReader::new().with_page_index_policy(PageIndexPolicy::Required);

        let bytes_for_range = |range: Range<u64>| {
            file.get_bytes(range.start, (range.end - range.start).try_into().unwrap()).unwrap()
        };

        // read entire file
        let bytes = bytes_for_range(0..len);
        reader.try_parse(&bytes).unwrap();
        let metadata = reader.finish().unwrap();
        assert!(metadata.page_index().is_some_and(|idx| idx.is_complete()));

        // read more than enough of file
        let bytes = bytes_for_range(320000..len);
        reader.try_parse_sized(&bytes, len).unwrap();
        let metadata = reader.finish().unwrap();
        assert!(metadata.page_index().is_some_and(|idx| idx.is_complete()));

        // exactly enough
        let bytes = bytes_for_range(323583..len);
        reader.try_parse_sized(&bytes, len).unwrap();
        let metadata = reader.finish().unwrap();
        assert!(metadata.page_index().is_some_and(|idx| idx.is_complete()));

        // not enough for page index
        let bytes = bytes_for_range(323584..len);
        // should fail
        match reader.try_parse_sized(&bytes, len).unwrap_err() {
            // expected error, try again with provided bounds
            ParquetError::NeedMoreData(needed) => {
                let bytes = bytes_for_range(len - needed as u64..len);
                reader.try_parse_sized(&bytes, len).unwrap();
                let metadata = reader.finish().unwrap();
                assert!(metadata.page_index().is_some_and(|idx| idx.is_complete()));
            }
            _ => panic!("unexpected error"),
        }

        // not enough for file metadata, but keep trying until page indexes are read
        let mut reader =
            ParquetMetaDataReader::new().with_page_index_policy(PageIndexPolicy::Required);
        let mut bytes = bytes_for_range(452505..len);
        loop {
            match reader.try_parse_sized(&bytes, len) {
                Ok(()) => break,
                Err(ParquetError::NeedMoreData(needed)) => {
                    bytes = bytes_for_range(len - needed as u64..len);
                    if reader.has_metadata() {
                        reader.read_page_indexes_sized(&bytes, len).unwrap();
                        break;
                    }
                }
                _ => panic!("unexpected error"),
            }
        }
        let metadata = reader.finish().unwrap();
        assert!(metadata.page_index().is_some_and(|idx| idx.is_complete()));

        // not enough for page index but lie about file size
        let bytes = bytes_for_range(323584..len);
        let reader_result = reader.try_parse_sized(&bytes, len - 323584).unwrap_err();
        assert_eq!(
            reader_result.to_string(),
            "EOF: Parquet file too small. Range 323583..452504 is beyond file bounds 130649"
        );

        // not enough for file metadata
        let mut reader = ParquetMetaDataReader::new();
        let bytes = bytes_for_range(452505..len);
        // should fail
        match reader.try_parse_sized(&bytes, len).unwrap_err() {
            // expected error, try again with provided bounds
            ParquetError::NeedMoreData(needed) => {
                let bytes = bytes_for_range(len - needed as u64..len);
                reader.try_parse_sized(&bytes, len).unwrap();
                reader.finish().unwrap();
            }
            _ => panic!("unexpected error"),
        }

        // not enough for file metadata but use try_parse()
        let reader_result = reader.try_parse(&bytes).unwrap_err();
        assert_eq!(
            reader_result.to_string(),
            "EOF: Parquet file too small. Size is 1728 but need 1729"
        );

        // read head of file rather than tail
        let bytes = bytes_for_range(0..1000);
        let reader_result = reader.try_parse_sized(&bytes, len).unwrap_err();
        assert_eq!(
            reader_result.to_string(),
            "Parquet error: Invalid Parquet file. Corrupt footer"
        );

        // lie about file size
        let bytes = bytes_for_range(452510..len);
        let reader_result = reader.try_parse_sized(&bytes, len - 452505).unwrap_err();
        assert_eq!(
            reader_result.to_string(),
            "EOF: Parquet file too small. Size is 1728 but need 1729"
        );
    }

    #[test]
    #[ignore = "needs the shared test files of the format in tests/parquet-testing/data (not in the repository)"]
    fn test_read_page_index_and_finish() {
        use crate::format::file::metadata::page_index::PageIndexProvider;

        let file = get_test_file("alltypes_tiny_pages.parquet");
        let metadata = ParquetMetaDataReader::new()
            .with_page_index_policy(PageIndexPolicy::Required)
            .parse_and_finish(&file)
            .unwrap();
        let original_page_index = Rc::clone(metadata.page_index().unwrap());

        let reader = ParquetMetaDataReader::new_with_metadata(metadata);
        let (metadata, page_index) = reader.read_page_index_and_finish(&file).unwrap();
        assert!(page_index.is_none());
        assert!(Rc::ptr_eq(metadata.page_index().unwrap(), &original_page_index));

        let reader = ParquetMetaDataReader::new_with_metadata(metadata)
            .with_page_index_policy(PageIndexPolicy::Required)
            .with_column_index_mask(ColumnChunkMask::columns([0]))
            .with_offset_index_mask(ColumnChunkMask::columns([0]));
        let (metadata, page_index) = reader.read_page_index_and_finish(&file).unwrap();
        let page_index = page_index.unwrap();
        assert!(Rc::ptr_eq(metadata.page_index().unwrap(), &original_page_index));

        assert!(page_index.column_index(0, 0).is_some());
        assert!(page_index.offset_index(0, 0).is_some());
        assert!(page_index.column_index(0, 1).is_none());
        assert!(page_index.offset_index(0, 1).is_none());
    }

    #[test]
    fn test_chunk_mask() {
        let mask = ColumnChunkMask::row_groups_and_columns([0], [1]);
        assert!(mask.includes_row_group(0, 1));
        assert!(!mask.includes_row_group(1, 1));
        assert!(!mask.includes_column(0, 2));
        assert!(mask.includes_column(1, 2));

        let mask = ColumnChunkMask::columns([]);
        assert!(!mask.includes_column(0, 3));
        assert_eq!(mask.column_indices(3).count(), 0);

        let all = ColumnChunkMask::all();
        assert!(all.is_all());
        assert!(all.includes_column(2, 3));
        assert!(!all.includes_column(3, 3));

        assert_eq!(all.row_group_indices(3).collect::<Vec<_>>(), [0, 1, 2]);
        assert_eq!(all.column_indices(2).collect::<Vec<_>>(), [0, 1]);

        let none = ColumnChunkMask::none();
        assert_eq!(none.row_group_indices(3).count(), 0);
        assert_eq!(none.column_indices(3).count(), 0);

        let sparse = ColumnChunkMask::row_groups_and_columns([0, 2, 4], [1, 3, 5]);
        assert_eq!(sparse.row_group_indices(3).collect::<Vec<_>>(), [0, 2]);
        assert_eq!(sparse.column_indices(4).collect::<Vec<_>>(), [1, 3]);
    }
}
