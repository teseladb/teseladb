//! The source of the rows of a table (025 FR-018, FR-021, FR-030, data-model.md §6).
//!
//! A table is read by the path of the aggregations: the published view of each range and the scan that hands over
//! a data block as its column block (010 FR-033). The node runs that scan; this module says what it asks for and
//! turns what it gives into batches:
//!
//! - [`scan_request`]: the fields the statement uses (the projection and the filter's), the limit, whether column
//!   blocks can serve them, and the part of the filter that means the same for documents, as a query filter that
//!   the scan evaluates on the stored bytes and whose zone maps rule out blocks (010 FR-027, 004 FR-039). A view is
//!   read by its pipeline and a time series by its measurements, both as whole documents.
//! - [`BatchDecoder`]: a column block becomes arrays cell by cell, without reading its documents; a document is
//!   read against the schema. A value that does not fit its column is NULL and counts in
//!   [`BatchDecoder::mismatches`] (`teseladb_sql_schema_mismatches_total`). `_id` and `_doc` are always columns.
//!
//! The filter on the bytes only rules out documents SQL would rule out too: the table answers `Inexact` for it and
//! the plan applies the filter again with SQL's comparison.

use std::fmt;
use std::rc::Rc;

use teseladb_bson::{Document, RawDoc, RawValue, Value};
use teseladb_columns::array::{
    ArrayRef, BinaryBuilder, BooleanArray, Decimal128Array, FixedSizeBinaryArray, Float64Array,
    Int64Array, ListArray, RecordBatch, RecordBatchOptions, StringBuilder, StructArray,
    TimestampMillisecondArray, new_null_array,
};
use teseladb_columns::buffer::{NullBuffer, OffsetBuffer, ScalarBuffer};
use teseladb_columns::datatypes::{DataType, FieldRef, Schema, SchemaRef};
use teseladb_keys::columns::ColumnsView;
use teseladb_sqlplan::common::{Result as PlanResult, ScalarValue};
use teseladb_sqlplan::expr::{Expr, Operator, TableProviderFilterPushDown, TableSource, TableType};

use crate::catalog::TableName;
use crate::schema::DOC_COLUMN;

/// What a table reads.
#[derive(Debug, Clone, PartialEq)]
pub enum TableKind {
    /// A collection: its documents.
    Collection,
    /// A view: the documents its pipeline gives over the collection it is on.
    View {
        /// The collection or view it is on.
        on: String,
        /// Its pipeline.
        pipeline: Vec<Document>,
    },
    /// A time series collection: its measurements, unpacked from their buckets.
    TimeSeries {
        /// The field with each measurement's time.
        time_field: String,
        /// The field with the metadata of the series, if it has one.
        meta_field: Option<String>,
    },
}

/// The table of a collection, a view or a time series, with the schema of its catalogue record.
#[derive(Debug)]
pub struct CollectionSource {
    table: TableName,
    schema: SchemaRef,
    kind: TableKind,
}

impl CollectionSource {
    /// The table `table`, read with `schema` (`_id` first, `_doc` last).
    pub fn new(table: TableName, schema: SchemaRef, kind: TableKind) -> Self {
        Self { table, schema, kind }
    }

    /// The table's name.
    pub fn table(&self) -> &TableName {
        &self.table
    }

    /// What the table reads.
    pub fn kind(&self) -> &TableKind {
        &self.kind
    }
}

impl TableSource for CollectionSource {
    fn schema(&self) -> SchemaRef {
        Rc::clone(&self.schema)
    }

    fn table_type(&self) -> TableType {
        match self.kind {
            TableKind::View { .. } => TableType::View,
            TableKind::Collection | TableKind::TimeSeries { .. } => TableType::Base,
        }
    }

    fn supports_filters_pushdown(
        &self,
        filters: &[&Expr],
    ) -> PlanResult<Vec<TableProviderFilterPushDown>> {
        Ok(filters
            .iter()
            .map(|filter| match prefilter_of(&self.schema, filter) {
                Some(_) => TableProviderFilterPushDown::Inexact,
                None => TableProviderFilterPushDown::Unsupported,
            })
            .collect())
    }
}

