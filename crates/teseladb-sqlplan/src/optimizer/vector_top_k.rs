//! The rule `vector_top_k` (026 FR-053, contracts/sql-vector.md, «Top-k por el índice»): its tests, before the rule.

use crate::common::Result;
use crate::common::tree_node::Transformed;
use crate::expr::LogicalPlan;
use crate::optimizer::optimizer::{OptimizerConfig, OptimizerRule};

#[cfg(test)]
use crate::common::ScalarValue;
#[cfg(test)]
use crate::expr::Expr;
#[cfg(test)]
use crate::expr::expr::ScalarFunction;
#[cfg(test)]
use crate::expr::logical_plan::vector_search::{
    VEC_COSINE_DISTANCE, VEC_INNER_PRODUCT, VEC_L2_DISTANCE, VectorIndex, VectorSearch,
    VectorSimilarity,
};

/// The most candidates the search of a range takes: the largest `numCandidates` of 011.
pub const MAX_CANDIDATES: usize = 10_000;

/// The candidates the search of a range takes for each row the order keeps when the session sets none.
pub const CANDIDATES_PER_ROW: usize = 10;

/// The rule.
#[derive(Debug, Default)]
pub struct VectorTopK;

impl VectorTopK {
    /// The rule.
    pub fn new() -> Self {
        Self
    }
}

impl OptimizerRule for VectorTopK {
    fn name(&self) -> &str {
        "vector_top_k"
    }

    fn rewrite(
        &self,
        plan: LogicalPlan,
        _config: &dyn OptimizerConfig,
    ) -> Result<Transformed<LogicalPlan>> {
        Ok(Transformed::no(plan))
    }
}

/// The candidates of each range's search for an order that keeps `rows` rows.
pub fn candidates_for(rows: usize, wanted: usize) -> usize {
    let asked = if wanted == 0 { rows.saturating_mul(CANDIDATES_PER_ROW) } else { wanted };
    asked.clamp(rows, MAX_CANDIDATES.max(rows))
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
