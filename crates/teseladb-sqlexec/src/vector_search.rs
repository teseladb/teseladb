//! The search of a vector index by the fragments of a plan (026 FR-053).
//!
//! A fragment whose scan searches a vector index ([`FragmentSpec::vector`]) reads its range through the index instead
//! of reading it whole: [`fragment_reader`] gives the reader of a fragment, the search of [`VectorIndexReader`] when it
//! has one. The node that holds the range searches the segments of its index at the statement's mark (026 T154); the
//! operators over the reader are the fragment's own, its top-k by the exact distance among them, and the coordinator
//! merges the top-k of every range.
//!
//! [`nearest`] is the search of an index that compares every vector: the rows of a range ranked by their exact
//! distance. [`ExactSearch`] runs it over rows held in memory, as a reader of fragments that needs no index.

use std::rc::Rc;

use teseladb_columns::array::{Array, AsArray, UInt32Array};
use teseladb_columns::compute::{
    concat_batches, filter_record_batch, sort_to_indices, take_record_batch,
};
use teseladb_columns::datatypes::SchemaRef;
use teseladb_columns::record_batch::RecordBatch;
use teseladb_columns::schema::SortOptions;
use teseladb_sqlplan::common::config::ConfigOptions;
use teseladb_sqlplan::common::{Result, SqlError};
use teseladb_sqlplan::expr::logical_plan::vector_search::{
    VEC_COSINE_DISTANCE, VEC_INNER_PRODUCT, VEC_L2_DISTANCE,
};

use crate::fragment::{FragmentSpec, VectorSearchSpec};
use crate::fragment_expr::{NodeFunctions, physical_of};
use crate::fragment_plan::read_schema;
use crate::operator::Operator;
use crate::physical_expr::expressions::NegativeExpr;
use crate::physical_expr::{PhysicalExpr, ScalarFunctionExpr};
use crate::physical_planner::OperatorSpec;
use crate::source::BatchSource;

/// What searches the vector index of a fragment's range: the node that holds the range.
pub trait VectorIndexReader {
    /// The rows of the range of `spec` the search `search` gives, with the columns of
    /// [`read_schema`]`(spec)`: at most `search.k`, those the index finds nearest to the query among the rows that meet
    /// the prefilter, out of `search.candidates` candidates.
    ///
    /// # Errors
    ///
    /// What searching the index fails with.
    fn search(
        &mut self,
        spec: &FragmentSpec,
        search: &VectorSearchSpec,
    ) -> Result<Box<dyn Operator>>;
}

/// The reader of the fragment `spec`: the search of its vector index by `index` when it has one, `scan` otherwise.
///
/// # Errors
///
/// What the search or the scan fails with.
pub fn fragment_reader(
    spec: &FragmentSpec,
    scan: impl FnOnce() -> Result<Box<dyn Operator>>,
    index: &mut dyn VectorIndexReader,
) -> Result<Box<dyn Operator>> {
    match &spec.vector {
        Some(search) => index.search(spec, search),
        None => scan(),
    }
}

/// The `k` rows of `batches`, of `schema`, nearest by `distance` among those `prefilter` keeps, nearest first: the
/// search of an index that compares every vector. A row without a distance (no vector, or one of norm zero for the
/// cosine) is not found, as an index does not find it.
///
/// # Errors
///
/// What evaluating the prefilter or the distance fails with.
pub fn nearest(
    batches: &[RecordBatch],
    schema: &SchemaRef,
    prefilter: Option<&Rc<dyn PhysicalExpr>>,
    distance: &Rc<dyn PhysicalExpr>,
    k: usize,
) -> Result<Vec<RecordBatch>> {
    if k == 0 || batches.iter().all(|batch| batch.num_rows() == 0) {
        return Ok(Vec::new());
    }
    let all = concat_batches(schema, batches)?;
    let kept = match prefilter {
        Some(prefilter) => {
            let mask = prefilter.evaluate(&all)?.into_array(all.num_rows())?;
            filter_record_batch(&all, mask.as_boolean())?
        }
        None => all,
    };
    let distances = distance.evaluate(&kept)?.into_array(kept.num_rows())?;
    let order = SortOptions { descending: false, nulls_first: false };
    let indices = sort_to_indices(distances.as_ref(), Some(order), Some(k))?;
    let found: UInt32Array =
        indices.values().iter().copied().filter(|&row| distances.is_valid(row as usize)).collect();
    Ok(vec![take_record_batch(&kept, &found)?])
}

/// A reader of fragments that searches no index: [`nearest`] over the rows of the range it holds. What a node reads
/// for an index that compares every vector, and what the tests read a range with.
#[derive(Debug)]
pub struct ExactSearch<'a> {
    rows: Vec<RecordBatch>,
    functions: &'a NodeFunctions,
    config: Rc<ConfigOptions>,
}

impl<'a> ExactSearch<'a> {
    /// The search over `rows`, the rows of a range with the columns of the fragment's [`read_schema`], with the
    /// functions `functions` configured by `config`.
    pub fn new(
        rows: Vec<RecordBatch>,
        functions: &'a NodeFunctions,
        config: Rc<ConfigOptions>,
    ) -> Self {
        Self { rows, functions, config }
    }
}

impl VectorIndexReader for ExactSearch<'_> {
    fn search(
        &mut self,
        spec: &FragmentSpec,
        search: &VectorSearchSpec,
    ) -> Result<Box<dyn Operator>> {
        let schema = read_schema(spec)?;
        let distance = physical_of(&search.distance, &schema, self.functions, &self.config)?;
        let prefilter = search
            .prefilter
            .as_ref()
            .map(|prefilter| physical_of(prefilter, &schema, self.functions, &self.config))
            .transpose()?;
        let k = usize::try_from(search.k)
            .map_err(|_| SqlError::Plan("a vector search with a negative k".into()))?;
        let rows = std::mem::take(&mut self.rows);
        let found = nearest(&rows, &schema, prefilter.as_ref(), &distance, k)?;
        Ok(Box::new(BatchSource::new(schema, found)))
    }
}

/// Whether `op` is an order with a limit whose first key is a vector distance: the top-k a statement computes exactly
/// when it searches no index (026 FR-058, what `EXPLAIN` says of it).
pub fn orders_by_distance(op: &OperatorSpec) -> bool {
    let OperatorSpec::Sort { exprs, fetch: Some(_) } = op else { return false };
    let Some(first) = exprs.first() else { return false };
    let named = |expr: &Rc<dyn PhysicalExpr>, names: &[&str]| {
        expr.downcast_ref::<ScalarFunctionExpr>().is_some_and(|f| names.contains(&f.name()))
    };
    match first.expr.downcast_ref::<NegativeExpr>() {
        Some(negative) => named(negative.arg(), &[VEC_INNER_PRODUCT]),
        None => named(&first.expr, &[VEC_COSINE_DISTANCE, VEC_L2_DISTANCE, VEC_INNER_PRODUCT]),
    }
}