/// What a scan of a table is asked for.
#[derive(Debug, Clone, PartialEq)]
pub struct ScanRequest {
    /// The top-level fields the statement reads: those of the projection, then those of the filter.
    pub fields: Vec<String>,
    /// Whether column blocks can give them: no whole document, no subdocument or array, a collection.
    pub columns_serve: bool,
    /// The most rows the statement needs from the scan.
    pub limit: Option<usize>,
    /// The part of the filter the scan evaluates on the stored bytes and whose zone maps rule out blocks.
    pub prefilter: Option<Document>,
    /// The pipeline of a view, which gives its documents.
    pub pipeline: Option<Vec<Document>>,
    /// The time field and the metadata field of a time series, whose buckets are unpacked.
    pub unpack: Option<(String, Option<String>)>,
}

/// What a scan of `source` is asked for, from the plan's projection (indexes into its schema; none is all), the
/// filters pushed to it and its limit.
pub fn scan_request(
    source: &CollectionSource,
    projection: Option<&[usize]>,
    filters: &[Expr],
    limit: Option<usize>,
) -> ScanRequest {
    let schema = &source.schema;
    let all: Vec<usize> = (0..schema.fields().len()).collect();
    let projected = projection.unwrap_or(&all);
    let mut fields: Vec<String> = Vec::new();
    let mut whole = false;
    let mut nested = false;
    for &index in projected {
        let field = schema.field(index);
        if field.name() == DOC_COLUMN {
            whole = true;
            continue;
        }
        nested |= matches!(field.data_type(), DataType::Struct(_) | DataType::List(_));
        push_unique(&mut fields, field.name());
    }
    let mut parts = Vec::new();
    for filter in filters {
        let mut names: Vec<&str> =
            filter.column_refs().into_iter().map(|c| c.name.as_str()).collect();
        names.sort_unstable();
        for name in names.into_iter().filter(|name| *name != DOC_COLUMN) {
            push_unique(&mut fields, name);
        }
        parts.extend(prefilter_of(schema, filter));
    }
    let prefilter = match parts.len() {
        0 => None,
        1 => parts.pop(),
        _ => Some(
            Document::new().with("$and", parts.into_iter().map(Value::from).collect::<Vec<_>>()),
        ),
    };
    let (pipeline, unpack) = match &source.kind {
        TableKind::Collection => (None, None),
        TableKind::View { pipeline, .. } => (Some(pipeline.clone()), None),
        TableKind::TimeSeries { time_field, meta_field } => {
            (None, Some((time_field.clone(), meta_field.clone())))
        }
    };
    let columns_serve = !whole && !nested && source.kind == TableKind::Collection;
    ScanRequest { fields, columns_serve, limit, prefilter, pipeline, unpack }
}

fn push_unique(fields: &mut Vec<String>, name: &str) {
    if !fields.iter().any(|known| known == name) {
        fields.push(name.to_owned());
    }
}

/// The query filter of one conjunct of the plan's filter, when it means the same for documents or lets through
/// more: a column compared with a literal that is not NULL. A text column compares numbers by their text in SQL,
/// so the filter on the bytes also lets through every value that is not a string.
fn prefilter_of(schema: &Schema, filter: &Expr) -> Option<Document> {
    let Expr::BinaryExpr(binary) = filter else { return None };
    let (column, op, literal) = match (binary.left.as_ref(), binary.right.as_ref()) {
        (Expr::Column(c), Expr::Literal(v, _)) => (c, binary.op, v),
        (Expr::Literal(v, _), Expr::Column(c)) => (c, binary.op.swap()?, v),
        _ => return None,
    };
    let operator = match op {
        Operator::Eq => "$eq",
        Operator::NotEq => "$ne",
        Operator::Lt => "$lt",
        Operator::LtEq => "$lte",
        Operator::Gt => "$gt",
        Operator::GtEq => "$gte",
        _ => return None,
    };
    // `$ne` lets through the documents without the field, which SQL leaves out: still more, never fewer.
    let field = schema.field_with_name(&column.name).ok()?;
    if field.name() == DOC_COLUMN {
        return None;
    }
    let value = bson_of(literal)?;
    let condition =
        Document::new().with(column.name.as_str(), Document::new().with(operator, value));
    if *field.data_type() != DataType::Utf8 {
        return Some(condition);
    }
    let not_text = Document::new().with(
        column.name.as_str(),
        Document::new().with("$not", Document::new().with("$type", "string")),
    );
    Some(Document::new().with("$or", vec![Value::from(condition), Value::from(not_text)]))
}

