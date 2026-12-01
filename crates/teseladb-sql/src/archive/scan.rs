//! The rows of the archived files a read takes (025 FR-064, FR-067), as an operator that asks its driver for byte
//! ranges of the files ([`IoRequest::ArchiveRead`]).
//!
//! For each file of the read ([`FileRead`]): the footer and the page index; the row groups whose statistics may meet
//! the scan's filter and whose keys meet the read's span; of those, the ones whose Bloom filter of `_id` or of the
//! rule's field may hold a value the filter asks for by equality; inside them, the pages whose index may meet the
//! filter; and of all that only the column chunks of the asked columns, `_key`, and `_doc` when an asked column is
//! not in the file (a column the table gained after the file was written comes from its documents). The rows are
//! then cut to the read's keys. Pruning never drops a row the filter could keep: the plan applies the filter again.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::ops::Range;
use std::rc::Rc;

use teseladb_bson::{Document, Value};
use teseladb_columns::array::{Array, ArrayRef, BinaryArray, BooleanArray, RecordBatch};
use teseladb_columns::compute::filter_record_batch;
use teseladb_columns::datatypes::{Schema, SchemaRef};
use teseladb_parquet::bytes::Bytes;
use teseladb_parquet::format::DecodeResult;
use teseladb_parquet::format::arrow::ProjectionMask;
use teseladb_parquet::format::arrow::arrow_reader::statistics::StatisticsConverter;
use teseladb_parquet::format::arrow::arrow_reader::{
    ArrowReaderMetadata, ArrowReaderOptions, RowSelection, RowSelector,
};
use teseladb_parquet::format::arrow::push_decoder::{
    ParquetPushDecoder, ParquetPushDecoderBuilder,
};
use teseladb_parquet::format::basic::Type as PhysicalType;
use teseladb_parquet::format::bloom_filter::Sbbf;
use teseladb_parquet::format::file::metadata::{
    PageIndexPolicy, ParquetMetaData, ParquetMetaDataPushDecoder,
};
use teseladb_sqlexec::budget::Budget;
use teseladb_sqlexec::error;
use teseladb_sqlexec::operator::{Inputs, IoRequest, IoResult, Operator, StatementEnv, Step};
use teseladb_sqlplan::common::utils::memory::RecordBatchMemoryTracker;

use super::FileRead;
use super::bounds::{GroupAnswer, group_answer};
use super::file::{KEY_COLUMN, value_at};
use super::prune::{Bounds, prune};
use super::union::{LocalProbe, SortedKeys};
use crate::schema::DOC_COLUMN;
use crate::source::BatchDecoder;

/// What the pruning of a scan of the archive left out and read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ArchiveScanStats {
    /// Files opened.
    pub files: usize,
    /// Row groups read.
    pub row_groups_read: usize,
    /// Row groups left out by their statistics or their keys.
    pub row_groups_pruned: usize,
    /// Row groups left out by a Bloom filter.
    pub row_groups_bloom: usize,
    /// Pages left out by the page index, summed over the columns of the filter.
    pub pages_pruned: usize,
    /// Row groups answered from their statistics instead of read ([`ArchiveStatistics`]).
    pub row_groups_answered: usize,
    /// Bytes asked for.
    pub bytes_read: u64,
}

/// What a scan of a fragment that gives only `count(*)`, or only `min` and `max` of columns, takes from the
/// statistics of the row groups it would read whole (025 T240), and what it found: those row groups are answered
/// ([`group_answer`]) and not read, the others are read as before. In place of an answered row group's rows the scan
/// gives rows that stand for them under the fragment's aggregate: with no column (a count), a batch of as many rows
/// as the row group has and no column; with columns, a batch of two rows, the least and the greatest value of each
/// column. A row group is answered only when every column of the scan's output is one of [`Self::columns`]. The
/// coordinator's final half merges what the fragment's partial aggregate made of them, so the result is the scan's.
#[derive(Debug, Clone, Default)]
pub struct ArchiveStatistics {
    /// The columns whose least and greatest value an answered row group gives, by name; none for a count.
    pub columns: Vec<String>,
    /// The keys, in order, the local part of the read holds inside the keys of the files (documents written over
    /// released ones, deletions): a row group whose keys may include one is read.
    pub rewritten: Vec<Vec<u8>>,
    /// The row groups answered so far, filled by the scan; the caller keeps a clone of it.
    pub answered: Rc<RefCell<Vec<GroupAnswer>>>,
}

/// Where the scan is.
#[derive(Debug)]
enum Phase {
    /// The next file.
    Next,
    /// The footer and the page index of the current file.
    Footer(Box<ParquetMetaDataPushDecoder>),
    /// The Bloom filters of the current file's row groups, then its rows.
    Bloom { metadata: Rc<ParquetMetaData>, groups: Vec<usize>, checks: VecDeque<BloomCheck> },
    /// The rows of the current file.
    Rows(Box<ParquetPushDecoder>),
    /// No more rows.
    Done,
}

/// A value a row group must be able to hold, by the Bloom filter of a column.
#[derive(Debug, Clone)]
struct BloomCheck {
    group: usize,
    range: Range<u64>,
    value: Vec<u8>,
}

