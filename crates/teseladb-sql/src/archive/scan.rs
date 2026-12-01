//! The rows of the archived files a read takes (025 FR-064, FR-067), as an operator that asks its driver for byte
//! ranges of the files ([`IoRequest::ArchiveRead`]).
//!
//! For each file of the read ([`FileRead`]): the footer and the page index; the row groups whose statistics may meet
//! the scan's filter and whose keys meet the read's span; of those, the ones whose Bloom filter of `_id` or of the
//! rule's field may hold a value the filter asks for by equality; inside them, the pages whose index may meet the
//! filter; and of all that only the column chunks of the asked columns, `_key`, and `_doc` when an asked column is
//! not in the file (a column the table gained after the file was written comes from its documents). The rows are
//! then cut to the read's keys. Pruning never drops a row the filter could keep: the plan applies the filter again.

mod conditions;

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

use conditions::{
    bloom_checks, bound_doc, corrupt, filter_fields, group_bounds, key_bounds_meet, per_field,
    without_key_conditions,
};

/// A value the scan's own state always holds where it is asked for: its absence is an internal error that names it,
/// the one place such a state is told.
trait OrInternal<T> {
    /// The value, or an internal error naming `what` is missing.
    fn or_internal(self, what: &str) -> Result<T, teseladb_sqlplan::common::SqlError>;
}

impl<T> OrInternal<T> for Option<T> {
    fn or_internal(self, what: &str) -> Result<T, teseladb_sqlplan::common::SqlError> {
        match self {
            Some(value) => Ok(value),
            None => Err(error::internal(format!("an archive scan without {what}"))),
        }
    }
}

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
    /// Row groups a scan with statistics read instead of answering, by why: the footer's rows do not add up to the
    /// manifest's (or the manifest names none), the group is not taken whole or its statistics are not exact, its
    /// answer is not of the output's types, or the local side may hold one of its keys.
    pub refused_rows: usize,
    /// See [`ArchiveScanStats::refused_rows`]: not taken whole, by the step of
    /// [`super::bounds::group_unanswered`] (its key statistics, its span, its keys, an inexact column).
    pub refused_group: [usize; 4],
    /// See [`ArchiveScanStats::refused_rows`].
    pub refused_batch: usize,
    /// See [`ArchiveScanStats::refused_rows`].
    pub refused_local: usize,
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
    /// The Bloom filters of `_key` of the row groups that could be answered from their statistics but have local
    /// keys between their least and greatest key, then the [`Phase::Bloom`] of the groups to read.
    KeyBloom { metadata: Rc<ParquetMetaData>, groups: Vec<usize>, checks: VecDeque<KeyCheck> },
    /// The rows of the current file.
    Rows(Box<ParquetPushDecoder>),
    /// No more rows.
    Done,
}

/// The most local keys between a row group's least and greatest key checked against its `_key` Bloom filter; past
/// them the group is read.
const MOST_LOCAL_KEYS: usize = 4_096;