/// The BSON value of a literal of the plan, when it has one with the same order.
fn bson_of(literal: &ScalarValue) -> Option<Value> {
    Some(match literal {
        ScalarValue::Boolean(Some(v)) => Value::Boolean(*v),
        ScalarValue::Int8(Some(v)) => Value::Int64(i64::from(*v)),
        ScalarValue::Int16(Some(v)) => Value::Int64(i64::from(*v)),
        ScalarValue::Int32(Some(v)) => Value::Int64(i64::from(*v)),
        ScalarValue::Int64(Some(v)) => Value::Int64(*v),
        ScalarValue::Float64(Some(v)) => Value::Double(*v),
        ScalarValue::Utf8(Some(v))
        | ScalarValue::Utf8View(Some(v))
        | ScalarValue::LargeUtf8(Some(v)) => Value::String(v.clone()),
        ScalarValue::TimestampMillisecond(Some(v), _) => Value::DateTime(*v),
        ScalarValue::FixedSizeBinary(12, Some(v)) => Value::ObjectId(v.as_slice().try_into().ok()?),
        _ => return None,
    })
}

/// Why a piece of a scan cannot become a batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceError {
    /// A column block was given for a projection with `_doc`: the scan should have read documents.
    WholeDocument,
    /// A document's bytes are not BSON.
    BadDocument,
    /// The arrays do not make a batch of the schema.
    Batch(String),
}

impl fmt::Display for SourceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WholeDocument => write!(f, "a column block has no whole document"),
            Self::BadDocument => write!(f, "a stored document is not BSON"),
            Self::Batch(why) => write!(f, "the rows do not make a batch: {why}"),
        }
    }
}

impl std::error::Error for SourceError {}

/// The values of one column gathered for a batch.
#[derive(Debug)]
enum Values {
    Int64(Vec<Option<i64>>),
    Float64(Vec<Option<f64>>),
    /// Texts, appended to one buffer.
    Utf8(StringBuilder),
    Boolean(Vec<Option<bool>>),
    Timestamp(Vec<Option<i64>>),
    ObjectId(Vec<Option<[u8; 12]>>),
    /// Binaries, appended to one buffer.
    Binary(BinaryBuilder),
    Decimal(Vec<Option<i128>>),
    /// A subdocument or an array, kept as the bytes of a one-field document until the batch is made.
    Nested(Vec<Option<Vec<u8>>>),
    /// The whole document, its bytes appended to one buffer.
    Doc(BinaryBuilder),
}

/// Turns the pieces of a scan into a batch of the projected columns.
#[derive(Debug)]
pub struct BatchDecoder {
    schema: SchemaRef,
    columns: Vec<Values>,
    rows: usize,
    mismatches: u64,
}

impl BatchDecoder {
    /// A decoder of the columns `projection` (indexes into `schema`; none is all of them).
    pub fn new(schema: SchemaRef, projection: Option<&[usize]>) -> Self {
        let schema = match projection {
            Some(indexes) => Rc::new(Schema::new(
                indexes.iter().map(|&i| schema.field(i).clone()).collect::<Vec<_>>(),
            )),
            None => schema,
        };
        let columns = schema.fields().iter().map(values_for).collect();
        Self { schema, columns, rows: 0, mismatches: 0 }
    }

    /// The values that did not fit their column so far.
    pub fn mismatches(&self) -> u64 {
        self.mismatches
    }

    /// The rows gathered so far.
    pub fn rows(&self) -> usize {
        self.rows
    }

