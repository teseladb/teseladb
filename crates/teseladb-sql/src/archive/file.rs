//! The Parquet files of the cold tier (025 FR-062, FR-064, contracts/archive.md, «Objetos»).
//!
//! A file holds the documents of one window of dates of a range's span, read at one committed mark: the columns of
//! the table's schema at that mark (`_id` first, `_doc` last), then [`KEY_COLUMN`] with each document's key in the
//! range, which a read uses to take only the keys of its released span. Rows go in the order of the rule's field and
//! then of `_id`; pages carry their CRC, row groups their statistics, columns their page index, and `_id` and the
//! rule's field a Bloom filter. The file's key-value metadata holds the mark, the span, the collection, the schema
//! version and the checksum of its documents ([`checksum`]).

use std::rc::Rc;

use teseladb_bson::{Document, RawDoc, RawValue};
use teseladb_columns::array::{
    Array, ArrayRef, BinaryArray, BooleanArray, FixedSizeBinaryArray, Float64Array, Int32Array,
    Int64Array, RecordBatch, StringArray, TimestampMillisecondArray,
};
use teseladb_columns::datatypes::{DataType, Field, Schema, SchemaRef, TimeUnit};
use teseladb_keys::{Direction, Hlc, encode};
use teseladb_parquet::bytes::Bytes;
use teseladb_parquet::format::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use teseladb_parquet::format::arrow::{
    ArrowWriter, BSON_LOGICAL_TYPE, PARQUET_LOGICAL_TYPE_META_KEY,
};
use teseladb_parquet::format::basic::{Compression, ZstdLevel};
use teseladb_parquet::format::file::metadata::KeyValue;
use teseladb_parquet::format::file::properties::{EnabledStatistics, WriterProperties};
use teseladb_parquet::format::schema::types::ColumnPath;
use teseladb_range::archive::Span;

use super::ArchiveError;
use crate::schema::{DOC_COLUMN, ID_COLUMN};
use crate::source::BatchDecoder;

/// The column with each document's key in its range.
pub const KEY_COLUMN: &str = "_key";
/// The key of the file's metadata with the mark its rows were read at (`physical.logical`).
pub const META_MARK: &str = "teseladb.mark";
/// The key of the file's metadata with its span of keys (both ends in hexadecimal, `start-end`).
pub const META_SPAN: &str = "teseladb.span";
/// The key of the file's metadata with the collection's identifier.
pub const META_COLLECTION: &str = "teseladb.collection";
/// The key of the file's metadata with the schema version it was written with.
pub const META_SCHEMA_VERSION: &str = "teseladb.schema_version";
/// The key of the file's metadata with the checksum of its documents.
pub const META_CHECKSUM: &str = "teseladb.checksum";
/// The key of the file's metadata with the least and the greatest NaN of each double column in each row group that
/// holds one (025 T240): entries `group:column:least:greatest` joined by `;`, the column's name in hexadecimal and
/// each NaN by its 64 bits in hexadecimal. A row group's statistics leave NaNs out (and count them), so `min` and
/// `max` of a double column, which place a NaN by its sign and bits, need them to be answered from the statistics.
/// No entry is written for a file without a NaN.
pub const META_NANS: &str = "teseladb.nans";
/// The writer a file names in its footer (`created_by`), in the form the format asks for
/// (`<application> version <version>`): readers of other products decide by it which known defects of a writer
/// to work around, so a file must not name a writer that did not write it.
pub const CREATED_BY: &str = concat!("teseladb version ", env!("CARGO_PKG_VERSION"));
/// The most bytes of a row group (contract: 64 MiB).
pub const MAX_ROW_GROUP_BYTES: usize = 64 * 1024 * 1024;
/// The most bytes of a file (contract: 256 MiB); the archive job cuts a window's documents into files below it.
pub const MAX_FILE_BYTES: u64 = 256 * 1024 * 1024;

/// A document of a file: its key in the range and its stored bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveRow {
    /// The document's key in its range.
    pub key: Vec<u8>,
    /// The document, as BSON.
    pub doc: Vec<u8>,
}

/// What a file says of itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileHeader {
    /// The committed mark its rows were read at.
    pub mark: Hlc,
    /// The span of keys it covers.
    pub span: Span,
    /// The collection's identifier.
    pub collection: u32,
    /// The version of the table's schema it was written with.
    pub schema_version: u64,
    /// The rule's field, which orders the rows and has a Bloom filter.
    pub field: String,
}