/// Ranges of a file and their bytes, as a decoder takes them.
type Fetched = (Vec<Range<u64>>, Vec<Bytes>);

/// The ranges a decoder asked for, fetched one request at a time.
#[derive(Debug, Default)]
struct Fetch {
    wanted: Vec<Range<u64>>,
    got: Vec<Bytes>,
}

/// What a decoded batch costs the budget in bytes: the bytes of the buffers no batch decoded before it already
/// paid for. The decoder gives the columns of a page in several batches, and those of view columns share the page's
/// data buffers: weighed whole, each batch would pay for the whole page again.
#[derive(Debug, Default)]
struct DecodedBytes {
    /// The buffers of the last batch decoded, counted by identity.
    buffers: RecordBatchMemoryTracker,
    /// The last batch decoded, kept until the next one is counted: a buffer is identified by its address, which a
    /// buffer freed meanwhile could take.
    last: Option<RecordBatch>,
}

impl DecodedBytes {
    /// The bytes `batch` brings that the last batch decoded did not hold.
    fn of(&mut self, batch: &RecordBatch) -> usize {
        let new = self.buffers.count_batch(batch);
        if let Some(last) = self.last.replace(batch.clone()) {
            self.buffers.uncount_batch(&last);
        }
        new
    }
}

/// The operator that reads the archived files of a read.
#[derive(Debug)]
pub struct ArchiveScan {
    output: SchemaRef,
    prefilter: Option<Document>,
    files: VecDeque<FileRead>,
    current: Option<FileRead>,
    phase: Phase,
    fetch: Fetch,
    /// Columns of the output the current file does not have as the table does: they come from `_doc`.
    from_docs: Vec<usize>,
    stats: ArchiveScanStats,
    decoded: DecodedBytes,
    /// Row groups answered from their statistics, when the scan's fragment allows it.
    statistics: Option<ArchiveStatistics>,
    /// The batches that stand for the answered row groups, given before the rows read.
    answers: VecDeque<RecordBatch>,
    /// The local part of the read, asked for the keys of each batch of rows in key order
    /// ([`ArchiveScan::with_local_probe`]): their rows in the files are left out, since the read takes those keys
    /// from the local part.
    local: Option<Box<dyn LocalProbe>>,
    /// The spans `[from, to]` the keys of the local part lie between, when only they are known.
    local_spans: Vec<(Vec<u8>, Vec<u8>)>,
    /// Set by a scan that only checks its files against `local_spans`.
    blocked: Option<Rc<std::cell::Cell<bool>>>,
}

impl ArchiveScan {
    /// Leaves out the rows of `keys`, which the local part of the read holds (a document written again over a
    /// released one): the read takes them from there (contracts/archive.md, «Lecturas»: a key in both is taken
    /// once, the local one). A row group that may hold one of them is never answered from its statistics. Set
    /// before the scan opens its first file.
    pub fn set_local_keys(&mut self, keys: Vec<Vec<u8>>) {
        self.local = Some(Box::new(SortedKeys::new(keys)));
    }

    /// The scan with `probe` as its read's local part: each batch of rows of a file is merged in key order with it
    /// and the rows of the keys it gives are left out, and a row group that may hold one of them is never answered
    /// from its statistics. No key of the local part is held between two batches.
    #[must_use]
    pub fn with_local_probe(mut self, probe: Box<dyn LocalProbe>) -> Self {
        self.local = Some(probe);
        self
    }

    /// Whether the local part gives a key between the bounds `keys` of [`KEY_COLUMN`] of a row group the scan would
    /// answer from its statistics; a row group without such bounds may hold one. Only asked when the row group could
    /// be answered at all.
    fn local_in_group(
        &mut self,
        keys: &Bounds,
    ) -> Result<bool, teseladb_sqlplan::common::SqlError> {
        if self.statistics.is_none() || self.prefilter.is_some() {
            return Ok(false);
        }
        let Some(probe) = self.local.as_mut() else { return Ok(false) };
        match (keys.min.get(KEY_COLUMN), keys.max.get(KEY_COLUMN)) {
            (Some(Value::Binary { bytes: lo, .. }), Some(Value::Binary { bytes: hi, .. })) => {
                probe.holds_between(lo, hi)
            }
            _ => Ok(true),
        }
    }

    /// For each row of a batch whose keys are `keys`, whether the local part gives its key; only the rows `inside`
    /// the read's keys are asked for. The batch's keys are sorted and asked for once each: what the merge of the
    /// batch with the local part in key order holds is the batch's keys alone.
    fn local_held(
        &mut self,
        keys: &BinaryArray,
        inside: &[Option<bool>],
    ) -> Result<Vec<bool>, teseladb_sqlplan::common::SqlError> {
        let Some(probe) = self.local.as_mut() else { return Ok(vec![false; keys.len()]) };
        let asked = |i: usize| inside.get(i).copied().flatten() == Some(true);
        let mut distinct: Vec<&[u8]> =
            (0..keys.len()).filter(|&i| asked(i)).map(|i| keys.value(i)).collect();
        distinct.sort_unstable();
        distinct.dedup();
        if distinct.is_empty() {
            return Ok(vec![false; keys.len()]);
        }
        let found = probe.holds(&distinct)?;
        if found.len() != distinct.len() {
            return Err(error::internal("the local part answered another number of keys"));
        }
        Ok((0..keys.len())
            .map(|i| asked(i) && distinct.binary_search(&keys.value(i)).is_ok_and(|at| found[at]))
            .collect())
    }

