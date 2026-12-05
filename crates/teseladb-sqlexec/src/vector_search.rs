//! The search of a vector index by the fragments of a plan (026 FR-053).
//!
//! A fragment whose scan searches a vector index ([`FragmentSpec::vector`]) reads its range through the index instead
//! of reading it whole: [`fragment_reader`] gives the reader of a fragment, the search of [`VectorIndexReader`] when it
//! has one. The node that holds the range searches the segments of its index at the statement's mark (026 T154); the
//! operators over the reader are the fragment's own, its top-k by the exact distance among them, and the coordinator
//! merges the top-k of every range.
//!
//! The plan does not change the result: a search that finds fewer than `k` rows with a distance completes its `k` with
//! rows of the range without one ([`without_distance`]), which the exact order puts last (`NULLS LAST`).
//!
//! [`nearest`] is the search of an index that compares every vector: the rows of a range ranked by their exact
//! distance, completed so. [`ExactSearch`] runs it over rows held in memory, as a reader of fragments that needs no
//! index.

use std::rc::Rc;

use teseladb_columns::array::{Array, ArrayRef, AsArray, UInt32Array};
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
    /// the prefilter, out of `search.candidates` candidates, and after them, when they are fewer than `search.k`, rows
    /// of the range that meet the prefilter and have no distance ([`without_distance`]).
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

/// The rows of `batches`, of `schema`, that `prefilter` keeps, as one batch, with their distance by `distance`; `None`
/// when there are none.
fn kept_with_distances(
    batches: &[RecordBatch],
    schema: &SchemaRef,
    prefilter: Option<&Rc<dyn PhysicalExpr>>,
    distance: &Rc<dyn PhysicalExpr>,
) -> Result<Option<(RecordBatch, ArrayRef)>> {
    if batches.iter().all(|batch| batch.num_rows() == 0) {
        return Ok(None);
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
    Ok(Some((kept, distances)))
}

/// The `k` rows of `batches`, of `schema`, nearest by `distance` among those `prefilter` keeps, nearest first: what an
/// index finds. A row without a distance (no vector, or one of norm zero for the cosine) is not found, as an index does
/// not find it.
///
/// # Errors
///
/// What evaluating the prefilter or the distance fails with.
pub fn ranked(
    batches: &[RecordBatch],
    schema: &SchemaRef,
    prefilter: Option<&Rc<dyn PhysicalExpr>>,
    distance: &Rc<dyn PhysicalExpr>,
    k: usize,
) -> Result<Vec<RecordBatch>> {
    if k == 0 {
        return Ok(Vec::new());
    }
    let Some((kept, distances)) = kept_with_distances(batches, schema, prefilter, distance)? else {
        return Ok(Vec::new());
    };
    let order = SortOptions { descending: false, nulls_first: false };
    let indices = sort_to_indices(distances.as_ref(), Some(order), Some(k))?;
    let found: UInt32Array =
        indices.values().iter().copied().filter(|&row| distances.is_valid(row as usize)).collect();
    Ok(vec![take_record_batch(&kept, &found)?])
}

/// At most `limit` rows of `batches`, of `schema`, that `prefilter` keeps and that have no distance by `distance`, in
/// the order they come: the rows the exact order puts after every row with a distance (`NULLS LAST`), with which the
/// search of an index completes its `k` when it finds fewer (026 FR-053).
///
/// # Errors
///
/// What evaluating the prefilter or the distance fails with.
pub fn without_distance(
    batches: &[RecordBatch],
    schema: &SchemaRef,
    prefilter: Option<&Rc<dyn PhysicalExpr>>,
    distance: &Rc<dyn PhysicalExpr>,
    limit: usize,
) -> Result<Vec<RecordBatch>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let Some((kept, distances)) = kept_with_distances(batches, schema, prefilter, distance)? else {
        return Ok(Vec::new());
    };
    let rows = (0..distances.len()).filter(|&row| distances.is_null(row)).take(limit);
    let found: UInt32Array = rows.filter_map(|row| u32::try_from(row).ok()).collect();
    Ok(vec![take_record_batch(&kept, &found)?])
}

/// The `k` rows of `batches`, of `schema`, first by `distance` among those `prefilter` keeps, as the exact order with
/// `NULLS LAST` gives them: the nearest first and, when fewer than `k` have a distance, the rows without one after
/// them in the order they come. The search of an index that compares every vector, completed as every search of an
/// index is (026 FR-053).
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
    let mut found = ranked(batches, schema, prefilter, distance, k)?;
    let short = k.saturating_sub(found.iter().map(RecordBatch::num_rows).sum());
    found.extend(without_distance(batches, schema, prefilter, distance, short)?);
    Ok(found)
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