    /// Adds a stored document, read against the schema.
    pub fn push_row(&mut self, document: &[u8]) -> Result<(), SourceError> {
        let doc = RawDoc::from_bytes(document).map_err(|_| SourceError::BadDocument)?;
        for (field, values) in self.schema.fields().iter().zip(self.columns.iter_mut()) {
            if let Values::Doc(docs) = values {
                docs.append_value(document);
                continue;
            }
            let fits = push_value(values, field.data_type(), doc.get(field.name()));
            self.mismatches += u64::from(!fits);
        }
        self.rows += 1;
        Ok(())
    }

    /// Adds the documents of a column block, cell by cell, without reading the documents.
    pub fn push_columns(&mut self, view: &ColumnsView<'_>) -> Result<(), SourceError> {
        if self.columns.iter().any(|values| matches!(values, Values::Doc(_))) {
            return Err(SourceError::WholeDocument);
        }
        for (field, values) in self.schema.fields().iter().zip(self.columns.iter_mut()) {
            match view.cells(field.name()) {
                Some(cells) => {
                    for cell in cells {
                        let fits = push_value(values, field.data_type(), cell);
                        self.mismatches += u64::from(!fits);
                    }
                }
                None => (0..view.docs()).for_each(|_| {
                    push_value(values, field.data_type(), None);
                }),
            }
        }
        self.rows += view.docs();
        Ok(())
    }

    /// The batch of the rows gathered; the decoder starts again empty.
    pub fn finish(&mut self) -> Result<RecordBatch, SourceError> {
        let fields: Vec<FieldRef> = self.schema.fields().iter().cloned().collect();
        let mut arrays = Vec::with_capacity(fields.len());
        for (field, values) in fields.iter().zip(self.columns.iter_mut()) {
            let taken = std::mem::replace(values, values_for(field));
            arrays.push(array_of(field.data_type(), taken, &mut self.mismatches)?);
        }
        let options = RecordBatchOptions::new().with_row_count(Some(self.rows));
        self.rows = 0;
        RecordBatch::try_new_with_options(Rc::clone(&self.schema), arrays, &options)
            .map_err(|e| SourceError::Batch(e.to_string()))
    }
}

fn values_for(field: &FieldRef) -> Values {
    if field.name() == DOC_COLUMN {
        return Values::Doc(BinaryBuilder::new());
    }
    match field.data_type() {
        DataType::Int64 => Values::Int64(Vec::new()),
        DataType::Float64 => Values::Float64(Vec::new()),
        DataType::Boolean => Values::Boolean(Vec::new()),
        DataType::Timestamp(_, _) => Values::Timestamp(Vec::new()),
        DataType::FixedSizeBinary(_) => Values::ObjectId(Vec::new()),
        DataType::Binary => Values::Binary(BinaryBuilder::new()),
        DataType::Decimal128(_, _) => Values::Decimal(Vec::new()),
        DataType::Struct(_) | DataType::List(_) => Values::Nested(Vec::new()),
        _ => Values::Utf8(StringBuilder::new()),
    }
}

/// Adds a value to its column; whether it fit. A missing field and a null are NULL and fit.
fn push_value(values: &mut Values, data_type: &DataType, value: Option<RawValue<'_>>) -> bool {
    let value = match value {
        None | Some(RawValue::Null | RawValue::Undefined) => None,
        Some(value) => Some(value),
    };
    let present = value.is_some();
    match (values, value) {
        (Values::Doc(_), _) => true,
        (Values::Int64(v), value) => push(v, value.and_then(int64_of), present),
        (Values::Float64(v), value) => push(v, value.and_then(float64_of), present),
        (Values::Utf8(v), value) => push_text(v, value),
        (Values::Boolean(v), value) => push(v, value.and_then(|x| matches_bool(&x)), present),
        (Values::Timestamp(v), value) => push(v, value.and_then(|x| date_of(&x)), present),
        (Values::ObjectId(v), value) => push(v, value.and_then(|x| object_id_of(&x)), present),
        (Values::Binary(v), value) => match value {
            Some(RawValue::Binary { bytes, .. }) => {
                v.append_value(bytes);
                true
            }
            other => {
                v.append_null();
                other.is_none()
            }
        },
        (Values::Decimal(v), value) => {
            let DataType::Decimal128(_, scale) = data_type else { return false };
            push(v, value.and_then(|x| decimal_of(&x, *scale)), present)
        }
        (Values::Nested(v), value) => {
            push(v, value.and_then(|x| nested_of(&x, data_type)), present)
        }
    }
}

