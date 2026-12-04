//! Dynamic filters (025 FR-052, frame `SqlFilter`): the bounds of the build side of a join and the threshold of a
//! top-k reach the fragments that still read, which drop the rows outside them and pass them to their scan so it
//! can rule out blocks by their zone maps.
//!
//! The filter's bytes are a document of the node's BSON: `lo` and `hi` (inclusive bounds, either may be absent) and
//! `in` (the list of values), each a literal of the fragment specification (null, boolean, 64-bit integer, double,
//! string, bytes, or a typed value). A value is cast to the type of its column when both are numbers, both text or
//! both bytes, or of one type; a bound of another type, a NULL bound, a NaN and a bound the cast loses are left out,
//! so a filter keeps every row a join could match. A filter on a column the batch does not have keeps every row; an
//! empty `in` keeps none (the build side has no key).
//!
//! The bounds of a hash join's build side become filters at the coordinator ([`DynamicFilter::of_bounds`]). A
//! partition of a keyed stage sends the bounds of its part of the build side to the coordinator (fragment
//! [`TO_COORDINATOR`], its number in the document's `part`), which joins those of every partition
//! ([`DynamicFilter::union`]) before it sends them to the probe side's fragments.
//!
//! A fragment applies the filters it has to every batch it sends, and, where the filter's column is a column of its
//! scan ([`DynamicFilter::on_scan`]), to the rows its scan reads, whose zone maps rule out the blocks outside the
//! bounds ([`DynamicFilter::prefilter`]).

use std::cmp::Ordering;
use std::rc::Rc;

use teseladb_bson::{Document, Limits, RawDoc, Value};
use teseladb_columns::array::{Array, BooleanArray};
use teseladb_columns::compute::select::filter::filter_record_batch;
use teseladb_columns::datatypes::{DataType, Schema};
use teseladb_columns::record_batch::RecordBatch;
use teseladb_sqlexec::fragment::{ExprSpec, FragmentSpec, Literal, OrderSpec, PartialSpec};
use teseladb_sqlexec::join::{BoundsSink, KeyBounds, MOST_IN_VALUES};
use teseladb_sqlexec::physical_expr::PhysicalExpr;
use teseladb_sqlexec::physical_expr::expressions::{
    Column, Literal as LiteralExpr, binary, in_list,
};
use teseladb_sqlplan::common::{Result, ScalarValue, SqlError};
use teseladb_sqlplan::expr::Operator;
use teseladb_types::Bytes;

/// The fragment number of the `SqlFilter` frames a partition of a keyed stage sends its coordinator: no fragment of a
/// statement has it, and the node's router gives them to the statement's coordinator.
pub const TO_COORDINATOR: u32 = u32::MAX;

/// The key of a filter's document that names the partition that sends it to its coordinator.
const PART: &str = "part";

/// The dynamic filters a fragment has now, shared with the pieces it plans: a piece that is being read when a filter
/// comes takes it at its next step, so its scan rules out the blocks it has left (025 FR-052).
#[derive(Debug, Default)]
pub struct LiveFilters {
    filters: Vec<DynamicFilter>,
    /// Grows with every filter taken, so a piece sees that the set changed.
    generation: u64,
}

/// [`LiveFilters`] shared by a fragment and the pieces it reads where it runs.
pub type SharedFilters = std::rc::Rc<std::cell::RefCell<LiveFilters>>;

impl LiveFilters {
    /// The set that starts with `filters`: those a piece read away from its fragment left with.
    #[must_use]
    pub fn with(filters: &[DynamicFilter]) -> Self {
        Self { filters: filters.to_vec(), generation: 0 }
    }

    /// Takes `filter`: a top-k's threshold that tightened replaces the one before ([`DynamicFilter::supersedes`]).
    /// One looser than the threshold the set has is left out: the coordinator's top-k and that of each piece
    /// send theirs to the same set, and the tightest of them drops the most rows.
    pub fn take(&mut self, filter: DynamicFilter) {
        if self.filters.iter().any(|older| filter.supersedes(older) && filter.looser_than(older)) {
            return;
        }
        self.filters.retain(|older| !filter.supersedes(older));
        self.filters.push(filter);
        self.generation += 1;
    }

    /// The filters now.
    #[must_use]
    pub fn filters(&self) -> &[DynamicFilter] {
        &self.filters
    }

    /// How many filters it took: a piece that saw this number has every filter of the set.
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.generation
    }
}