/// How the rows of a file are cut into row groups and pages: the defaults of the archive, smaller in tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileLayout {
    /// The most rows of a row group (its bytes are bounded by [`MAX_ROW_GROUP_BYTES`] too).
    pub row_group_rows: usize,
    /// The most rows of a data page.
    pub page_rows: usize,
}

impl Default for FileLayout {
    fn default() -> Self {
        Self { row_group_rows: 1024 * 1024, page_rows: 20_000 }
    }
}

/// A written file and the figures of its manifest entry.
#[derive(Debug, Clone, PartialEq)]
pub struct WrittenFile {
    /// The file's bytes.
    pub bytes: Vec<u8>,
    /// Its rows.
    pub rows: u64,
    /// The checksum of its documents ([`checksum`]).
    pub checksum: u64,
    /// The least value of each column of a simple type, as a BSON document.
    pub min: Vec<u8>,
    /// The greatest value of each column of a simple type, as a BSON document.
    pub max: Vec<u8>,
}

/// The checksum of a file's documents: XXH64 of each document's length (4 bytes, little endian) and bytes, in the
/// file's order.
pub fn checksum<'a>(docs: impl IntoIterator<Item = &'a [u8]>) -> u64 {
    let mut hasher = teseladb_hash::Xxh64::new(0);
    for doc in docs {
        hasher.update(&(doc.len() as u32).to_le_bytes());
        hasher.update(doc);
    }
    hasher.finish()
}

/// The order of the rows of a file: the rule's field (a date; none first), then `_id` in the order of the keys.
fn order_of(row: &ArchiveRow, field: &str) -> (i64, Vec<u8>) {
    let Ok(doc) = RawDoc::from_bytes(&row.doc) else { return (i64::MIN, Vec::new()) };
    let date = match doc.get(field) {
        Some(RawValue::DateTime(ms)) => ms,
        _ => i64::MIN,
    };
    let id = doc.get(ID_COLUMN).map(|id| encode(&[(id, Direction::Ascending)]).0);
    (date, id.unwrap_or_default())
}

