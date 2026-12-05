//! The scan of a vector search (026 FR-053): the scan of the table, read on each range by the search of its vector
//! index, with the search's distance and prefilter made physical over the columns the scan reads.

use super::*;
use teseladb_sqlplan::expr::logical_plan::vector_search::VectorSearch;

use crate::error::Invariant;
use crate::physical_planner::vector::{VectorScan, query_vector};

impl Lowering<'_> {
    /// The scan of a vector search (026 FR-053): the scan of its table, read on each range by the search of the index,
    /// with its distance and its prefilter over the columns the scan reads.
    pub(super) fn vector_search(
        &self,
        search: &VectorSearch,
        ctx: &PhysicalPlanningContext,
    ) -> Result<PhysicalPlan> {
        let LogicalPlan::TableScan(scan) = search.input.as_ref() else {
            return Err(SqlError::Internal("a vector search over another node than a scan".into()));
        };
        let mut plan = self.scan(scan, ctx)?;
        let spec = scan_of_mut(&mut plan).invariant("the scan of a vector search")?;
        if spec.schema.index_of(&search.index.path).is_err() {
            return Err(SqlError::Internal(format!(
                "the scan of a vector search does not read its column {}",
                search.index.path
            )));
        }
        let df = DFSchema::try_from_qualified_schema(scan.table_name.clone(), &spec.schema)?;
        let distance = self.expr(&search.distance, &df, ctx)?;
        let prefilter = search
            .prefilter
            .iter()
            .map(|condition| self.expr(condition, &df, ctx))
            .collect::<Result<Vec<_>>>()?;
        let ranges = spec.ranges.len().max(1) as u64;
        spec.vector = Some(VectorScan {
            index: search.index.name.clone(),
            column: search.index.path.clone(),
            similarity: search.index.similarity,
            query: query_vector(&search.query)?,
            k: search.k,
            candidates: search.candidates,
            exact: search.index.exact,
            distance,
            prefilter,
        });
        // Each range gives at most its `k` rows.
        let most = (search.k as u64).saturating_mul(ranges);
        set_rows_at_most(&mut plan, most);
        Ok(plan)
    }
}

/// The scan of `plan`, a scan under a chain of single inputs.
fn scan_of_mut(plan: &mut PhysicalPlan) -> Option<&mut ScanSpec> {
    match &mut plan.op {
        OperatorSpec::Scan(scan) => Some(scan),
        _ => scan_of_mut(plan.inputs.first_mut()?),
    }
}

/// `plan` and the chain under it expecting at most `most` rows.
fn set_rows_at_most(plan: &mut PhysicalPlan, most: u64) {
    plan.rows = plan.rows.min(most);
    if let Some(input) = plan.inputs.first_mut() {
        set_rows_at_most(input, most);
    }
}