/// Pushes a converted value; whether a present value converted.
fn push<T>(values: &mut Vec<Option<T>>, converted: Option<T>, present: bool) -> bool {
    let fits = converted.is_some() || !present;
    values.push(converted);
    fits
}

fn int64_of(value: RawValue<'_>) -> Option<i64> {
    match value {
        RawValue::Int32(v) => Some(i64::from(v)),
        RawValue::Int64(v) => Some(v),
        _ => None,
    }
}

fn float64_of(value: RawValue<'_>) -> Option<f64> {
    match value {
        RawValue::Double(v) => Some(v),
        RawValue::Int32(v) => Some(f64::from(v)),
        RawValue::Int64(v) => Some(v as f64),
        _ => None,
    }
}

/// Appends a text, or the text of a number, to a text column; whether a present value fit.
fn push_text(texts: &mut StringBuilder, value: Option<RawValue<'_>>) -> bool {
    match value {
        Some(RawValue::String(v)) => texts.append_value(v),
        Some(RawValue::Int32(v)) => texts.append_value(v.to_string()),
        Some(RawValue::Int64(v)) => texts.append_value(v.to_string()),
        Some(RawValue::Double(v)) => texts.append_value(v.to_string()),
        Some(RawValue::Decimal128(v)) => texts.append_value(v.to_string()),
        other => {
            texts.append_null();
            return other.is_none();
        }
    }
    true
}

fn matches_bool(value: &RawValue<'_>) -> Option<bool> {
    match value {
        RawValue::Boolean(v) => Some(*v),
        _ => None,
    }
}

fn date_of(value: &RawValue<'_>) -> Option<i64> {
    match value {
        RawValue::DateTime(v) => Some(*v),
        _ => None,
    }
}

fn object_id_of(value: &RawValue<'_>) -> Option<[u8; 12]> {
    match value {
        RawValue::ObjectId(v) => Some(*v),
        _ => None,
    }
}

fn decimal_of(value: &RawValue<'_>, scale: i8) -> Option<i128> {
    match value {
        RawValue::Decimal128(v) => scaled(&v.to_string(), scale),
        RawValue::Int32(v) => scaled(&v.to_string(), scale),
        RawValue::Int64(v) => scaled(&v.to_string(), scale),
        _ => None,
    }
}

/// The digits of a decimal text at `scale`: `None` when it has more decimal places than the scale (a value that
/// does not fit), is not finite or is too large.
fn scaled(text: &str, scale: i8) -> Option<i128> {
    let (mantissa, exponent) = match text.find(['E', 'e']) {
        Some(at) => (&text[..at], text[at + 1..].parse::<i32>().ok()?),
        None => (text, 0),
    };
    let (negative, digits) = match mantissa.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, mantissa.strip_prefix('+').unwrap_or(mantissa)),
    };
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    if whole.is_empty() && fraction.is_empty()
        || !(whole.chars().chain(fraction.chars()).all(|c| c.is_ascii_digit()))
    {
        return None;
    }
    let mut value: i128 = 0;
    for c in whole.chars().chain(fraction.chars()) {
        value = value.checked_mul(10)?.checked_add(i128::from(c as u8 - b'0'))?;
    }
    // The value is `value · 10^(exponent − fraction digits)`; at the scale, `· 10^shift`.
    let shift = i32::from(scale) + exponent - i32::try_from(fraction.len()).ok()?;
    let value = if shift >= 0 {
        value.checked_mul(10_i128.checked_pow(u32::try_from(shift).ok()?)?)?
    } else {
        let divisor = 10_i128.checked_pow(u32::try_from(-shift).ok()?)?;
        (value % divisor == 0).then_some(value / divisor)?
    };
    Some(if negative { -value } else { value })
}

/// A subdocument for a `Struct` column or an array for a `List`, kept as a one-field document.
fn nested_of(value: &RawValue<'_>, data_type: &DataType) -> Option<Vec<u8>> {
    let bytes = match (value, data_type) {
        (RawValue::Document(doc), DataType::Struct(_)) => doc.as_bytes(),
        (RawValue::Array(array), DataType::List(_)) => array.as_doc().as_bytes(),
        _ => return None,
    };
    Some(bytes.to_vec())
}