fn file_error(what: impl std::fmt::Display) -> ArchiveError {
    ArchiveError::File(what.to_string())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The columns of a table with `schema` a file keeps: all but those Parquet cannot write, a subdocument whose fields
/// have no column at any depth, and a field of the documents named [`KEY_COLUMN`], whose name the keys take. A read
/// takes the columns a file lacks from its `_doc`.
fn file_columns(schema: &Schema) -> Vec<usize> {
    (0..schema.fields().len())
        .filter(|&i| {
            let field = schema.field(i);
            field.name() != KEY_COLUMN && writable(field.data_type())
        })
        .collect()
}

/// Whether Parquet can write a column of `data_type`: no subdocument without fields inside it.
fn writable(data_type: &DataType) -> bool {
    match data_type {
        DataType::Struct(fields) => {
            !fields.is_empty() && fields.iter().all(|field| writable(field.data_type()))
        }
        DataType::List(element) => writable(element.data_type()),
        _ => true,
    }
}

/// The schema of a file of a table with `schema` (`_id` first, `_doc` last): the columns it keeps and the key's.
/// `_doc` is written with the format's `BSON` logical type, so other readers know what its bytes are; they read it
/// as binary.
pub fn file_schema(schema: &Schema) -> SchemaRef {
    let bson = || {
        std::collections::BTreeMap::from([(
            PARQUET_LOGICAL_TYPE_META_KEY.to_owned(),
            BSON_LOGICAL_TYPE.to_owned(),
        )])
    };
    let mut fields: Vec<Field> = file_columns(schema)
        .into_iter()
        .map(|i| {
            let field = schema.field(i).clone();
            if field.name() == DOC_COLUMN { field.with_metadata(bson()) } else { field }
        })
        .collect();
    fields.push(Field::new(KEY_COLUMN, DataType::Binary, false));
    Rc::new(Schema::new(fields))
}

/// Writes the documents `rows` of a table with `schema` into a file (the rows are put in the file's order).
pub fn write_file(
    schema: &SchemaRef,
    header: &FileHeader,
    mut rows: Vec<ArchiveRow>,
    layout: FileLayout,
) -> Result<WrittenFile, ArchiveError> {
    rows.sort_by_cached_key(|row| order_of(row, &header.field));
    let mut decoder = BatchDecoder::new(Rc::clone(schema), None);
    for row in &rows {
        decoder.push_row(&row.doc).map_err(file_error)?;
    }
    let documents = decoder.finish().map_err(file_error)?;
    let keys: ArrayRef =
        Rc::new(BinaryArray::from_iter_values(rows.iter().map(|row| row.key.as_slice())));
    let mut columns: Vec<ArrayRef> =
        file_columns(schema).into_iter().map(|i| Rc::clone(documents.column(i))).collect();
    columns.push(keys);
    let batch = RecordBatch::try_new(file_schema(schema), columns).map_err(file_error)?;

    let sum = checksum(rows.iter().map(|row| row.doc.as_slice()));
    let metadata = vec![
        KeyValue::new(
            META_MARK.into(),
            format!("{}.{}", header.mark.physical, header.mark.logical),
        ),
        KeyValue::new(META_SPAN.into(), format!("{}-{}", hex(&header.span.0), hex(&header.span.1))),
        KeyValue::new(META_COLLECTION.into(), header.collection.to_string()),
        KeyValue::new(META_SCHEMA_VERSION.into(), header.schema_version.to_string()),
        KeyValue::new(META_CHECKSUM.into(), sum.to_string()),
    ];
    let props = WriterProperties::builder()
        .set_created_by(CREATED_BY.to_owned())
        .set_compression(Compression::ZSTD(ZstdLevel::default()))
        .set_statistics_enabled(EnabledStatistics::Page)
        .set_max_row_group_row_count(Some(layout.row_group_rows.max(1)))
        .set_max_row_group_bytes(Some(MAX_ROW_GROUP_BYTES))
        .set_data_page_row_count_limit(layout.page_rows.max(1))
        .set_write_batch_size(layout.page_rows.clamp(1, 1024))
        .set_column_bloom_filter_enabled(ColumnPath::from(ID_COLUMN), true)
        .set_column_bloom_filter_enabled(ColumnPath::from(KEY_COLUMN), true)
        // Every key of a row group is distinct: its filter is sized for them, not for the default.
        .set_column_bloom_filter_max_ndv(
            ColumnPath::from(KEY_COLUMN),
            layout.row_group_rows.max(1) as u64,
        )
        .set_column_bloom_filter_enabled(ColumnPath::from(header.field.as_str()), true)
        .set_key_value_metadata(Some(metadata))
        .build();
    let mut bytes = Vec::new();
    let mut writer =
        ArrowWriter::try_new(&mut bytes, batch.schema(), Some(props)).map_err(file_error)?;
    writer.write(&batch).map_err(file_error)?;
    // Every row group closed, so that the NaNs of each are known before the footer is written.
    writer.flush().map_err(file_error)?;
    let groups = writer
        .flushed_row_groups()
        .iter()
        .map(|g| usize::try_from(g.num_rows()).map_err(file_error))
        .collect::<Result<Vec<_>, _>>()?;
    let nans = nans_of(&batch, &groups);
    if !nans.is_empty() {
        writer.append_key_value_metadata(KeyValue::new(META_NANS.into(), nans));
    }
    writer.close().map_err(file_error)?;

    let (min, max) = with_document_bounds(&rows, bounds_of(&batch));
    Ok(WrittenFile {
        bytes,
        rows: rows.len() as u64,
        checksum: sum,
        min: min.to_bytes().map_err(file_error)?,
        max: max.to_bytes().map_err(file_error)?,
    })
}

/// The least and the greatest NaN of each double column of `batch` in each row group that holds one, as
/// [`META_NANS`] writes them; `groups` are the rows of each row group, in the file's order.
fn nans_of(batch: &RecordBatch, groups: &[usize]) -> String {
    let schema = batch.schema();
    let mut entries = Vec::new();
    for (field, column) in schema.fields().iter().zip(batch.columns()) {
        let Some(values) = column.as_any().downcast_ref::<Float64Array>() else { continue };
        let mut start = 0;
        for (group, &rows) in groups.iter().enumerate() {
            let end = (start + rows).min(values.len());
            let mut nans: Option<(u64, u64)> = None;
            for row in start..end {
                let v = values.value(row);
                if values.is_null(row) || !v.is_nan() {
                    continue;
                }
                let bits = v.to_bits();
                nans = Some(match nans {
                    None => (bits, bits),
                    Some((lo, hi)) => (
                        if v.total_cmp(&f64::from_bits(lo)).is_lt() { bits } else { lo },
                        if v.total_cmp(&f64::from_bits(hi)).is_gt() { bits } else { hi },
                    ),
                });
            }
            if let Some((lo, hi)) = nans {
                entries
                    .push(format!("{group}:{}:{lo:016x}:{hi:016x}", hex(field.name().as_bytes())));
            }
            start = end;
        }
    }
    entries.join(";")
}

/// The least and the greatest NaN of column `field` in row group `group`, as the file's [`META_NANS`] says them:
/// `Some(None)` when it names none for them, `None` when the file has no such record (a file without a NaN, or one
/// written before the record) or it does not read.
pub(crate) fn nans_in(
    metadata: Option<&Vec<KeyValue>>,
    group: usize,
    field: &str,
) -> Option<Option<(f64, f64)>> {
    let record = metadata?.iter().find(|kv| kv.key == META_NANS)?.value.as_deref()?;
    let name = hex(field.as_bytes());
    for entry in record.split(';') {
        let parts: Vec<&str> = entry.split(':').collect();
        let [g, column, lo, hi] = parts.as_slice() else { return None };
        if g.parse::<usize>().ok()? != group || *column != name {
            continue;
        }
        let lo = f64::from_bits(u64::from_str_radix(lo, 16).ok()?);
        let hi = f64::from_bits(u64::from_str_radix(hi, 16).ok()?);
        let ordered = lo.is_nan() && hi.is_nan() && lo.total_cmp(&hi).is_le();
        return ordered.then_some(Some((lo, hi)));
    }
    Some(None)
}

/// The value of row `row` of `array` as BSON, for the types whose order the manifest's bounds and the pruning
/// compare; `None` for a null or another type.
pub(crate) fn value_at(array: &dyn Array, row: usize) -> Option<teseladb_bson::Value> {
    use teseladb_bson::Value;
    if array.is_null(row) {
        return None;
    }
    let any = array.as_any();
    Some(match array.data_type() {
        DataType::Int64 => Value::Int64(any.downcast_ref::<Int64Array>()?.value(row)),
        DataType::Int32 => Value::Int32(any.downcast_ref::<Int32Array>()?.value(row)),
        DataType::Float64 => {
            let v = any.downcast_ref::<Float64Array>()?.value(row);
            if v.is_nan() {
                return None;
            }
            Value::Double(v)
        }
        DataType::Boolean => Value::Boolean(any.downcast_ref::<BooleanArray>()?.value(row)),
        DataType::Utf8 => Value::String(any.downcast_ref::<StringArray>()?.value(row).to_owned()),
        DataType::Timestamp(TimeUnit::Millisecond, _) => {
            Value::DateTime(any.downcast_ref::<TimestampMillisecondArray>()?.value(row))
        }
        DataType::FixedSizeBinary(12) => {
            Value::ObjectId(any.downcast_ref::<FixedSizeBinaryArray>()?.value(row).try_into().ok()?)
        }
        _ => return None,
    })
}

/// The least and the greatest value of each column of a simple type of `batch`.
fn bounds_of(batch: &RecordBatch) -> (Document, Document) {
    let (mut min, mut max) = (Document::new(), Document::new());
    for (field, column) in batch.schema().fields().iter().zip(batch.columns()) {
        let mut least: Option<teseladb_bson::Value> = None;
        let mut greatest: Option<teseladb_bson::Value> = None;
        for row in 0..column.len() {
            let Some(value) = value_at(column.as_ref(), row) else { continue };
            if least
                .as_ref()
                .is_none_or(|l| super::prune::order(&value, l).is_some_and(|o| o.is_lt()))
            {
                least = Some(value.clone());
            }
            if greatest
                .as_ref()
                .is_none_or(|g| super::prune::order(&value, g).is_some_and(|o| o.is_gt()))
            {
                greatest = Some(value);
            }
        }
        if let (Some(least), Some(greatest)) = (least, greatest) {
            min = min.with(field.name().as_str(), least);
            max = max.with(field.name().as_str(), greatest);
        }
    }
    (min, max)
}

/// `(min, max)`, the bounds of a file's columns, with those of each top-level field of the documents `rows` that
/// has none there: a field the table's schema does not name, and every field of a collection whose schema is not
/// known yet (the archive job writes its files with the schema the catalogue holds, none before a SQL statement
/// sampled one). Without them a filter on such a field never rules the file out (025 FR-067). A field whose values
/// do not all compare (two kinds of value, a NaN, an array, a subdocument) gets none, and nulls are left out: no
/// condition on a value meets them. When a document does not read, the bounds stay those of the columns.
fn with_document_bounds(
    rows: &[ArchiveRow],
    (min, max): (Document, Document),
) -> (Document, Document) {
    use std::collections::BTreeMap;
    use teseladb_bson::Value;

    let widen = |(lo, hi): (Value, Value), value: Value| -> Option<(Value, Value)> {
        let below = super::prune::order(&value, &lo)?;
        let above = super::prune::order(&value, &hi)?;
        Some(match (below.is_lt(), above.is_gt()) {
            (true, _) => (value, hi),
            (_, true) => (lo, value),
            _ => (lo, hi),
        })
    };
    let mut fields: BTreeMap<String, Option<(Value, Value)>> = BTreeMap::new();
    for row in rows {
        let Ok(doc) = RawDoc::from_bytes(&row.doc) else { return (min, max) };
        for (name, raw) in doc.iter() {
            if min.get(name).is_some() {
                continue;
            }
            let value = Value::from(raw);
            if matches!(value, Value::Null) {
                continue;
            }
            let bounds = match fields.remove(name) {
                None => widen((value.clone(), value.clone()), value),
                Some(known) => known.and_then(|known| widen(known, value)),
            };
            fields.insert(name.to_owned(), bounds);
        }
    }
    fields.into_iter().fold((min, max), |(min, max), (name, bounds)| match bounds {
        Some((lo, hi)) => (min.with(name.as_str(), lo), max.with(name.as_str(), hi)),
        None => (min, max),
    })
}

/// What the manifest entry of a file says of its content, which a read checks before it trusts the file's rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Expected {
    /// The rows of the file.
    pub rows: u64,
    /// The checksum of its documents ([`checksum`]).
    pub checksum: u64,
}