    /// The batch that stands for the answered row group `answer` under the fragment's aggregate, of the scan's
    /// output: see [`ArchiveStatistics`]. `None` when a column of the output is not answered, or not of its type.
    fn answer_batch(&self, answer: &GroupAnswer) -> Option<RecordBatch> {
        let statistics = self.statistics.as_ref()?;
        if self.output.fields().is_empty() {
            let rows = usize::try_from(answer.rows).ok()?;
            let options =
                teseladb_columns::array::RecordBatchOptions::new().with_row_count(Some(rows));
            return RecordBatch::try_new_with_options(
                Rc::clone(&self.output),
                Vec::new(),
                &options,
            )
            .ok();
        }
        let mut columns: Vec<ArrayRef> = Vec::with_capacity(self.output.fields().len());
        for field in self.output.fields() {
            let at = statistics.columns.iter().position(|c| c == field.name())?;
            let (lo, hi) = answer.bounds.get(at)?;
            if lo.data_type() != field.data_type() || hi.data_type() != field.data_type() {
                return None;
            }
            columns.push(teseladb_columns::compute::concat(&[&**lo, &**hi]).ok()?);
        }
        RecordBatch::try_new(Rc::clone(&self.output), columns).ok()
    }
    /// The scan answering the row groups it would read whole from their statistics, as `statistics` asks, and
    /// reading the rest. Only a scan without a filter answers any: a filter decides row by row.
    #[must_use]
    pub fn with_statistics(mut self, statistics: ArchiveStatistics) -> Self {
        self.statistics = Some(statistics);
        self
    }

    /// The row group `group` of the current file answered from its statistics, when the scan answers any and every
    /// row of it is a row of the read.
    fn answered(
        &self,
        metadata: &ParquetMetaData,
        schema: &Schema,
        group: usize,
    ) -> Option<GroupAnswer> {
        let statistics = self.statistics.as_ref()?;
        let file = self.current.as_ref()?;
        if self.prefilter.is_some() {
            return None;
        }
        // The footer's row groups must add up to the manifest's rows: a file that does not is read.
        let rows: Option<u64> = metadata
            .row_groups()
            .iter()
            .try_fold(0_u64, |sum, g| sum.checked_add(u64::try_from(g.num_rows()).ok()?));
        if rows.is_none() || rows != file.rows {
            return None;
        }
        group_answer(metadata, schema, group, file, &statistics.columns, &statistics.rewritten)
    }
    /// A scan of `files` of a table with `table` (`_id` first, `_doc` last) for the columns `projection` (indexes
    /// into it; none is all), which may skip what `prefilter` (the scan's filter on the documents) rules out.
    pub fn new(
        files: Vec<FileRead>,
        table: SchemaRef,
        projection: Option<&[usize]>,
        prefilter: Option<Document>,
    ) -> Self {
        let output = match projection {
            Some(indexes) => Rc::new(Schema::new(
                indexes.iter().map(|&i| table.field(i).clone()).collect::<Vec<_>>(),
            )),
            None => table,
        };
        Self {
            output,
            prefilter: prefilter.and_then(without_key_conditions),
            files: files.into(),
            current: None,
            phase: Phase::Next,
            fetch: Fetch::default(),
            from_docs: Vec::new(),
            stats: ArchiveScanStats::default(),
            decoded: DecodedBytes::default(),
            statistics: None,
            answers: VecDeque::new(),
            local: None,
            local_spans: Vec::new(),
            blocked: None,
        }
    }

    /// What the scan left out and read so far.
    pub fn stats(&self) -> ArchiveScanStats {
        self.stats
    }

    fn file(&self) -> Result<&FileRead, teseladb_sqlplan::common::SqlError> {
        self.current.as_ref().ok_or_else(|| error::internal("an archive scan without its file"))
    }

    /// The next request of the ranges of `wanted`, or `None` once every range came; `metadata` when they are of the
    /// file's footer or page index.
    fn next_request(&mut self, wanted: Vec<Range<u64>>, metadata: bool) -> Option<IoRequest> {
        if self.fetch.wanted.is_empty() {
            self.fetch = Fetch { wanted, got: Vec::new() };
        }
        let range = self.fetch.wanted.get(self.fetch.got.len())?.clone();
        let file = Rc::from(self.current.as_ref()?.object.as_str());
        self.stats.bytes_read += range.end - range.start;
        Some(IoRequest::ArchiveRead {
            file,
            offset: range.start,
            len: u32::try_from(range.end - range.start).unwrap_or(u32::MAX),
            metadata,
        })
    }

    /// Takes the answer to the last request; the ranges and their bytes once all came.
    fn answer(
        &mut self,
        input: &mut Inputs,
    ) -> Result<Option<Fetched>, teseladb_sqlplan::common::SqlError> {
        let Some(result) = input.take_io() else { return Ok(None) };
        match result {
            IoResult::Bytes(bytes) => self.fetch.got.push(Bytes::from(bytes)),
            IoResult::Failed { message, .. } => return Err(error::retryable(message)),
            other => return Err(error::internal(format!("an archive read gave {other:?}"))),
        }
        if self.fetch.got.len() < self.fetch.wanted.len() {
            return Ok(None);
        }
        let fetch = std::mem::take(&mut self.fetch);
        Ok(Some((fetch.wanted, fetch.got)))
    }