/// Where the top-k of a piece sends its threshold (025 FR-052): into `live`, the filters of the fragment the piece
/// is read for, or of the piece alone when it is read away from its fragment. The scan of the piece takes it at
/// its next step ([`crate::sql_host`]), asks it of the cells of the column blocks it still reads and passes over
/// the blocks whose zone maps fall outside it; the pieces the fragment plans after it start with it.
#[must_use]
pub fn threshold_sink(live: &SharedFilters) -> BoundsSink {
    let live = Rc::clone(live);
    BoundsSink(Rc::new(move |bounds: &[KeyBounds]| {
        for bounds in bounds {
            if let Some(filter) = DynamicFilter::of_bounds(bounds) {
                live.borrow_mut().take(filter);
            }
        }
    }))
}

/// A dynamic filter on one column.
#[derive(Debug, Clone, PartialEq)]
pub struct DynamicFilter {
    /// The column.
    pub column: String,
    /// The least value a row may have.
    pub low: Option<Literal>,
    /// The greatest value a row may have.
    pub high: Option<Literal>,
    /// The values a row may have.
    pub values: Option<Vec<Literal>>,
}

fn bad(what: &str) -> SqlError {
    SqlError::Plan(format!("a dynamic filter with a bad {what}"))
}

fn to_value(literal: &Literal) -> Value {
    match literal {
        Literal::Null => Value::Null,
        Literal::Boolean(v) => Value::Boolean(*v),
        Literal::Int64(v) => Value::Int64(*v),
        Literal::Float64(v) => Value::Double(*v),
        Literal::Utf8(v) => Value::String(v.clone()),
        Literal::Binary(v) => Value::Binary { subtype: 0, bytes: v.clone() },
        Literal::Typed { data_type, row } => Value::Document(
            Document::new()
                .with("t", data_type.clone())
                .with("row", Value::Binary { subtype: 0, bytes: row.clone() }),
        ),
    }
}

fn from_value(value: &Value) -> Result<Literal> {
    Ok(match value {
        Value::Document(doc) => match (doc.get("t"), doc.get("row")) {
            (Some(Value::String(data_type)), Some(Value::Binary { bytes, .. })) => {
                Literal::Typed { data_type: data_type.clone(), row: bytes.clone() }
            }
            _ => return Err(bad("value")),
        },
        Value::Null => Literal::Null,
        Value::Boolean(v) => Literal::Boolean(*v),
        Value::Int32(v) => Literal::Int64(i64::from(*v)),
        Value::Int64(v) => Literal::Int64(*v),
        Value::Double(v) => Literal::Float64(*v),
        Value::String(v) => Literal::Utf8(v.clone()),
        Value::Binary { bytes, .. } => Literal::Binary(bytes.clone()),
        _ => return Err(bad("value")),
    })
}

fn scalar(literal: &Literal) -> Result<ScalarValue> {
    teseladb_sqlexec::fragment_expr::scalar_of(literal)
}

/// Whether a value of type `value` compares with a column of type `column` as the join compared the keys: one type,
/// or both numbers, both text or both bytes. Between others (a number and a text) SQL would cast the key, and a bound
/// cast to the column could leave out a row that matches.
fn comparable(column: &DataType, value: &DataType) -> bool {
    let text =
        |t: &DataType| matches!(t, DataType::Utf8 | DataType::LargeUtf8 | DataType::Utf8View);
    let bytes =
        |t: &DataType| matches!(t, DataType::Binary | DataType::LargeBinary | DataType::BinaryView);
    column == value
        || (column.is_numeric() && value.is_numeric())
        || (text(column) && text(value))
        || (bytes(column) && bytes(value))
}

/// `literal` as a value of a column of type `kind`, when it compares with it ([`comparable`]) and the cast keeps a
/// value: a NULL, a NaN, a value of another kind and a cast that fails or gives NULL are no bound. A number cast to
/// an integer column loses its fraction toward zero, which keeps every integer the bound keeps.
fn cast(literal: &Literal, kind: &DataType) -> Option<ScalarValue> {
    let value = scalar(literal).ok()?;
    let nan = matches!(value, ScalarValue::Float64(Some(v)) if v.is_nan());
    if value.is_null() || nan || !comparable(kind, &value.data_type()) {
        return None;
    }
    let cast = value.cast_to(kind).ok()?;
    (!cast.is_null()).then_some(cast)
}

impl DynamicFilter {
    /// The filter's bytes, for `SqlFilter`.
    ///
    /// # Errors
    ///
    /// When the document does not encode.
    pub fn encode(&self) -> Result<Bytes> {
        let bytes = self
            .document()
            .to_bytes()
            .map_err(|e| SqlError::Internal(format!("a dynamic filter does not encode: {e}")))?;
        Ok(Bytes::from_vec(bytes))
    }