/// A row group that stands answered from its statistics unless its Bloom filter of `_key` may hold one of the local
/// keys between its least and greatest key.
#[derive(Debug)]
struct KeyCheck {
    /// The byte range of the group's filter.
    range: Range<u64>,
    /// The local keys between its bounds.
    local: Vec<Vec<u8>>,
    answer: GroupAnswer,
    batch: RecordBatch,
    /// Whether this piece answers it ([`ArchiveScan::with_fragment_span`]).
    owned: bool,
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
    /// The span of the fragment this scan reads a piece of ([`ArchiveScan::with_fragment_span`]).
    fragment: Option<(Vec<u8>, Vec<u8>)>,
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
        // A piece of a fragment takes a row group whole when the fragment's span holds all its keys: the pieces cut
        // the fragment's range by its blocks, and a file's row group spans the keys of several of them.
        match &self.fragment {
            Some(span) => {
                // The file's rows all lie in its released span: inside the fragment's span is inside the read.
                let whole = FileRead { keys: span.clone(), ..file.clone() };
                group_answer(
                    metadata,
                    schema,
                    group,
                    &whole,
                    &statistics.columns,
                    &statistics.rewritten,
                )
            }
            None => group_answer(
                metadata,
                schema,
                group,
                file,
                &statistics.columns,
                &statistics.rewritten,
            ),
        }
    }

    /// The scan of one piece of a fragment whose span is `span` (its range): a row group whose keys all lie in the
    /// fragment's span is answered from its statistics by the piece that holds its least key, and left out by the
    /// other pieces, which would otherwise each read the part of it inside their keys and none could take it whole.
    /// Every piece decides alike, so a row group that cannot be answered is read, each piece its part.
    #[must_use]
    pub fn with_fragment_span(mut self, span: (Vec<u8>, Vec<u8>)) -> Self {
        self.fragment = Some(span);
        self
    }

    /// Whether this piece answers a row group whose keys lie between `keys`: it holds the group's least key, or the
    /// scan is not one of a fragment's pieces.
    fn owns(&self, keys: &Bounds) -> bool {
        if self.fragment.is_none() {
            return true;
        }
        let Some(file) = self.current.as_ref() else { return true };
        match keys.min.get(KEY_COLUMN) {
            Some(Value::Binary { bytes: least, .. }) => {
                file.keys.0.as_slice() <= least.as_slice()
                    && (file.keys.1.is_empty() || least.as_slice() < file.keys.1.as_slice())
            }
            _ => true,
        }
    }

    /// Counts why a row group of a scan with statistics and no filter was read instead of answered.
    fn note_refused(
        &mut self,
        (metadata, schema, group): (&ParquetMetaData, &Schema, usize),
        answer: Option<&GroupAnswer>,
    ) {
        /// Where the refusal is counted.
        enum Counted {
            Rows,
            Batch,
            Group(usize),
        }
        let counted = {
            let Some(statistics) = self.statistics.as_ref().filter(|_| self.prefilter.is_none())
            else {
                return;
            };
            let rows: Option<u64> = metadata
                .row_groups()
                .iter()
                .try_fold(0_u64, |sum, g| sum.checked_add(u64::try_from(g.num_rows()).ok()?));
            let Some(file) = self.current.as_ref() else { return };
            if rows.is_none() || rows != file.rows {
                Counted::Rows
            } else if answer.is_some() {
                Counted::Batch
            } else {
                // As `answered` decides it: against the fragment's span when the scan reads one of its pieces.
                let read = match &self.fragment {
                    Some(span) => FileRead { keys: span.clone(), ..file.clone() },
                    None => file.clone(),
                };
                let why = super::bounds::group_unanswered(
                    metadata,
                    schema,
                    group,
                    &read,
                    &statistics.columns,
                    &statistics.rewritten,
                );
                Counted::Group(match why {
                    Some(super::bounds::Unanswered::KeyStatistics) | None => 0,
                    Some(super::bounds::Unanswered::Span) => 1,
                    Some(super::bounds::Unanswered::Keys) => 2,
                    Some(super::bounds::Unanswered::Inexact) => 3,
                })
            }
        };
        match counted {
            Counted::Rows => self.stats.refused_rows += 1,
            Counted::Batch => self.stats.refused_batch += 1,
            Counted::Group(at) => self.stats.refused_group[at] += 1,
        }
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
            fragment: None,
        }
    }

    /// What the scan left out and read so far.
    pub fn stats(&self) -> ArchiveScanStats {
        self.stats
    }

    fn file(&self) -> Result<&FileRead, teseladb_sqlplan::common::SqlError> {
        self.current.as_ref().or_internal("its file")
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

    /// The step that asks for the next range of `wanted` ([`ArchiveScan::next_request`]). Asked only while a file is
    /// open and a range is still to come.
    fn need(
        &mut self,
        wanted: Vec<Range<u64>>,
        metadata: bool,
    ) -> Result<Step, teseladb_sqlplan::common::SqlError> {
        self.next_request(wanted, metadata).map(Step::NeedIo).or_internal("a range to read")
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
        let mut key_checks = VecDeque::new();
        for group in 0..metadata.num_row_groups() {
            let keys = group_bounds(&metadata, &schema, group, &[KEY_COLUMN])?;
            let fields = filter_fields(self.prefilter.as_ref());
            let fields: Vec<&str> = fields.iter().map(String::as_str).collect();
            let bounds = group_bounds(&metadata, &schema, group, &fields)?;
            let keys_meet = key_bounds_meet(&keys, &file.keys);
            let filter_meets = self.prefilter.as_ref().is_none_or(|f| prune(f, &bounds));
            let answer = match keys_meet && filter_meets {
                true => {
                    let found = self.answered(&metadata, &schema, group);
                    let batch = found.as_ref().and_then(|answer| self.answer_batch(answer));
                    if batch.is_none() {
                        self.note_refused(
                            (metadata.as_ref(), schema.as_ref(), group),
                            found.as_ref(),
                        );
                    }
                    found.zip(batch)
                }
                false => None,
            };
            if !(keys_meet && filter_meets) {
                self.stats.row_groups_pruned += 1;
            } else if let Some((answer, batch)) = answer {
                let owned = self.owns(&keys);
                if !self.local_in_group(&keys)? {
                    self.answer_group(answer, batch, owned);
                } else if let Some(check) =
                    self.key_check(&metadata, &keys, (answer, batch), owned)?
                {
                    // Local keys lie between its least and greatest key: in a regular collection they always do
                    // (a key starts with the bucket of its `_id`). Its `_key` Bloom filter says whether it may
                    // hold one of them.
                    key_checks.push_back(check);
                } else {
                    // Too many local keys inside, or no filter: it is read, its rows of the keys the local side
                    // gives left out.
                    self.stats.refused_local += 1;
                    groups.push(group);
                }
            } else {
                groups.push(group);
            }
        }
        if !key_checks.is_empty() {
            return Ok(Phase::KeyBloom { metadata, groups, checks: key_checks });
        }
        let checks = bloom_checks(&metadata, &schema, &groups, self.prefilter.as_ref());
        Ok(Phase::Bloom { metadata, groups, checks: checks.into() })
    }

    /// The row group of `answer` answered from its statistics, standing as `batch` in the piece that `owned` it; the
    /// other pieces of the fragment leave it out, since that piece answered all its rows.
    fn answer_group(&mut self, answer: GroupAnswer, batch: RecordBatch, owned: bool) {
        if !owned {
            self.stats.row_groups_pruned += 1;
            return;
        }
        self.stats.row_groups_answered += 1;
        self.answers.push_back(batch);
        if let Some(statistics) = &self.statistics {
            statistics.answered.borrow_mut().push(answer);
        }
    }

    /// The check of a row group that could be answered from its statistics but has local keys between its least and
    /// greatest key `keys`: those keys (at most [`MOST_LOCAL_KEYS`]) against the group's Bloom filter of
    /// [`KEY_COLUMN`]. `None` when there are more, or the group has no such filter: it is read.
    fn key_check(
        &mut self,
        metadata: &ParquetMetaData,
        keys: &Bounds,
        (answer, batch): (GroupAnswer, RecordBatch),
        owned: bool,
    ) -> Result<Option<KeyCheck>, teseladb_sqlplan::common::SqlError> {
        let (Some(Value::Binary { bytes: lo, .. }), Some(Value::Binary { bytes: hi, .. })) =
            (keys.min.get(KEY_COLUMN), keys.max.get(KEY_COLUMN))
        else {
            return Ok(None);
        };
        let Some(range) = conditions::key_filter_range(metadata, answer.group) else {
            return Ok(None);
        };
        let Some(probe) = self.local.as_mut() else { return Ok(None) };
        let Some(local) = probe.keys_between(lo, hi, MOST_LOCAL_KEYS)? else { return Ok(None) };
        Ok(Some(KeyCheck { range, local, answer, batch, owned }))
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
        // Faulty variant (025 FR-064, lane SIM1): the file's row of a document written again locally over a
        // released one is kept beside the local one; the simulator's `sql-archive` workload reads that key twice.
        #[cfg(teseladb_bug = "archive_local_rewrite_loses")]
        let held = vec![false; held.len()];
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
                Some(decoder.finish().map_err(error::internal)?)
            }
        };
        let mut columns: Vec<ArrayRef> = Vec::with_capacity(self.output.fields().len());
        for (index, field) in self.output.fields().iter().enumerate() {
            let column = match self.from_docs.iter().position(|&i| i == index) {
                Some(at) => decoded.as_ref().map(|d| Rc::clone(d.column(at))),
                None => batch.column_by_name(field.name()).cloned(),
            };
            columns.push(column.or_internal("a column of its output")?);
        }
        let options = teseladb_columns::array::RecordBatchOptions::new()
            .with_row_count(Some(batch.num_rows()));
        let all = RecordBatch::try_new_with_options(Rc::clone(&self.output), columns, &options)
            .map_err(error::internal)?;
        let kept = filter_record_batch(&all, &inside).map_err(error::internal)?;
        Ok((kept.num_rows() > 0).then_some(kept))
    }

    fn step_inner(
        &mut self,
        budget: &mut Budget,
        input: &mut Inputs,
        batch_rows: usize,
    ) -> Result<Step, teseladb_sqlplan::common::SqlError> {
        loop {
            // What stands for the row groups answered from their statistics goes first, in batches of at most the
            // statement's rows (FR-029): a count's stands for a whole row group, without columns.
            if let Some(batch) = self.answers.pop_front() {
                let most = batch_rows.max(1);
                if batch.num_rows() > most {
                    self.answers.push_front(batch.slice(most, batch.num_rows() - most));
                    return Ok(Step::Output(batch.slice(0, most)));
                }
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
                        let step = self.need(Vec::new(), true)?;
                        self.phase = Phase::Footer(decoder);
                        return Ok(step);
                    }
                    match decoder.try_decode().map_err(corrupt)? {
                        DecodeResult::NeedsData(ranges) => {
                            let step = self.need(ranges, true)?;
                            self.phase = Phase::Footer(decoder);
                            return Ok(step);
                        }
                        DecodeResult::Data(metadata) => self.phase = self.plan(metadata)?,
                        DecodeResult::Finished => {
                            return Err(error::data_corruption("an archive file without metadata"));
                        }
                    }
                }
                Phase::KeyBloom { metadata, mut groups, mut checks } => {
                    if let Some((_, mut bytes)) = self.answer(input)? {
                        let check = checks.pop_front().or_internal("the key check it asked for")?;
                        let filter = Sbbf::from_bytes(&bytes.remove(0)).map_err(corrupt)?;
                        // A local key the filter may hold sends the group to be read; none: answered.
                        if check.local.iter().any(|key| filter.check(key.as_slice())) {
                            self.stats.refused_local += 1;
                            groups.push(check.answer.group);
                        } else {
                            self.answer_group(check.answer, check.batch, check.owned);
                        }
                    }
                    match checks.front() {
                        Some(check) => {
                            // Kept with the footer: a row group's Bloom filter never changes.
                            let range = check.range.clone();
                            let step = self.need(vec![range], true)?;
                            self.phase = Phase::KeyBloom { metadata, groups, checks };
                            return Ok(step);
                        }
                        None => {
                            groups.sort_unstable();
                            let reader = ArrowReaderMetadata::try_new(
                                Rc::clone(&metadata),
                                ArrowReaderOptions::new(),
                            )
                            .map_err(corrupt)?;
                            let schema = Rc::clone(reader.schema());
                            let checks =
                                bloom_checks(&metadata, &schema, &groups, self.prefilter.as_ref());
                            self.phase = Phase::Bloom { metadata, groups, checks: checks.into() };
                        }
                    }
                }
                Phase::Bloom { metadata, mut groups, mut checks } => {
                    if let Some((_, mut bytes)) = self.answer(input)? {
                        let check = checks.pop_front().or_internal("the check it asked for")?;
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
                            let range = check.range.clone();
                            let step = self.need(vec![range], true)?;
                            self.phase = Phase::Bloom { metadata, groups, checks };
                            return Ok(step);
                        }
                        None => self.phase = self.rows(metadata, groups)?,
                    }
                }
                Phase::Rows(mut decoder) => {
                    if let Some((ranges, bytes)) = self.answer(input)? {
                        decoder.push_ranges(ranges, bytes).map_err(corrupt)?;
                    }
                    if !self.fetch.wanted.is_empty() {
                        let step = self.need(Vec::new(), false)?;
                        self.phase = Phase::Rows(decoder);
                        return Ok(step);
                    }
                    match decoder.try_decode().map_err(corrupt)? {
                        DecodeResult::NeedsData(ranges) => {
                            let step = self.need(ranges, false)?;
                            self.phase = Phase::Rows(decoder);
                            return Ok(step);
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
    fn step(&mut self, budget: &mut Budget, input: &mut Inputs, env: &StatementEnv) -> Step {
        match self.step_inner(budget, input, env.batch_rows) {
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

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_columns::array::{AsArray, StringViewArray};
    use teseladb_columns::datatypes::{DataType, Field};

    use super::*;

    fn condition(field: &str, op: &str, value: i64) -> Document {
        Document::new().with(field, Document::new().with(op, value))
    }

    fn table() -> SchemaRef {
        Rc::new(Schema::new(vec![
            Field::new("_id", DataType::Int64, true),
            Field::new("total", DataType::Int64, true),
            Field::new(DOC_COLUMN, DataType::Binary, false),
        ]))
    }

    /// A local part that answers another number of keys than it was asked for.
    #[derive(Debug)]
    struct Miscounting;

    impl LocalProbe for Miscounting {
        fn holds(
            &mut self,
            _keys: &[&[u8]],
        ) -> Result<Vec<bool>, teseladb_sqlplan::common::SqlError> {
            Ok(Vec::new())
        }

        fn holds_between(
            &mut self,
            _low: &[u8],
            _high: &[u8],
        ) -> Result<bool, teseladb_sqlplan::common::SqlError> {
            Ok(true)
        }

        fn keys_between(
            &mut self,
            _low: &[u8],
            _high: &[u8],
            _most: usize,
        ) -> Result<Option<Vec<Vec<u8>>>, teseladb_sqlplan::common::SqlError> {
            Ok(None)
        }
    }

    #[test]
    fn the_filter_loses_its_conditions_on_the_key_column_only() {
        let key = condition(KEY_COLUMN, "$gt", 1);
        let total = condition("total", "$gt", 2);
        let and = |parts: Vec<Document>| {
            Document::new().with("$and", parts.into_iter().map(Value::from).collect::<Vec<_>>())
        };
        // A conjunct on the key is dropped; one left is the filter, none is no filter.
        assert_eq!(
            without_key_conditions(and(vec![key.clone(), total.clone()])),
            Some(total.clone())
        );
        assert_eq!(without_key_conditions(and(vec![key.clone()])), None);
        let two = and(vec![total.clone(), condition("n", "$lt", 3)]);
        assert_eq!(without_key_conditions(two.clone()), Some(two));
        // `$and` beside another condition is one filter: kept whole unless it names the key.
        let beside = and(vec![total.clone()]).with("n", Document::new().with("$lt", 3_i64));
        assert_eq!(without_key_conditions(beside.clone()), Some(beside));
        let or = Document::new().with("$or", vec![Value::from(key), Value::Int32(1)]);
        assert_eq!(without_key_conditions(or), None);
        assert_eq!(without_key_conditions(total.clone()), Some(total));
    }

    #[test]
    fn the_fields_of_a_filter_are_its_top_level_names_once() {
        let filter = Document::new()
            .with(
                "$or",
                vec![
                    Value::Int32(1),
                    Value::from(condition("a", "$eq", 1)),
                    Value::from(condition("a", "$eq", 2)),
                ],
            )
            .with("$expr", true)
            .with("b", 1_i64);
        assert_eq!(filter_fields(Some(&filter)), vec!["a".to_owned(), "b".to_owned()]);
        assert!(filter_fields(None).is_empty());
    }

    #[test]
    fn only_a_conjunction_of_conditions_on_fields_is_taken_field_by_field() {
        let a = condition("a", "$gt", 1);
        let both = Document::new()
            .with("$and", vec![Value::from(a.clone()), Value::from(condition("b", "$lt", 2))]);
        let fields = per_field(&both).expect("a conjunction");
        assert_eq!(fields.iter().map(|(f, _)| f.as_str()).collect::<Vec<_>>(), ["a", "b"]);
        assert_eq!(fields[0].1, a);
        assert_eq!(per_field(&Document::new().with("$expr", Document::new())), None);
        assert_eq!(per_field(&Document::new().with("$and", vec![Value::Int32(1)])), None);
        assert_eq!(per_field(&Document::new().with("a", 1_i64)), None);
    }

    #[test]
    fn a_row_group_without_binary_key_bounds_may_hold_any_key() {
        let keys = (b"b".to_vec(), b"d".to_vec());
        assert!(key_bounds_meet(&Bounds::default(), &keys));
        let binary = |bytes: &[u8]| Value::Binary { subtype: 0, bytes: bytes.to_vec() };
        let bounds = |lo: &[u8], hi: &[u8]| Bounds {
            min: Document::new().with(KEY_COLUMN, binary(lo)),
            max: Document::new().with(KEY_COLUMN, binary(hi)),
        };
        assert!(key_bounds_meet(&bounds(b"a", b"c"), &keys));
        assert!(!key_bounds_meet(&bounds(b"d", b"e"), &keys), "the end is not in the keys");
        assert!(!key_bounds_meet(&bounds(b"a", b"a"), &keys));
        assert!(key_bounds_meet(&bounds(b"x", b"z"), &(b"b".to_vec(), Vec::new())));
        assert_eq!(bound_doc("a", None), Document::new());
    }

    #[test]
    fn an_archive_scan_is_an_operator_without_inputs_of_its_projection() {
        let scan = ArchiveScan::new(Vec::new(), table(), Some(&[1]), None);
        assert_eq!(scan.name(), "ArchiveScan");
        assert_eq!(scan.inputs(), 0);
        assert_eq!(scan.schema().fields().len(), 1);
        assert_eq!(scan.schema().field(0).name(), "total");
        assert_eq!(scan.stats(), ArchiveScanStats::default());
        assert!(scan.file().is_err(), "no file is open");
    }

    #[test]
    fn a_local_part_that_miscounts_its_keys_fails_the_scan() {
        let mut scan = ArchiveScan::new(Vec::new(), table(), None, None)
            .with_local_probe(Box::new(Miscounting));
        let keys = BinaryArray::from_iter_values([b"a".as_slice(), b"b".as_slice()]);
        let error = scan.local_held(&keys, &[Some(true), Some(true)]).unwrap_err();
        assert!(error.to_string().contains("another number of keys"), "{error}");
        // No row inside the read's keys: nothing is asked.
        assert_eq!(scan.local_held(&keys, &[Some(false), None]).unwrap(), vec![false, false]);
    }

    #[test]
    fn a_scan_without_statistics_or_with_a_filter_answers_no_row_group() {
        let keys = Bounds::default();
        let mut plain = ArchiveScan::new(Vec::new(), table(), None, None)
            .with_local_probe(Box::new(Miscounting));
        assert!(!plain.local_in_group(&keys).unwrap());
        let mut filtered =
            ArchiveScan::new(Vec::new(), table(), None, Some(condition("total", "$gt", 1)))
                .with_local_probe(Box::new(Miscounting))
                .with_statistics(ArchiveStatistics::default());
        assert!(!filtered.local_in_group(&keys).unwrap());
        // With statistics, no filter and keys without binary bounds, the local part may hold one.
        let mut answering = ArchiveScan::new(Vec::new(), table(), None, None)
            .with_local_probe(Box::new(Miscounting))
            .with_statistics(ArchiveStatistics::default());
        assert!(answering.local_in_group(&keys).unwrap());
    }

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
