//! The search of a vector index a scan reads by (026 FR-053): the physical form of the logical `VectorSearch`. On each
//! range the reader gives the `k` rows the index finds nearest to the query among those that meet the prefilter, out of
//! `candidates` candidates; the order and the limit above the scan rank what every range gives by the exact distance.

use std::fmt;
use std::rc::Rc;

use teseladb_columns::array::{Array, AsArray, as_fixed_size_list_array, as_list_array};
use teseladb_columns::compute::cast;
use teseladb_columns::datatypes::{DataType, Float32Type};
use teseladb_sqlplan::common::{Result, ScalarValue, SqlError};
use teseladb_sqlplan::expr::logical_plan::vector_search::VectorSimilarity;

use crate::physical_expr::PhysicalExpr;

/// The search of a vector index by a scan, over the columns of the scan ([`super::ScanSpec::schema`]).
#[derive(Debug, Clone)]
pub struct VectorScan {
    /// The index's name.
    pub index: String,
    /// The column of the vectors, by its name in the scan.
    pub column: String,
    /// The index's similarity.
    pub similarity: VectorSimilarity,
    /// The query vector.
    pub query: Vec<f32>,
    /// The rows each range gives.
    pub k: usize,
    /// The candidates of each range's search.
    pub candidates: usize,
    /// Whether the index compares every vector.
    pub exact: bool,
    /// The distance of a row to the query, the key of the order above: what an exact search ranks by.
    pub distance: Rc<dyn PhysicalExpr>,
    /// The conditions every row given meets.
    pub prefilter: Vec<Rc<dyn PhysicalExpr>>,
}

impl fmt::Display for VectorScan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "vector {} on {} {} top {} of {} candidates per range",
            self.index,
            self.column,
            self.similarity.name(),
            self.k,
            self.candidates
        )?;
        if self.exact {
            write!(f, " exact")?;
        }
        if !self.prefilter.is_empty() {
            let conditions: Vec<String> = self.prefilter.iter().map(ToString::to_string).collect();
            write!(f, " prefilter {}", conditions.join(" AND "))?;
        }
        Ok(())
    }
}

/// The components of a constant vector as Float32: a `VECTOR(n)`, a `VECTOR` or an array of numbers.
///
/// # Errors
///
/// A constant that is not a list of numbers, or one with a NULL, an infinite or a NaN component.
pub fn query_vector(query: &ScalarValue) -> Result<Vec<f32>> {
    let array = query.to_array_of_size(1)?;
    let values = match array.data_type() {
        DataType::FixedSizeList(..) => as_fixed_size_list_array(array.as_ref()).value(0),
        DataType::List(_) => as_list_array(array.as_ref()).value(0),
        other => return Err(SqlError::Plan(format!("a query vector of type {other}"))),
    };
    let floats = cast(values.as_ref(), &DataType::Float32)?;
    let floats = floats.as_primitive::<Float32Type>();
    if floats.null_count() > 0 || floats.values().iter().any(|v| !v.is_finite()) {
        return Err(SqlError::Plan("a query vector's components are finite numbers".into()));
    }
    Ok(floats.values().to_vec())
}
