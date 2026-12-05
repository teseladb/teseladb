//! The source of the rows of a table (025 FR-018, FR-021, FR-030, FR-058, data-model.md §6).
//!
//! A table is read by the path of the aggregations: the published view of each range and the scan that hands over
//! a data block as its column block (010 FR-033). The node runs that scan; this module says what it asks for and
//! turns what it gives into batches:
//!
//! - [`scan_request`]: the fields the statement uses (the projection and the filter's), the limit, whether column
//!   blocks can serve them, and the part of the filter that means the same for documents, as a query filter that
//!   the scan evaluates on the stored bytes and whose zone maps rule out blocks (010 FR-027, 004 FR-039). A view is
//!   read by its pipeline and a time series by its measurements, both as whole documents. A subdocument is asked
//!   for as the nested paths of its fields when the cluster writes their columns (the piece of FR-058).
//! - [`BatchDecoder`]: a column block becomes arrays cell by cell, without reading its documents; a document is
//!   read against the schema. A value that does not fit its column is NULL and counts in
//!   [`BatchDecoder::mismatches`] (`teseladb_sql_schema_mismatches_total`). `_id` and `_doc` are always columns.
//!
//! The filter on the bytes only rules out documents SQL would rule out too: the table answers `Inexact` for it and
//! the plan applies the filter again with SQL's comparison.

pub mod bounds;
mod cells;
mod decode;
mod marks;
mod vector;

use std::rc::Rc;

pub use cells::CellFilter;
pub use decode::{BatchDecoder, SourceError};
pub use marks::Marks;
use teseladb_bson::{Document, Value};
use teseladb_columns::datatypes::{DataType, Field, Schema, SchemaRef};
use teseladb_keys::columns::{MAX_DEPTH, Pieces, path_key};
use teseladb_sqlplan::common::{Result as PlanResult, ScalarValue};
use teseladb_sqlplan::expr::logical_plan::vector_search::VectorIndex;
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
    pieces: Pieces,
    vectors: Vec<VectorIndex>,
}

impl CollectionSource {
    /// The table `table`, read with `schema` (`_id` first, `_doc` last).
    pub fn new(table: TableName, schema: SchemaRef, kind: TableKind) -> Self {
        Self { table, schema, kind, pieces: Pieces::NONE, vectors: Vec::new() }
    }

    /// The same table with the `READY` vector indexes of its collection, which an order by a distance may search
    /// (026 FR-053, [`crate::schema::index_vector_searches`]).
    #[must_use]
    pub fn with_vector_indexes(self, vectors: Vec<VectorIndex>) -> Self {
        Self { vectors, ..self }
    }