    /// Plans the rows of a file once its footer is read: the row groups, the Bloom checks and the columns.
    fn plan(
        &mut self,
        metadata: ParquetMetaData,
    ) -> Result<Phase, teseladb_sqlplan::common::SqlError> {
        let metadata = Rc::new(metadata);
        let file = self.file()?.clone();
        // The object must be the manifest entry's file before any of its rows or statistics is taken: by ranges the
        // documents cannot be summed, but the footer names the checksum the file was written with.
        if let Some(expected) = file.checksum {
            let stored =
                super::file::stored_checksum(metadata.file_metadata().key_value_metadata()).ok();
            if stored != Some(expected) {
                return Err(error::data_corruption(format!(
                    "the archived object {} is not the file of its manifest entry",
                    file.object
                )));
            }
        }
        let reader = ArrowReaderMetadata::try_new(Rc::clone(&metadata), ArrowReaderOptions::new())
            .map_err(corrupt)?;
        let schema = Rc::clone(reader.schema());
        let mut groups = Vec::new();
        for group in 0..metadata.num_row_groups() {
            let keys = group_bounds(&metadata, &schema, group, &[KEY_COLUMN])?;
            let fields = filter_fields(self.prefilter.as_ref());
            let fields: Vec<&str> = fields.iter().map(String::as_str).collect();
            let bounds = group_bounds(&metadata, &schema, group, &fields)?;
            let keys_meet = key_bounds_meet(&keys, &file.keys);
            let filter_meets = self.prefilter.as_ref().is_none_or(|f| prune(f, &bounds));
            if !(keys_meet && filter_meets) {
                self.stats.row_groups_pruned += 1;
            } else if let Some(blocked) = &self.blocked {
                // Only a check: whether a row group the read takes may hold a key of the local part.
                if self.crosses_local(&keys) {
                    blocked.set(true);
                }
            } else if self.crosses_local(&keys) || self.local_in_group(&keys)? {
                groups.push(group);
            } else if let Some((answer, batch)) = self
                .answered(&metadata, &schema, group)
                .and_then(|answer| self.answer_batch(&answer).map(|batch| (answer, batch)))
            {
                self.stats.row_groups_answered += 1;
                self.answers.push_back(batch);
                if let Some(statistics) = &self.statistics {
                    statistics.answered.borrow_mut().push(answer);
                }
            } else {
                groups.push(group);
            }
        }
        if self.blocked.is_some() {
            return Ok(Phase::Next);
        }
        let checks = bloom_checks(&metadata, &schema, &groups, self.prefilter.as_ref());
        Ok(Phase::Bloom { metadata, groups, checks: checks.into() })
    }

    /// Whether a row group whose keys lie between the bounds `keys` of [`KEY_COLUMN`] may hold a key between two of
    /// [`ArchiveScan::with_local_spans`]'s; a row group without such bounds may, when there are any.
    fn crosses_local(&self, keys: &Bounds) -> bool {
        if self.local_spans.is_empty() {
            return false;
        }
        match (keys.min.get(KEY_COLUMN), keys.max.get(KEY_COLUMN)) {
            (Some(Value::Binary { bytes: lo, .. }), Some(Value::Binary { bytes: hi, .. })) => {
                self.local_spans.iter().any(|(from, to)| {
                    from.as_slice() <= hi.as_slice() && lo.as_slice() <= to.as_slice()
                })
            }
            _ => true,
        }
    }

    /// The scan with the keys of the local part of its read given as the spans `[from, to]` they lie between, in
    /// place of the keys themselves (the local part answered from its statistics, 025 T240): a row group that may
    /// hold one of them is never answered from its statistics.
    #[must_use]
    pub fn with_local_spans(mut self, spans: Vec<(Vec<u8>, Vec<u8>)>) -> Self {
        self.local_spans = spans;
        self
    }

    /// The scan as a check only: it reads the footers of its files and sets `blocked` when a row group its read takes
    /// may hold a key between two of [`ArchiveScan::with_local_spans`]'s, and gives no row. With the footers kept by
    /// its reader, the scan that follows does not read them again.
    #[must_use]
    pub fn check_only(mut self, blocked: Rc<std::cell::Cell<bool>>) -> Self {
        self.blocked = Some(blocked);
        self
    }

