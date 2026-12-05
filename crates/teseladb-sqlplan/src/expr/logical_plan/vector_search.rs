//! The vector search of a table (026 FR-053, contracts/sql-vector.md): the node the `vector_top_k` rule puts over the
//! scan of a table when an `ORDER BY` a vector distance with a `LIMIT` can be answered by the vector index of the
//! column, and the description of a table's vector indexes that its source gives the rule.
//!
//! The node gives rows of its input, the scan: on each range, the `k` rows the index finds nearest to the query among
//! the rows that meet the prefilter, out of `candidates` candidates. The order and the limit stay above it and run
//! over what it gives, so the coordinator merges the rows of each range by their exact distance, and a reader that
//! does not search the index (one that reads the scan whole) gives the same rows, computed exactly.

use std::cmp::Ordering;
use std::fmt;
use std::rc::Rc;

use crate::common::{DFSchemaRef, Result, ScalarValue, SqlError};
use crate::expr::{Expr, LogicalPlan, UserDefinedLogicalNodeCore};

/// The name of the cosine distance function (026 FR-051).
pub const VEC_COSINE_DISTANCE: &str = "vec_cosine_distance";
/// The name of the euclidean distance function.
pub const VEC_L2_DISTANCE: &str = "vec_l2_distance";
/// The name of the inner product function: its negation orders by `dotProduct`.
pub const VEC_INNER_PRODUCT: &str = "vec_inner_product";

/// The similarity of a vector index (011 FR-006).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum VectorSimilarity {
    /// `cosine`: ordered by `vec_cosine_distance`.
    Cosine,
    /// `euclidean`: ordered by `vec_l2_distance`.
    Euclidean,
    /// `dotProduct`: ordered by `-vec_inner_product`.
    DotProduct,
}

impl VectorSimilarity {
    /// Its name in an index definition.
    pub fn name(self) -> &'static str {
        match self {
            Self::Cosine => "cosine",
            Self::Euclidean => "euclidean",
            Self::DotProduct => "dotProduct",
        }
    }

    /// The similarity of a name of an index definition.
    pub fn from_name(name: &str) -> Option<Self> {
        [Self::Cosine, Self::Euclidean, Self::DotProduct].into_iter().find(|s| s.name() == name)
    }
}

/// A vector index of a table, as its source describes it to the planner: a `READY` index only.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct VectorIndex {
    /// The index's name.
    pub name: String,
    /// The column of its vectors: the path of its `vector` field.
    pub path: String,
    /// Its similarity.
    pub similarity: VectorSimilarity,
    /// The columns of its `filter` fields, which a prefilter may name.
    pub filters: Vec<String>,
    /// Whether its search is exact (an index that compares every vector, `flat`).
    pub exact: bool,
}

/// The search of a vector index over the scan of its table (026 FR-053).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct VectorSearch {
    /// The scan of the table.
    pub input: Rc<LogicalPlan>,
    /// The index searched.
    pub index: VectorIndex,
    /// The distance of the order above, over the scan's columns: the index's column against the query.
    pub distance: Expr,
    /// The query: a constant vector.
    pub query: ScalarValue,
    /// The conditions on the index's `filter` fields that every row it gives meets, over the scan's columns.
    pub prefilter: Vec<Expr>,
    /// The rows each range gives: the limit of the order, with its offset.
    pub k: usize,
    /// The candidates of each range's search.
    pub candidates: usize,
}

impl VectorSearch {
    /// The name of the node.
    pub const NAME: &'static str = "VectorSearch";
}

impl PartialOrd for VectorSearch {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        if self == other {
            return Some(Ordering::Equal);
        }
        // Two different searches compare by their index, then by their sizes; equal ones there are not ordered.
        let key = |s: &Self| (s.index.clone(), s.k, s.candidates);
        match key(self).cmp(&key(other)) {
            Ordering::Equal => None,
            order => Some(order),
        }
    }
}

impl UserDefinedLogicalNodeCore for VectorSearch {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn inputs(&self) -> Vec<&LogicalPlan> {
        vec![self.input.as_ref()]
    }

    fn schema(&self) -> &DFSchemaRef {
        self.input.schema()
    }

    /// The distance, then the conditions of the prefilter.
    fn expressions(&self) -> Vec<Expr> {
        std::iter::once(self.distance.clone()).chain(self.prefilter.iter().cloned()).collect()
    }

    fn fmt_for_explain(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(
            f,
            "{}: index={} path={} similarity={} k={} candidates={} exact={} distance={}",
            Self::NAME,
            self.index.name,
            self.index.path,
            self.index.similarity.name(),
            self.k,
            self.candidates,
            self.index.exact,
            self.distance
        )?;
        if !self.prefilter.is_empty() {
            let conditions: Vec<String> = self.prefilter.iter().map(ToString::to_string).collect();
            write!(f, " prefilter=[{}]", conditions.join(", "))?;
        }
        Ok(())
    }

    fn with_exprs_and_inputs(&self, exprs: Vec<Expr>, inputs: Vec<LogicalPlan>) -> Result<Self> {
        let malformed =
            || SqlError::Internal("a vector search has one input and its distance".into());
        let mut exprs = exprs.into_iter();
        let [input] = <[LogicalPlan; 1]>::try_from(inputs).map_err(|_| malformed())?;
        let distance = exprs.next().ok_or_else(malformed)?;
        Ok(Self {
            input: Rc::new(input),
            index: self.index.clone(),
            distance,
            query: self.query.clone(),
            prefilter: exprs.collect(),
            k: self.k,
            candidates: self.candidates,
        })
    }
}