    /// The same table over blocks written with `pieces` of FR-058: those the measure let in and every node reads.
    #[must_use]
    pub fn with_pieces(self, pieces: Pieces) -> Self {
        Self { pieces, ..self }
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

    fn vector_indexes(&self) -> &[VectorIndex] {
        &self.vectors
    }
}

/// What a scan of a table is asked for.
#[derive(Debug, Clone, PartialEq)]
pub struct ScanRequest {
    /// The fields the statement reads, those of the projection then those of the filter: top-level names, and the
    /// nested paths ([`path_key`]) of the fields of a subdocument the column blocks serve.
    pub fields: Vec<String>,
    /// Whether column blocks can give them: no whole document, no array, no subdocument without its paths, a
    /// collection.
    pub columns_serve: bool,
    /// The most rows the statement needs from the scan.
    pub limit: Option<usize>,
    /// The part of the filter the scan evaluates on the stored bytes and whose zone maps rule out blocks.
    pub prefilter: Option<Document>,
    /// The conditions of the filter the scan asks of the cells of each column block it reads: the documents they
    /// rule out do not become rows.
    pub cells: CellFilter,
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
    let mut served = true;
    for &index in projected {
        served &= push_field(&mut fields, schema.field(index), source.pieces);
    }
    let mut parts = Vec::new();
    for filter in filters {
        let mut names: Vec<&str> =
            filter.column_refs().into_iter().map(|c| c.name.as_str()).collect();
        names.sort_unstable();
        for name in names {
            if let Ok(field) = schema.field_with_name(name) {
                served &= push_field(&mut fields, field, source.pieces);
            }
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
    let columns_serve = served && source.kind == TableKind::Collection;
    let mut cells = CellFilter::default();
    for filter in filters {
        if let Some((column, op, literal)) = comparison_of(filter) {
            cells.push(schema, column, op, literal);
        }
    }
    ScanRequest { fields, columns_serve, limit, prefilter, cells, pipeline, unpack }
}

/// The column, the operator and the literal of a conjunct that compares a column with a literal, the column on
/// the left.
fn comparison_of(filter: &Expr) -> Option<(&str, Operator, &ScalarValue)> {
    let Expr::BinaryExpr(binary) = filter else { return None };
    match (binary.left.as_ref(), binary.right.as_ref()) {
        (Expr::Column(c), Expr::Literal(v, _)) => Some((c.name.as_str(), binary.op, v)),
        (Expr::Literal(v, _), Expr::Column(c)) => Some((c.name.as_str(), binary.op.swap()?, v)),
        _ => None,
    }
}

/// Adds what the scan reads for `field`; whether column blocks can give it.
fn push_field(fields: &mut Vec<String>, field: &Field, pieces: Pieces) -> bool {
    if field.name() == DOC_COLUMN {
        return false;
    }
    let mut paths = Vec::new();
    if pieces.nested && leaf_paths(field, &mut vec![field.name().as_str()], &mut paths) {
        for path in paths {
            push_unique(fields, &path);
        }
        return true;
    }
    push_unique(fields, field.name());
    !matches!(
        field.data_type(),
        DataType::Struct(_) | DataType::List(_) | DataType::FixedSizeList(..)
    )
}

/// The nested paths of the leaves of `field`, reached by `steps`; whether column blocks can give them all: no array
/// below, at most [`MAX_DEPTH`] steps. A field that is not a subdocument is its own name.
pub(crate) fn leaf_paths<'a>(
    field: &'a Field,
    steps: &mut Vec<&'a str>,
    paths: &mut Vec<String>,
) -> bool {
    match field.data_type() {
        DataType::Struct(children) => {
            if steps.len() >= MAX_DEPTH {
                return false;
            }
            children.iter().all(|child| {
                steps.push(child.name());
                let served = leaf_paths(child, steps, paths);
                steps.pop();
                served
            })
        }
        // An array, and a vector (026 FR-050), are read from the documents: column blocks keep neither.
        DataType::List(_) | DataType::FixedSizeList(..) => false,
        _ => {
            paths.push(path_key(steps));
            true
        }
    }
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
    let (column, op, literal) = comparison_of(filter)?;
    condition_of(schema, column, op, literal)
}

/// The query filter of `name op literal` on the column `name` of `schema` (a dynamic filter's bound, 025 FR-052), one
/// that keeps every document whose row SQL keeps: what [`ScanRequest::prefilter`] holds for a conjunct of the plan's
/// filter. `None` when no such filter is known for the column, the operator or the literal: a NULL literal, `<>`
/// on a double, a literal that is not finite.
pub fn bound_prefilter(
    schema: &Schema,
    name: &str,
    op: Operator,
    literal: &ScalarValue,
) -> Option<Document> {
    condition_of(schema, name, op, literal)
}

/// The query filter a fragment's filter `filter` (its `FragmentSpec::filter`, over the columns of `schema`) lets
/// through at least the rows of: its conjuncts that compare a column with a literal that is not NULL, each as
/// [`bound_prefilter`] gives it, joined by `$and`; the other conjuncts are left out, so the filter keeps more, never
/// fewer (025 FR-067: what rules out the archived files and row groups a fragment would not keep a row of). `None`
/// when no conjunct can be sent.
#[must_use]
pub fn fragment_prefilter(
    schema: &Schema,
    filter: &teseladb_sqlexec::fragment::ExprSpec,
) -> Option<Document> {
    let mut parts: Vec<Value> = fragment_comparisons(filter)
        .into_iter()
        .filter_map(|(column, op, literal)| bound_prefilter(schema, column, op, &literal))
        .map(Value::from)
        .collect();
    match parts.len() {
        0 => None,
        1 => match parts.pop() {
            Some(Value::Document(d)) => Some(d),
            _ => None,
        },
        _ => Some(Document::new().with("$and", parts)),
    }
}

/// The conditions of a fragment's filter `filter`, over the columns of `schema`, that its scan asks of the cells of
/// each column block it reads ([`CellFilter`]): its conjuncts that compare a column with a literal. The fragment
/// applies its whole filter to what the scan gives.
#[must_use]
pub fn fragment_cells(
    schema: &Schema,
    filter: &teseladb_sqlexec::fragment::ExprSpec,
) -> CellFilter {
    let mut cells = CellFilter::default();
    for (column, op, literal) in fragment_comparisons(filter) {
        cells.push(schema, column, op, &literal);
    }
    cells
}

/// The conjuncts of a fragment's filter that compare a column with a literal: the column, the operator with the
/// column on its left, and the literal.
fn fragment_comparisons(
    filter: &teseladb_sqlexec::fragment::ExprSpec,
) -> Vec<(&str, Operator, ScalarValue)> {
    use teseladb_sqlexec::fragment::{ExprSpec, Literal};
    fn conjuncts<'a>(e: &'a ExprSpec, out: &mut Vec<&'a ExprSpec>) {
        match e {
            ExprSpec::Call { name, args } if name.eq_ignore_ascii_case("$and") => {
                for a in args {
                    conjuncts(a, out);
                }
            }
            other => out.push(other),
        }
    }
    let scalar = |l: &Literal| match l {
        Literal::Int64(v) => Some(ScalarValue::Int64(Some(*v))),
        Literal::Float64(v) => Some(ScalarValue::Float64(Some(*v))),
        Literal::Utf8(v) => Some(ScalarValue::Utf8(Some(v.clone()))),
        Literal::Boolean(v) => Some(ScalarValue::Boolean(Some(*v))),
        _ => None,
    };
    let operator = |name: &str| match name {
        "$=" => Some(Operator::Eq),
        "$<" => Some(Operator::Lt),
        "$<=" => Some(Operator::LtEq),
        "$>" => Some(Operator::Gt),
        "$>=" => Some(Operator::GtEq),
        _ => None,
    };
    let mut all = Vec::new();
    conjuncts(filter, &mut all);
    all.into_iter()
        .filter_map(|c| {
            let ExprSpec::Call { name, args } = c else { return None };
            let op = operator(name)?;
            match args.as_slice() {
                [ExprSpec::Column(column), ExprSpec::Literal(l)] => {
                    Some((column.as_str(), op, scalar(l)?))
                }
                [ExprSpec::Literal(l), ExprSpec::Column(column)] => {
                    Some((column.as_str(), op.swap()?, scalar(l)?))
                }
                _ => None,
            }
        })
        .collect()
}

fn condition_of(
    schema: &Schema,
    name: &str,
    op: Operator,
    literal: &ScalarValue,
) -> Option<Document> {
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
    let field = schema.field_with_name(name).ok()?;
    // A name with a dot is a path to a query filter, and one starting with `$` an operator: the filter would read
    // another field or fail, never the column.
    if field.name() == DOC_COLUMN || field.name().contains('.') || field.name().starts_with('$') {
        return None;
    }
    if *field.data_type() == DataType::Float64 {
        return double_prefilter(name, op, literal);
    }
    let value = bson_of(literal)?;
    let condition = Document::new().with(name, Document::new().with(operator, value));
    if *field.data_type() != DataType::Utf8 {
        return Some(condition);
    }
    let not_text = Document::new()
        .with(name, Document::new().with("$not", Document::new().with("$type", "string")));
    Some(Document::new().with("$or", vec![Value::from(condition), Value::from(not_text)]))
}

/// The query filter of `name op v` on a double column, one that keeps every row SQL keeps.
///
/// SQL reads a value of the column as a double (an integer or a decimal as its nearest one) and compares doubles by
/// their total order: a NaN above every number (or below, with its sign bit), -0 below 0. A query filter compares the
/// stored value by its exact worth, NaN below every number and -0 equal to 0. Rounding to the nearest double keeps
/// the order of values and every bound below is a double, so `round(n) > v` implies `n > v`, `round(n) >= v` implies
/// `n > next_down(v)`, and the same downwards; a zero bound takes both zeros; and every NaN is let through a range,
/// whichever its sign. A literal that is not finite, and `<>`, are not sent: they would rule out next to nothing.
fn double_prefilter(name: &str, op: Operator, literal: &ScalarValue) -> Option<Document> {
    let ScalarValue::Float64(Some(v)) = literal else { return None };
    let v = *v;
    if !v.is_finite() {
        return None;
    }
    let on = |ops: Document| Document::new().with(name, ops);
    let range = match op {
        Operator::Eq => {
            let between = Document::new().with("$gt", v.next_down()).with("$lt", v.next_up());
            return Some(on(between));
        }
        Operator::Gt if v == 0.0 => Document::new().with("$gte", 0.0),
        Operator::Gt => Document::new().with("$gt", v),
        Operator::GtEq => Document::new().with("$gt", v.next_down()),
        Operator::Lt if v == 0.0 => Document::new().with("$lte", 0.0),
        Operator::Lt => Document::new().with("$lt", v),
        Operator::LtEq => Document::new().with("$lt", v.next_up()),
        _ => return None,
    };
    let nan = on(Document::new().with("$eq", f64::NAN));
    Some(Document::new().with("$or", vec![Value::from(on(range)), Value::from(nan)]))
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