    /// The decoder of the rows of the row groups left after the Bloom filters.
    fn rows(
        &mut self,
        metadata: Rc<ParquetMetaData>,
        groups: Vec<usize>,
    ) -> Result<Phase, teseladb_sqlplan::common::SqlError> {
        self.stats.row_groups_read += groups.len();
        if groups.is_empty() {
            return Ok(Phase::Next);
        }
        let reader = ArrowReaderMetadata::try_new(Rc::clone(&metadata), ArrowReaderOptions::new())
            .map_err(corrupt)?;
        let schema = Rc::clone(reader.schema());
        // The output's columns the file has as the table does; the rest come from the documents. A field of the
        // documents named `_key` is never the file's column of that name, which holds the keys.
        self.from_docs.clear();
        let mut roots = Vec::new();
        for (index, field) in self.output.fields().iter().enumerate() {
            match schema.index_of(field.name()) {
                Ok(at)
                    if field.name() != KEY_COLUMN
                        && schema.field(at).data_type() == field.data_type() =>
                {
                    roots.push(at)
                }
                _ => self.from_docs.push(index),
            }
        }
        for name in [KEY_COLUMN, DOC_COLUMN] {
            let wanted = name == KEY_COLUMN || !self.from_docs.is_empty();
            if let (true, Ok(at)) = (wanted, schema.index_of(name)) {
                roots.push(at);
            }
        }
        roots.sort_unstable();
        roots.dedup();
        let mask = ProjectionMask::roots(metadata.file_metadata().schema_descr(), roots);
        let mut builder = ParquetPushDecoderBuilder::new_with_metadata(reader)
            .with_row_groups(groups.clone())
            .with_projection(mask);
        if let Some(selection) = self.page_selection(&metadata, &schema, &groups)? {
            builder = builder.with_row_selection(selection);
        }
        Ok(Phase::Rows(Box::new(builder.build().map_err(corrupt)?)))
    }

    /// The rows of `groups` whose pages may meet a filter that is a conjunction of conditions on fields; `None`
    /// keeps every row.
    fn page_selection(
        &mut self,
        metadata: &ParquetMetaData,
        schema: &Schema,
        groups: &[usize],
    ) -> Result<Option<RowSelection>, teseladb_sqlplan::common::SqlError> {
        let Some(conditions) = self.prefilter.as_ref().and_then(per_field) else { return Ok(None) };
        let Some(page_index) = metadata.page_index() else { return Ok(None) };
        let mut selection: Option<RowSelection> = None;
        for (field, condition) in conditions {
            let Ok(converter) = StatisticsConverter::try_new(
                &field,
                schema,
                metadata.file_metadata().schema_descr(),
            ) else {
                continue;
            };
            let mut selectors = Vec::new();
            for &group in groups {
                let mins =
                    converter.data_page_mins(page_index.as_ref(), [&group]).map_err(corrupt)?;
                let maxes =
                    converter.data_page_maxes(page_index.as_ref(), [&group]).map_err(corrupt)?;
                let counts = converter
                    .data_page_row_counts(page_index.as_ref(), metadata.row_groups(), [&group])
                    .map_err(corrupt)?;
                let rows = usize::try_from(metadata.row_group(group).num_rows()).map_err(|_| {
                    error::data_corruption("a row group of a negative number of rows")
                })?;
                // Pages without a row count (a column index without its offset index) or counts
                // that do not add up to the row group would make a selection shorter or longer
                // than the group, and a shorter one drops its last rows silently: the whole group
                // is read instead (pruning never drops a row the filter could keep).
                let usable = |c: &teseladb_columns::array::UInt64Array| {
                    c.len() == mins.len()
                        && c.null_count() == 0
                        && c.values().iter().try_fold(0_u64, |sum, n| sum.checked_add(*n))
                            == Some(rows as u64)
                };
                let Some(counts) = counts.filter(usable) else {
                    selectors.push(RowSelector::select(rows));
                    continue;
                };
                for page in 0..mins.len() {
                    let count = counts.value(page) as usize;
                    let bounds = Bounds {
                        min: bound_doc(&field, value_at(mins.as_ref(), page)),
                        max: bound_doc(&field, value_at(maxes.as_ref(), page)),
                    };
                    if prune(&condition, &bounds) {
                        selectors.push(RowSelector::select(count));
                    } else {
                        self.stats.pages_pruned += 1;
                        selectors.push(RowSelector::skip(count));
                    }
                }
            }
            let this = RowSelection::from(selectors);
            selection = Some(match selection {
                Some(before) => before.intersection(&this),
                None => this,
            });
        }
        Ok(selection)
    }

