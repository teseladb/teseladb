//! Dynamic filters (025 FR-052, frame `SqlFilter`): the bounds of the build side of a join and the threshold of a
//! top-k reach the fragments that still read, which drop the rows outside them and pass them to their scan so it
//! can rule out blocks by their zone maps.
//!
//! The filter's bytes are a document of the node's BSON: `lo` and `hi` (inclusive bounds, either may be absent) and
//! `in` (the list of values), each a literal of the fragment specification (null, boolean, 64-bit integer, double,
//! string, bytes). A value is cast to the type of its column; a filter on a column the batch does not have keeps
//! every row.

use std::rc::Rc;

use teseladb_bson::{Document, Limits, RawDoc, Value};
use teseladb_columns::array::{Array, BooleanArray};
use teseladb_columns::compute::select::filter::filter_record_batch;
use teseladb_columns::datatypes::Schema;
use teseladb_columns::record_batch::RecordBatch;
use teseladb_sqlexec::fragment::Literal;
use teseladb_sqlexec::physical_expr::PhysicalExpr;
use teseladb_sqlexec::physical_expr::expressions::{
    Column, Literal as LiteralExpr, binary, in_list,
};
use teseladb_sqlplan::common::{Result, ScalarValue, SqlError};
use teseladb_sqlplan::expr::Operator;
use teseladb_types::Bytes;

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

impl DynamicFilter {
    /// The filter's bytes, for `SqlFilter`.
    ///
    /// # Errors
    ///
    /// When the document does not encode.
    pub fn encode(&self) -> Result<Bytes> {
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
        let bytes = doc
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
        let value = |literal: &Literal| -> Result<Rc<dyn PhysicalExpr>> {
            Ok(Rc::new(LiteralExpr::new(scalar(literal)?.cast_to(kind)?)))
        };
        let mut parts: Vec<Rc<dyn PhysicalExpr>> = Vec::new();
        if let Some(low) = &self.low {
            parts.push(binary(column.clone(), Operator::GtEq, value(low)?, schema)?);
        }
        if let Some(high) = &self.high {
            parts.push(binary(column.clone(), Operator::LtEq, value(high)?, schema)?);
        }
        if let Some(values) = &self.values {
            let list = values.iter().map(value).collect::<Result<Vec<_>>>()?;
            parts.push(in_list(column.clone(), list, &false, schema)?);
        }
        let mut parts = parts.into_iter();
        let Some(first) = parts.next() else {
            return Ok(None);
        };
        parts.try_fold(first, |all, part| binary(all, Operator::And, part, schema)).map(Some)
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