    /// The filter on `column` in `bytes`, which come from another node.
    ///
    /// # Errors
    ///
    /// When the bytes are not a filter.
    pub fn decode(column: &str, bytes: &[u8]) -> Result<Self> {
        let raw = RawDoc::from_bytes_with(bytes, Limits::default())
            .map_err(|e| SqlError::Plan(format!("a dynamic filter is not BSON: {e}")))?;
        let doc = Document::from(raw);
        let low = doc.get("lo").map(from_value).transpose()?;
        let high = doc.get("hi").map(from_value).transpose()?;
        let values = match doc.get("in") {
            None => None,
            // No node writes more values than a join keeps (MOST_IN_VALUES): a longer list is not a filter, and
            // each of its values would become a literal of the predicate of every batch the fragment sends.
            Some(Value::Array(values)) if values.len() > MOST_IN_VALUES => return Err(bad("list")),
            Some(Value::Array(values)) => {
                Some(values.iter().map(from_value).collect::<Result<_>>()?)
            }
            Some(_) => return Err(bad("list")),
        };
        Ok(Self { column: column.to_owned(), low, high, values })
    }

    /// The predicate over `schema`, or `None` when the schema has no such column.
    ///
    /// # Errors
    ///
    /// A value that does not cast to the column's type.
    pub fn predicate(&self, schema: &Schema) -> Result<Option<Rc<dyn PhysicalExpr>>> {
        let Ok(index) = schema.index_of(&self.column) else {
            return Ok(None);
        };
        let kind = schema.field(index).data_type();
        let column: Rc<dyn PhysicalExpr> = Rc::new(Column::new(&self.column, index));
        let value = |literal: &Literal| -> Option<Rc<dyn PhysicalExpr>> {
            Some(Rc::new(LiteralExpr::new(cast(literal, kind)?)))
        };
        let mut parts: Vec<Rc<dyn PhysicalExpr>> = Vec::new();
        if let Some(low) = self.low.as_ref().and_then(value) {
            parts.push(binary(column.clone(), Operator::GtEq, low, schema)?);
        }
        if let Some(high) = self.high.as_ref().and_then(value) {
            parts.push(binary(column.clone(), Operator::LtEq, high, schema)?);
        }
        match self.values.as_deref() {
            // The build side has no key: no row has a match.
            Some([]) => {
                let none: Rc<dyn PhysicalExpr> =
                    Rc::new(LiteralExpr::new(ScalarValue::Boolean(Some(false))));
                return Ok(Some(none));
            }
            // Every value, or none: a value left out would drop the rows that match it.
            Some(values) => {
                if let Some(list) = values.iter().map(value).collect::<Option<Vec<_>>>() {
                    parts.push(in_list(column.clone(), list, &false, schema)?);
                }
            }
            None => {}
        }
        let mut parts = parts.into_iter();
        let Some(first) = parts.next() else {
            return Ok(None);
        };
        parts.try_fold(first, |all, part| binary(all, Operator::And, part, schema)).map(Some)
    }

    /// The filter of the bounds of a hash join's build side, on the probe side's column they name; `None` when no
    /// bound can travel (no literal names its type, or it is a NaN).
    #[must_use]
    pub fn of_bounds(bounds: &KeyBounds) -> Option<DynamicFilter> {
        let travels = |value: &ScalarValue| -> Option<Literal> {
            let nan = matches!(value, ScalarValue::Float64(Some(v)) if v.is_nan())
                || matches!(value, ScalarValue::Float32(Some(v)) if v.is_nan());
            if nan || value.is_null() {
                return None;
            }
            teseladb_sqlexec::fragment_expr::literal_of_value(value).ok()
        };
        let low = bounds.low.as_ref().and_then(travels);
        let high = bounds.high.as_ref().and_then(travels);
        // The values travel all or none.
        let values = bounds
            .values
            .as_ref()
            .and_then(|values| values.iter().map(travels).collect::<Option<Vec<_>>>());
        // A build side without a key that is not null has no bounds and an empty list (no probe row matches): it still
        // travels. Nothing travels when no bound and no list can.
        if low.is_none() && high.is_none() && values.is_none() {
            return None;
        }
        Some(DynamicFilter { column: bounds.column.clone(), low, high, values })
    }

    /// Whether it keeps no row: the build side it comes from has no key.
    fn keeps_none(&self) -> bool {
        self.low.is_none() && self.high.is_none() && matches!(&self.values, Some(v) if v.is_empty())
    }