    /// The output batch of a batch of the file: the asked columns, those the file lacks from the documents, and only
    /// the rows of the read's keys.
    fn output_of(
        &mut self,
        batch: &RecordBatch,
    ) -> Result<Option<RecordBatch>, teseladb_sqlplan::common::SqlError> {
        let keys = self.file()?.keys.clone();
        let key_column = batch
            .column_by_name(KEY_COLUMN)
            .and_then(|c| c.as_any().downcast_ref::<BinaryArray>())
            .ok_or_else(|| {
                error::data_corruption("an archive file without the keys of its rows")
            })?;
        let in_keys: Vec<Option<bool>> = key_column
            .iter()
            .map(|key| {
                key.map(|key| {
                    key >= keys.0.as_slice() && (keys.1.is_empty() || key < keys.1.as_slice())
                })
            })
            .collect();
        // A key the local part gives is taken from there (contracts/archive.md, «Lecturas»).
        let held = self.local_held(key_column, &in_keys)?;
        let inside: BooleanArray = in_keys
            .iter()
            .zip(&held)
            .map(|(inside, held)| inside.map(|inside| inside && !held))
            .collect();
        let decoded = match self.from_docs.is_empty() {
            true => None,
            false => {
                let docs = batch
                    .column_by_name(DOC_COLUMN)
                    .and_then(|c| c.as_any().downcast_ref::<BinaryArray>())
                    .ok_or_else(|| {
                        error::data_corruption("an archive file without its documents")
                    })?;
                let mut decoder = BatchDecoder::new(Rc::clone(&self.output), Some(&self.from_docs));
                for doc in docs.iter() {
                    let doc =
                        doc.ok_or_else(|| error::data_corruption("a row without its document"))?;
                    decoder.push_row(doc).map_err(|e| error::data_corruption(e.to_string()))?;
                }
                Some(decoder.finish().map_err(|e| error::internal(e.to_string()))?)
            }
        };
        let mut columns: Vec<ArrayRef> = Vec::with_capacity(self.output.fields().len());
        for (index, field) in self.output.fields().iter().enumerate() {
            let column = match self.from_docs.iter().position(|&i| i == index) {
                Some(at) => decoded.as_ref().map(|d| Rc::clone(d.column(at))),
                None => batch.column_by_name(field.name()).cloned(),
            };
            columns.push(column.ok_or_else(|| error::internal("a column of the archive scan"))?);
        }
        let options = teseladb_columns::array::RecordBatchOptions::new()
            .with_row_count(Some(batch.num_rows()));
        let all = RecordBatch::try_new_with_options(Rc::clone(&self.output), columns, &options)
            .map_err(|e| error::internal(e.to_string()))?;
        let kept =
            filter_record_batch(&all, &inside).map_err(|e| error::internal(e.to_string()))?;
        Ok((kept.num_rows() > 0).then_some(kept))
    }

    fn step_inner(
        &mut self,
        budget: &mut Budget,
        input: &mut Inputs,
    ) -> Result<Step, teseladb_sqlplan::common::SqlError> {
        loop {
            // What stands for the row groups answered from their statistics goes first.
            if let Some(batch) = self.answers.pop_front() {
                return Ok(Step::Output(batch));
            }
            match std::mem::replace(&mut self.phase, Phase::Done) {
                Phase::Done => return Ok(Step::Done),
                Phase::Next => {
                    let Some(file) = self.files.pop_front() else { return Ok(Step::Done) };
                    self.stats.files += 1;
                    let decoder = ParquetMetaDataPushDecoder::try_new(file.bytes)
                        .map_err(corrupt)?
                        .with_page_index_policy(PageIndexPolicy::Optional);
                    self.current = Some(file);
                    self.phase = Phase::Footer(Box::new(decoder));
                }
                Phase::Footer(mut decoder) => {
                    if let Some((ranges, bytes)) = self.answer(input)? {
                        decoder.push_ranges(ranges, bytes).map_err(corrupt)?;
                    }
                    if !self.fetch.wanted.is_empty() {
                        let request = self.next_request(Vec::new(), true);
                        self.phase = Phase::Footer(decoder);
                        return Ok(Step::NeedIo(
                            request.ok_or_else(|| error::internal("no range"))?,
                        ));
                    }
                    match decoder.try_decode().map_err(corrupt)? {
                        DecodeResult::NeedsData(ranges) => {
                            let request = self.next_request(ranges, true);
                            self.phase = Phase::Footer(decoder);
                            return Ok(Step::NeedIo(
                                request.ok_or_else(|| error::internal("an empty request"))?,
                            ));
                        }
                        DecodeResult::Data(metadata) => self.phase = self.plan(metadata)?,
                        DecodeResult::Finished => {
                            return Err(error::data_corruption("an archive file without metadata"));
                        }
                    }
                }
                Phase::Bloom { metadata, mut groups, mut checks } => {
                    if let Some((_, mut bytes)) = self.answer(input)? {
                        let check = checks.pop_front().ok_or_else(|| error::internal("a check"))?;
                        let filter = Sbbf::from_bytes(&bytes.remove(0)).map_err(corrupt)?;
                        if !filter.check(check.value.as_slice()) && groups.contains(&check.group) {
                            groups.retain(|&g| g != check.group);
                            self.stats.row_groups_bloom += 1;
                        }
                    }
                    checks.retain(|c| groups.contains(&c.group));
                    match checks.front() {
                        Some(check) => {
                            // A row group's Bloom filter is kept with the footer: it never changes either.
                            let request = self.next_request(vec![check.range.clone()], true);
                            self.phase = Phase::Bloom { metadata, groups, checks };
                            return Ok(Step::NeedIo(
                                request.ok_or_else(|| error::internal("no range"))?,
                            ));
                        }
                        None => self.phase = self.rows(metadata, groups)?,
                    }
                }
                Phase::Rows(mut decoder) => {
                    if let Some((ranges, bytes)) = self.answer(input)? {
                        decoder.push_ranges(ranges, bytes).map_err(corrupt)?;
                    }
                    if !self.fetch.wanted.is_empty() {
                        let request = self.next_request(Vec::new(), false);
                        self.phase = Phase::Rows(decoder);
                        return Ok(Step::NeedIo(
                            request.ok_or_else(|| error::internal("no range"))?,
                        ));
                    }
                    match decoder.try_decode().map_err(corrupt)? {
                        DecodeResult::NeedsData(ranges) => {
                            let request = self.next_request(ranges, false);
                            self.phase = Phase::Rows(decoder);
                            return Ok(Step::NeedIo(
                                request.ok_or_else(|| error::internal("an empty request"))?,
                            ));
                        }
                        DecodeResult::Data(batch) => {
                            self.phase = Phase::Rows(decoder);
                            budget.charge(batch.num_rows(), self.decoded.of(&batch));
                            if let Some(out) = self.output_of(&batch)? {
                                return Ok(Step::Output(out));
                            }
                            if budget.is_exhausted() {
                                return Ok(Step::Yield);
                            }
                        }
                        DecodeResult::Finished => self.phase = Phase::Next,
                    }
                }
            }
        }
    }
}

