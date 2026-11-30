//! The evaluation of one partition by stretches, for window functions whose frames end a bounded number of rows
//! ahead (025 FR-027, FR-051).
//!
//! It is the original's bounded window stream for an input sorted by partition: each stretch of rows joins the
//! partition's buffer, each window expression computes the values it can with what it has (`evaluate_stateful`),
//! the rows whose values every expression has are given, and the rows no later frame reaches are dropped. So a step
//! works on its own rows and on the rows its frames still see, and a partition larger than the memory of the
//! operator goes through without being held whole.

use std::rc::Rc;

use teseladb_columns::array::ArrayRef;
use teseladb_columns::compute::concat_batches;
use teseladb_columns::datatypes::SchemaRef;
use teseladb_columns::record_batch::{RecordBatch, RecordBatchOptions};
use teseladb_sqlplan::common::ordered::IndexMap;
use teseladb_sqlplan::common::{Result, SqlError};
use teseladb_sqlplan::expr::window_state::PartitionBatchState;

use crate::physical_expr::window::{
    PartitionBatches, PartitionKey, PartitionWindowAggStates, WindowEvalContext, WindowExpr,
};

/// The open partition of a window operator whose expressions all use bounded memory.
#[derive(Debug)]
pub(crate) struct PartitionStream {
    batches: PartitionBatches,
    states: Vec<PartitionWindowAggStates>,
    /// The rows given whose values are not given yet.
    unanswered: RecordBatch,
    schema: SchemaRef,
}

/// The key of the one partition a stream holds: the input is sorted, so partitions come one after the other.
fn key() -> PartitionKey {
    Vec::new()
}

impl PartitionStream {
    /// A partition with no rows yet, of an input with `input_schema`, giving `schema`.
    pub(crate) fn new(exprs: usize, input_schema: &SchemaRef, schema: SchemaRef) -> Self {
        let mut batches = IndexMap::new();
        batches.insert(key(), PartitionBatchState::new(Rc::clone(input_schema)));
        Self {
            batches,
            states: (0..exprs).map(|_| IndexMap::new()).collect(),
            unanswered: RecordBatch::new_empty(Rc::clone(input_schema)),
            schema,
        }
    }

    /// Adds `rows` to the partition, its last ones when `end`, and gives the rows whose values are now known, with
    /// their values.
    pub(crate) fn push(
        &mut self,
        exprs: &[Rc<dyn WindowExpr>],
        rows: &RecordBatch,
        end: bool,
    ) -> Result<Option<RecordBatch>> {
        let key = key();
        let partition = self
            .batches
            .get_mut(&key)
            .ok_or_else(|| SqlError::Internal("a window stream without its partition".into()))?;
        if rows.num_rows() > 0 {
            partition.extend(rows)?;
            self.unanswered = concat_batches(&self.unanswered.schema(), [&self.unanswered, rows])?;
        }
        partition.is_end = end;
        let context = WindowEvalContext::default();
        for (expr, state) in exprs.iter().zip(&mut self.states) {
            expr.evaluate_stateful(&self.batches, state, &context)?;
        }
        let out = self.answered()?;
        self.prune();
        Ok(out)
    }

    /// The rows every expression has a value for, taken out of the stream.
    fn answered(&mut self) -> Result<Option<RecordBatch>> {
        let key = key();
        let ready = self
            .states
            .iter()
            .map(|state| state.get(&key).map_or(0, |window| window.state.out_col.len()))
            .min()
            .unwrap_or(0);
        if ready == 0 {
            return Ok(None);
        }
        let mut columns: Vec<ArrayRef> =
            self.unanswered.columns().iter().map(|column| column.slice(0, ready)).collect();
        for state in &mut self.states {
            if let Some(window) = state.get_mut(&key) {
                let values = &mut window.state.out_col;
                columns.push(values.slice(0, ready));
                *values = values.slice(ready, values.len() - ready);
            }
        }
        let left = self.unanswered.num_rows() - ready;
        self.unanswered = self.unanswered.slice(ready, left);
        let options = RecordBatchOptions::new().with_row_count(Some(ready));
        Ok(Some(RecordBatch::try_new_with_options(Rc::clone(&self.schema), columns, &options)?))
    }

    /// Drops the rows of the partition's buffer that no frame reaches any more: those before the start of every
    /// expression's last frame and already computed.
    fn prune(&mut self) {
        let key = key();
        let prunable = self
            .states
            .iter()
            .map(|state| {
                state.get(&key).map_or(0, |window| {
                    window.state.window_frame_range.start.min(window.state.last_calculated_index)
                })
            })
            .min()
            .unwrap_or(0);
        if prunable == 0 {
            return;
        }
        if let Some(partition) = self.batches.get_mut(&key) {
            let rows = partition.record_batch.num_rows();
            partition.record_batch = partition.record_batch.slice(prunable, rows - prunable);
        }
        for state in &mut self.states {
            if let Some(window) = state.get_mut(&key) {
                window.state.prune_state(prunable);
            }
        }
    }
}