    /// The filter that keeps every row this one or `other` keeps, on the same column: the partitions of a keyed stage
    /// each give the bounds of their part of the build side, and the probe side's fragments send to all of them.
    #[must_use]
    pub fn union(&self, other: &DynamicFilter) -> DynamicFilter {
        if self.keeps_none() {
            return other.clone();
        }
        if other.keeps_none() {
            return self.clone();
        }
        let pick = |a: &Option<Literal>, b: &Option<Literal>, least: bool| -> Option<Literal> {
            let (a, b) = (a.as_ref()?, b.as_ref()?);
            let order = scalar(a).ok()?.partial_cmp(&scalar(b).ok()?)?;
            let a_first = order != Ordering::Greater;
            Some(if a_first == least { a.clone() } else { b.clone() })
        };
        let values = match (&self.values, &other.values) {
            (Some(a), Some(b)) => {
                let mut all = a.clone();
                all.extend(b.iter().filter(|v| !a.contains(v)).cloned());
                (all.len() <= MOST_IN_VALUES).then_some(all)
            }
            _ => None,
        };
        DynamicFilter {
            column: self.column.clone(),
            low: pick(&self.low, &other.low, true),
            high: pick(&self.high, &other.high, false),
            values,
        }
    }

    /// Its bytes as partition `part` of a keyed stage sends them to its coordinator.
    ///
    /// # Errors
    ///
    /// When the document does not encode.
    pub fn encode_from(&self, part: u32) -> Result<Bytes> {
        let mut doc = self.document();
        doc.push(PART, Value::Int64(i64::from(part)));
        let bytes = doc
            .to_bytes()
            .map_err(|e| SqlError::Internal(format!("a dynamic filter does not encode: {e}")))?;
        Ok(Bytes::from_vec(bytes))
    }

    /// The partition that sent the filter `bytes` to its coordinator; `None` for a filter of the coordinator.
    #[must_use]
    pub fn part_of(bytes: &[u8]) -> Option<u32> {
        let raw = RawDoc::from_bytes_with(bytes, Limits::default()).ok()?;
        match Document::from(raw).get(PART) {
            Some(Value::Int64(part)) => u32::try_from(*part).ok(),
            Some(Value::Int32(part)) => u32::try_from(*part).ok(),
            _ => None,
        }
    }

    /// Whether this filter takes the place of `older` in a fragment: both are one bound on the same side of the same
    /// column, as the threshold of a top-k comes again each time it tightens (025 FR-052). Keeping only the newer one
    /// keeps the filters of a fragment few; either alone keeps every row a top-k or a join could take.
    #[must_use]
    pub fn supersedes(&self, older: &DynamicFilter) -> bool {
        let side = |f: &DynamicFilter| match (&f.low, &f.high, &f.values) {
            (Some(_), None, None) => Some(false),
            (None, Some(_), None) => Some(true),
            _ => None,
        };
        self.column == older.column && side(self).is_some() && side(self) == side(older)
    }

    /// Whether this filter, which [`DynamicFilter::supersedes`] `older`, keeps rows `older` drops: its one bound is
    /// further out. Two bounds that do not compare (of two types) are not told apart, and the newer one stands.
    #[must_use]
    pub fn looser_than(&self, older: &DynamicFilter) -> bool {
        let value =
            |bound: &Option<Literal>| bound.as_ref().and_then(|literal| scalar(literal).ok());
        let further = |new: &Option<Literal>, old: &Option<Literal>, out: Ordering| match (
            value(new),
            value(old),
        ) {
            (Some(new), Some(old)) => new.partial_cmp(&old) == Some(out),
            _ => false,
        };
        further(&self.low, &older.low, Ordering::Less)
            || further(&self.high, &older.high, Ordering::Greater)
    }

    /// The same filter on the column of `spec`'s scan whose values the fragment's column takes, when the fragment may
    /// drop the rows it rules out as soon as its scan reads them: it sends its rows as they are read (no partial
    /// half, no limit), and its column is a scan column, by name or through a projection that only names it. `None`
    /// otherwise: the filter applies to what the fragment sends.
    ///
    /// Under a partial half, a filter goes to the scan too where the rows it drops could change nothing of what the
    /// coordinator gives: on a key of the groups of a partial aggregation (a group ruled out is ruled out whole), and
    /// on the first key of a partial top-k that puts nulls last, which is where a top-k's threshold comes (a row past
    /// the coordinator's worst row enters no top-k; the coordinator sends a join's bounds only to leaves without a
    /// partial half).
    #[must_use]
    pub fn on_scan(&self, spec: &FragmentSpec) -> Option<DynamicFilter> {
        if spec.scan.limit.is_some() {
            return None;
        }
        // The column of the rows the partial half reads.
        let read = match &spec.partial {
            None => self.column.as_str(),
            Some(PartialSpec::Aggregate { group_by, .. }) => {
                match group_by.iter().find(|(name, _)| *name == self.column)? {
                    (_, ExprSpec::Column(column)) => column.as_str(),
                    _ => return None,
                }
            }
            Some(PartialSpec::TopK { order, .. }) => match order.first()? {
                OrderSpec { expr: ExprSpec::Column(column), nulls_first: false, .. }
                    if *column == self.column =>
                {
                    column.as_str()
                }
                _ => return None,
            },
        };
        let column = if spec.project.is_empty() {
            spec.scan.columns.iter().find(|c| **c == read)?
        } else {
            match spec.project.iter().find(|(name, _)| *name == read)? {
                (_, ExprSpec::Column(column)) => column,
                _ => return None,
            }
        };
        Some(DynamicFilter { column: column.clone(), ..self.clone() })
    }