impl Operator for ArchiveScan {
    fn step(&mut self, budget: &mut Budget, input: &mut Inputs, _env: &StatementEnv) -> Step {
        match self.step_inner(budget, input) {
            Ok(step) => step,
            Err(e) => {
                self.phase = Phase::Done;
                Step::Failed(e)
            }
        }
    }

    fn schema(&self) -> SchemaRef {
        Rc::clone(&self.output)
    }

    fn inputs(&self) -> usize {
        0
    }

    fn name(&self) -> &'static str {
        "ArchiveScan"
    }
}

/// A file that does not read: `DataCorruptionDetected` (347).
fn corrupt(e: impl std::fmt::Display) -> teseladb_sqlplan::common::SqlError {
    error::data_corruption(format!("an archive file does not read: {e}"))
}

/// The filter without its conditions on a field of the documents named [`KEY_COLUMN`]: the statistics and the pages
/// of a file's column of that name are those of the keys, not of the field, and would rule out rows the filter keeps.
/// Dropping a conjunct lets through more rows, never fewer; the plan applies the whole filter again.
fn without_key_conditions(filter: Document) -> Option<Document> {
    fn names_key(filter: &Document) -> bool {
        filter.iter().any(|(key, value)| match (key, value) {
            ("$and" | "$or", Value::Array(parts)) => parts.iter().any(|part| match part {
                Value::Document(part) => names_key(part),
                _ => false,
            }),
            (field, _) => field == KEY_COLUMN,
        })
    }
    let parts = match filter.get("$and") {
        Some(Value::Array(parts)) if filter.iter().count() == 1 => parts.clone(),
        _ => return (!names_key(&filter)).then_some(filter),
    };
    let mut kept: Vec<Value> = parts
        .into_iter()
        .filter(|part| !matches!(part, Value::Document(part) if names_key(part)))
        .collect();
    match kept.len() {
        0 => None,
        1 => match kept.pop() {
            Some(Value::Document(part)) => Some(part),
            _ => None,
        },
        _ => Some(Document::new().with("$and", kept)),
    }
}