/// The keys and stored documents of a file (columns `_key` and `_doc` only), in key order: what an MQL read of a
/// released window takes (025 T157). Every page read is checked by its CRC, and the whole file by the checksum of
/// its documents and its rows against its own metadata and its manifest entry (`expected`) before any row is
/// given: a file whose pages read but whose documents are not the ones written (a page header that lost its CRC, a
/// footer that dropped a row group) fails instead of giving fewer or other rows.
///
/// # Errors
///
/// [`ArchiveError::File`] when the file or a page does not read, a row has no key or no document, or the file's
/// rows are not the entry's; [`ArchiveError::Checksum`] when its documents are not the ones written.
pub fn key_rows(bytes: &[u8], expected: Expected) -> Result<Vec<(Vec<u8>, Vec<u8>)>, ArchiveError> {
    let builder = ParquetRecordBatchReaderBuilder::try_new(Bytes::from(bytes.to_vec()))
        .map_err(file_error)?;
    let stored = stored_checksum(builder.metadata().file_metadata().key_value_metadata())?;
    let names = [KEY_COLUMN, DOC_COLUMN];
    let schema = builder.parquet_schema();
    let roots: Vec<usize> = (0..schema.root_schema().get_fields().len())
        .filter(|&i| names.contains(&schema.root_schema().get_fields()[i].name()))
        .collect();
    let mask = teseladb_parquet::format::arrow::ProjectionMask::roots(schema, roots);
    let mut rows = Vec::new();
    let mut hasher = teseladb_hash::Xxh64::new(0);
    for batch in builder.with_projection(mask).build().map_err(file_error)? {
        let batch = batch.map_err(file_error)?;
        let column = |name: &str| {
            batch
                .column_by_name(name)
                .and_then(|c| c.as_any().downcast_ref::<BinaryArray>().cloned())
                .ok_or_else(|| file_error(format!("the file has no column {name}")))
        };
        let (keys, docs) = (column(KEY_COLUMN)?, column(DOC_COLUMN)?);
        for (key, doc) in keys.iter().zip(docs.iter()) {
            let (Some(key), Some(doc)) = (key, doc) else {
                return Err(file_error("a row without its key or its document"));
            };
            hasher.update(&(doc.len() as u32).to_le_bytes());
            hasher.update(doc);
            rows.push((key.to_vec(), doc.to_vec()));
        }
    }
    if rows.len() as u64 != expected.rows {
        return Err(file_error(format!(
            "the file holds {} rows, its manifest entry {}",
            rows.len(),
            expected.rows
        )));
    }
    let found = hasher.finish();
    if found != stored || found != expected.checksum {
        return Err(ArchiveError::Checksum { expected: expected.checksum, found });
    }
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(rows)
}