    /// The query filter its bounds give the documents of a scan whose columns are `schema` (025 FR-030): the same
    /// conditions a filter of the statement with those bounds pushes to the scan, which evaluates them on the stored
    /// bytes and rules out the blocks whose zone maps fall outside them. It keeps every document whose row the filter
    /// keeps. `None` when no bound can be a query filter.
    #[must_use]
    pub fn prefilter(&self, schema: &Schema) -> Option<Document> {
        let kind = schema.field_with_name(&self.column).ok()?.data_type();
        let bound = |literal: &Option<Literal>, op: Operator| -> Option<Value> {
            let value = cast(literal.as_ref()?, kind)?;
            teseladb_sql::source::bound_prefilter(schema, &self.column, op, &value).map(Value::from)
        };
        let parts: Vec<Value> =
            [bound(&self.low, Operator::GtEq), bound(&self.high, Operator::LtEq)]
                .into_iter()
                .flatten()
                .collect();
        match parts.len() {
            0 => None,
            1 => parts.into_iter().next().and_then(|part| match part {
                Value::Document(doc) => Some(doc),
                _ => None,
            }),
            _ => Some(Document::new().with("$and", parts)),
        }
    }

    /// Adds to `cells` the conditions its bounds give the cells of the column blocks of a scan whose columns are
    /// `schema` (025 FR-030): the column at or above its low bound and at or below its high one, each when the
    /// bound is of the column's type. The documents they rule out are those [`DynamicFilter::apply`] drops, a
    /// document without a value among them, and they never become rows.
    pub fn ask_cells(&self, schema: &Schema, cells: &mut teseladb_sql::source::CellFilter) {
        let Ok(field) = schema.field_with_name(&self.column) else { return };
        let kind = field.data_type();
        for (bound, op) in [(&self.low, Operator::GtEq), (&self.high, Operator::LtEq)] {
            if let Some(value) = bound.as_ref().and_then(|literal| cast(literal, kind)) {
                cells.push(schema, &self.column, op, &value);
            }
        }
    }

    fn document(&self) -> Document {
        let mut doc = Document::new();
        if let Some(low) = &self.low {
            doc.push("lo", to_value(low));
        }
        if let Some(high) = &self.high {
            doc.push("hi", to_value(high));
        }
        if let Some(values) = &self.values {
            doc.push("in", Value::Array(values.iter().map(to_value).collect()));
        }
        doc
    }

    /// The rows of `batch` the filter keeps.
    ///
    /// # Errors
    ///
    /// When the predicate does not evaluate.
    pub fn apply(&self, batch: &RecordBatch) -> Result<RecordBatch> {
        let Some(predicate) = self.predicate(batch.schema().as_ref())? else {
            return Ok(batch.clone());
        };
        let mask = predicate.evaluate(batch)?.into_array(batch.num_rows())?;
        let mask = mask
            .as_any()
            .downcast_ref::<BooleanArray>()
            .ok_or_else(|| SqlError::Internal("a dynamic filter gave no booleans".into()))?;
        Ok(filter_record_batch(batch, mask)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_values(count: usize) -> DynamicFilter {
        let values = (0..count).map(|v| Literal::Int64(v as i64)).collect();
        DynamicFilter { column: "k".into(), low: None, high: None, values: Some(values) }
    }

    #[test]
    fn a_list_longer_than_any_node_writes_is_refused_and_the_longest_one_reads() {
        let longest = with_values(MOST_IN_VALUES);
        let bytes = longest.encode().expect("encodes");
        assert_eq!(DynamicFilter::decode("k", &bytes).expect("reads"), longest);
        let longer = with_values(MOST_IN_VALUES + 1).encode().expect("encodes");
        DynamicFilter::decode("k", &longer).expect_err("refused");
    }
}