/// The top-level fields a filter names, its operators' arguments aside.
fn filter_fields(filter: Option<&Document>) -> Vec<String> {
    fn walk(filter: &Document, out: &mut Vec<String>) {
        for (key, value) in filter.iter() {
            match (key, value) {
                ("$and" | "$or", Value::Array(parts)) => {
                    for part in parts {
                        if let Value::Document(part) = part {
                            walk(part, out);
                        }
                    }
                }
                (field, _) if !field.starts_with('$') && !out.iter().any(|f| f == field) => {
                    out.push(field.to_owned());
                }
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    if let Some(filter) = filter {
        walk(filter, &mut out);
    }
    out
}

/// The conditions of a filter that is a conjunction of conditions on fields, by field; `None` for any other.
fn per_field(filter: &Document) -> Option<Vec<(String, Document)>> {
    fn walk(filter: &Document, out: &mut Vec<(String, Document)>) -> bool {
        filter.iter().all(|(key, value)| match (key, value) {
            ("$and", Value::Array(parts)) => parts.iter().all(|part| match part {
                Value::Document(part) => walk(part, out),
                _ => false,
            }),
            (field, Value::Document(ops)) if !field.starts_with('$') => {
                out.push((field.to_owned(), Document::new().with(field, ops.clone())));
                true
            }
            _ => false,
        })
    }
    let mut out = Vec::new();
    walk(filter, &mut out).then_some(out)
}

/// A document of one field's bound, or empty when there is none.
fn bound_doc(field: &str, value: Option<Value>) -> Document {
    match value {
        Some(value) => Document::new().with(field, value),
        None => Document::new(),
    }
}

/// The least and greatest values of `fields` in row group `group`, as its statistics give them.
fn group_bounds(
    metadata: &ParquetMetaData,
    schema: &Schema,
    group: usize,
    fields: &[&str],
) -> Result<Bounds, teseladb_sqlplan::common::SqlError> {
    let mut bounds = Bounds::default();
    for &field in fields {
        let Ok(converter) =
            StatisticsConverter::try_new(field, schema, metadata.file_metadata().schema_descr())
        else {
            continue;
        };
        let rg = std::slice::from_ref(metadata.row_group(group));
        let mins = converter.row_group_mins(rg.iter()).map_err(corrupt)?;
        let maxes = converter.row_group_maxes(rg.iter()).map_err(corrupt)?;
        let (min, max) = match field == KEY_COLUMN {
            true => (binary_at(mins.as_ref()), binary_at(maxes.as_ref())),
            false => (value_at(mins.as_ref(), 0), value_at(maxes.as_ref(), 0)),
        };
        if let (Some(min), Some(max)) = (min, max) {
            bounds.min = std::mem::take(&mut bounds.min).with(field, min);
            bounds.max = std::mem::take(&mut bounds.max).with(field, max);
        }
    }
    Ok(bounds)
}

/// The first value of a binary array as a BSON binary (the keys' bounds).
fn binary_at(array: &dyn Array) -> Option<Value> {
    let array = array.as_any().downcast_ref::<BinaryArray>()?;
    (!array.is_empty() && !array.is_null(0))
        .then(|| Value::Binary { subtype: 0, bytes: array.value(0).to_vec() })
}

/// Whether a row group whose keys lie between the bounds of [`KEY_COLUMN`] may hold a key of `keys`.
fn key_bounds_meet(bounds: &Bounds, keys: &(Vec<u8>, Vec<u8>)) -> bool {
    let (Some(Value::Binary { bytes: min, .. }), Some(Value::Binary { bytes: max, .. })) =
        (bounds.min.get(KEY_COLUMN), bounds.max.get(KEY_COLUMN))
    else {
        return true;
    };
    // A cut statistic of a binary column stays a bound: the writer cuts a minimum short and raises a cut maximum.
    max.as_slice() >= keys.0.as_slice() && (keys.1.is_empty() || min.as_slice() < keys.1.as_slice())
}

/// The values the filter asks for by equality on a column with a Bloom filter, for each row group, with the range
/// of the group's filter and the value's bytes as the format hashes them.
fn bloom_checks(
    metadata: &ParquetMetaData,
    schema: &Schema,
    groups: &[usize],
    filter: Option<&Document>,
) -> Vec<BloomCheck> {
    let Some(conditions) = filter.and_then(per_field) else { return Vec::new() };
    let descr = metadata.file_metadata().schema_descr();
    let mut checks = Vec::new();
    for (field, condition) in conditions {
        let Some(Value::Document(ops)) = condition.get(&field) else { continue };
        let Some(value) = ops.get("$eq") else { continue };
        if schema.index_of(&field).is_err() {
            continue;
        }
        let Some(column) =
            (0..descr.num_columns()).find(|&c| descr.column(c).path().parts() == [field.as_str()])
        else {
            continue;
        };
        let Some(bytes) = hashed_bytes(descr.column(column).physical_type(), value) else {
            continue;
        };
        for &group in groups {
            let chunk = metadata.row_group(group).column(column);
            let (Some(offset), Some(length)) =
                (chunk.bloom_filter_offset(), chunk.bloom_filter_length())
            else {
                continue;
            };
            let (Ok(offset), Ok(length)) = (u64::try_from(offset), u64::try_from(length)) else {
                continue;
            };
            checks.push(BloomCheck { group, range: offset..offset + length, value: bytes.clone() });
        }
    }
    checks
}

/// The bytes the format hashes for `value` in a column of `physical` type, when the value has exactly that type's
/// meaning; `None` makes no check.
fn hashed_bytes(physical: PhysicalType, value: &Value) -> Option<Vec<u8>> {
    Some(match (physical, value) {
        (PhysicalType::INT64, Value::Int64(v)) => v.to_le_bytes().to_vec(),
        (PhysicalType::INT64, Value::Int32(v)) => i64::from(*v).to_le_bytes().to_vec(),
        (PhysicalType::INT64, Value::DateTime(v)) => v.to_le_bytes().to_vec(),
        (PhysicalType::INT32, Value::Int32(v)) => v.to_le_bytes().to_vec(),
        (PhysicalType::BYTE_ARRAY, Value::String(v)) => v.as_bytes().to_vec(),
        (PhysicalType::FIXED_LEN_BYTE_ARRAY, Value::ObjectId(v)) => v.to_vec(),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use teseladb_columns::array::{AsArray, StringViewArray};
    use teseladb_columns::datatypes::{DataType, Field};

    use super::*;

    #[test]
    fn decoded_batches_that_share_view_data_pay_for_it_once() {
        let schema = Rc::new(Schema::new(vec![Field::new("v", DataType::Utf8View, false)]));
        // Values longer than a view holds, in data buffers both halves of the page keep.
        let views: ArrayRef =
            Rc::new(StringViewArray::from_iter_values((0..1_000).map(|v| format!("{v:0>200}"))));
        let data: usize =
            views.as_string_view().data_buffers().iter().map(|buffer| buffer.capacity()).sum();
        let page = RecordBatch::try_new(schema, vec![views]).expect("a batch");
        let mut decoded = DecodedBytes::default();

        let first = decoded.of(&page.slice(0, 500));
        let second = decoded.of(&page.slice(500, 500));

        assert!(first > data, "{first} bytes for {data} bytes of data");
        // The second half shares the views' buffer and the data with the first: it brings nothing new.
        assert_eq!(second, 0);
        // A batch of its own buffers pays for them all.
        let fresh = Rc::new(StringViewArray::from_iter_values(["x".repeat(200)])) as ArrayRef;
        let alone = RecordBatch::try_from_iter([("v", fresh)]).expect("a batch");
        assert!(decoded.of(&alone) > 200);
    }
}