/// The array of a column's values.
fn array_of(
    data_type: &DataType,
    values: Values,
    mismatches: &mut u64,
) -> Result<ArrayRef, SourceError> {
    let batch = |e: teseladb_columns::error::ArrowError| SourceError::Batch(e.to_string());
    Ok(match values {
        Values::Int64(v) => Rc::new(Int64Array::from(v)),
        Values::Float64(v) => Rc::new(Float64Array::from(v)),
        Values::Utf8(mut v) => Rc::new(v.finish()),
        Values::Boolean(v) => Rc::new(BooleanArray::from(v)),
        Values::Timestamp(v) => {
            let zone = match data_type {
                DataType::Timestamp(_, zone) => zone.clone(),
                _ => None,
            };
            let array = TimestampMillisecondArray::from(v);
            Rc::new(match zone {
                Some(zone) => array.with_timezone(zone),
                None => array,
            })
        }
        Values::ObjectId(v) => {
            let size = match data_type {
                DataType::FixedSizeBinary(size) => *size,
                _ => 12,
            };
            let array = FixedSizeBinaryArray::try_from_sparse_iter_with_size(v.into_iter(), size);
            Rc::new(array.map_err(batch)?)
        }
        Values::Binary(mut v) | Values::Doc(mut v) => Rc::new(v.finish()),
        Values::Decimal(v) => {
            let DataType::Decimal128(precision, scale) = data_type else {
                return Err(SourceError::Batch(format!("{data_type} is not a decimal")));
            };
            Rc::new(
                Decimal128Array::from(v)
                    .with_precision_and_scale(*precision, *scale)
                    .map_err(batch)?,
            )
        }
        Values::Nested(v) => {
            let docs: Vec<Option<RawDoc<'_>>> = v
                .iter()
                .map(|bytes| bytes.as_deref().and_then(|b| RawDoc::from_bytes(b).ok()))
                .collect();
            nested_array(data_type, &docs, mismatches)?
        }
    })
}

/// The array of subdocuments (a `Struct`) or of arrays (a `List`, each given as the document BSON stores it).
fn nested_array(
    data_type: &DataType,
    docs: &[Option<RawDoc<'_>>],
    mismatches: &mut u64,
) -> Result<ArrayRef, SourceError> {
    match data_type {
        DataType::Struct(fields) => {
            let mut children = Vec::with_capacity(fields.len());
            for field in fields.iter() {
                let mut values = values_for(field);
                for doc in docs {
                    let fits = push_value(
                        &mut values,
                        field.data_type(),
                        doc.and_then(|d| d.get(field.name())),
                    );
                    *mismatches += u64::from(!fits);
                }
                children.push(array_of(field.data_type(), values, mismatches)?);
            }
            let nulls = NullBuffer::from(docs.iter().map(Option::is_some).collect::<Vec<_>>());
            let array = StructArray::try_new(fields.clone(), children, Some(nulls))
                .map_err(|e| SourceError::Batch(e.to_string()))?;
            Ok(Rc::new(array))
        }
        DataType::List(element) => {
            let mut values = values_for(element);
            let mut offsets = vec![0_i32];
            let mut count = 0_i32;
            for doc in docs {
                for (_, value) in doc.iter().flat_map(|d| d.iter()) {
                    let fits = push_value(&mut values, element.data_type(), Some(value));
                    *mismatches += u64::from(!fits);
                    count += 1;
                }
                offsets.push(count);
            }
            let child = array_of(element.data_type(), values, mismatches)?;
            let nulls = NullBuffer::from(docs.iter().map(Option::is_some).collect::<Vec<_>>());
            let offsets = OffsetBuffer::new(ScalarBuffer::from(offsets));
            let array = ListArray::try_new(Rc::clone(element), offsets, child, Some(nulls))
                .map_err(|e| SourceError::Batch(e.to_string()))?;
            Ok(Rc::new(array))
        }
        other => Ok(new_null_array(other, docs.len())),
    }
}