/// The checksum a file's metadata holds ([`META_CHECKSUM`]).
pub(crate) fn stored_checksum(metadata: Option<&Vec<KeyValue>>) -> Result<u64, ArchiveError> {
    metadata
        .and_then(|kv| kv.iter().find(|kv| kv.key == META_CHECKSUM))
        .and_then(|kv| kv.value.as_deref())
        .and_then(|v| v.parse::<u64>().ok())
        .ok_or_else(|| file_error("the file has no checksum"))
}

/// Whether the file of `len` bytes may hold the row of key `key`, as the Bloom filters of its `_key` column say
/// (025 FR-064, contracts/archive.md: «una lectura por `_id` … los ficheros liberados cuyo filtro de Bloom lo
/// admite»): a read by `_id` that finds no local document asks this before it reads a file whole. It reads only the
/// footer and the filters, each range through `fetch`. A file without such a filter (written before it had one) may
/// hold any key.
///
/// # Errors
///
/// [`ArchiveError::File`] when the footer or a filter does not read, and `fetch`'s errors.
pub fn may_hold_key(
    len: u64,
    key: &[u8],
    fetch: &mut dyn FnMut(std::ops::Range<u64>) -> Result<Vec<u8>, ArchiveError>,
) -> Result<bool, ArchiveError> {
    use teseladb_parquet::reader::{Reader, Step};
    let mut reader = Reader::new(len);
    let metadata = loop {
        match reader.metadata().map_err(file_error)? {
            Step::Ready(metadata) => break metadata,
            Step::Need(ranges) => feed(&mut reader, ranges, fetch)?,
        }
    };
    let schema = metadata.file_metadata().schema_descr();
    let Some(column) = (0..schema.num_columns()).find(|&i| schema.column(i).name() == KEY_COLUMN)
    else {
        return Ok(true);
    };
    for row_group in 0..metadata.num_row_groups() {
        let found = loop {
            match reader.may_contain(row_group, column, key).map_err(file_error)? {
                Step::Ready(found) => break found,
                Step::Need(ranges) => feed(&mut reader, ranges, fetch)?,
            }
        };
        if found {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Reads `ranges` of the file through `fetch` and pushes them to `reader`.
fn feed(
    reader: &mut teseladb_parquet::reader::Reader,
    ranges: Vec<std::ops::Range<u64>>,
    fetch: &mut dyn FnMut(std::ops::Range<u64>) -> Result<Vec<u8>, ArchiveError>,
) -> Result<(), ArchiveError> {
    let data = ranges
        .iter()
        .map(|r| fetch(r.clone()).map(Bytes::from))
        .collect::<Result<Vec<_>, ArchiveError>>()?;
    reader.push(ranges, data).map_err(file_error)
}

/// Reads a whole file again and checks it: every page by its CRC, the checksum of its documents against its
/// metadata and against `expected` (the job's, before the manifest entry). Gives its rows.
pub fn check_file(bytes: &[u8], expected: u64) -> Result<u64, ArchiveError> {
    let builder = ParquetRecordBatchReaderBuilder::try_new(Bytes::from(bytes.to_vec()))
        .map_err(file_error)?;
    let stored = stored_checksum(builder.metadata().file_metadata().key_value_metadata())?;
    let mut hasher = teseladb_hash::Xxh64::new(0);
    let mut rows = 0_u64;
    for batch in builder.build().map_err(file_error)? {
        let batch = batch.map_err(file_error)?;
        let docs = batch
            .column_by_name(DOC_COLUMN)
            .and_then(|c| c.as_any().downcast_ref::<BinaryArray>())
            .ok_or_else(|| file_error("the file has no documents"))?;
        for doc in docs.iter().flatten() {
            hasher.update(&(doc.len() as u32).to_le_bytes());
            hasher.update(doc);
        }
        rows += batch.num_rows() as u64;
    }
    let found = hasher.finish();
    if found != stored || found != expected {
        return Err(ArchiveError::Checksum { expected, found });
    }
    Ok(rows)
}
