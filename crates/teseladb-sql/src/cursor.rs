//! The cursors of a session (025 FR-041, data-model.md §2): the rows of a result given in pieces, a `getMore`, a
//! portal's `Execute` or a page of HTTP at a time. A piece cuts a batch without copying it.

use std::collections::VecDeque;

use teseladb_columns::array::RecordBatch;
use teseladb_columns::datatypes::SchemaRef;

/// The rows of a result still to give.
#[derive(Debug)]
pub struct Cursor {
    id: i64,
    schema: SchemaRef,
    batches: VecDeque<RecordBatch>,
}

impl Cursor {
    /// The cursor `id` over `batches` of `schema`; the node gives the identifier.
    pub fn new(id: i64, schema: SchemaRef, batches: impl IntoIterator<Item = RecordBatch>) -> Self {
        let batches = batches.into_iter().filter(|batch| batch.num_rows() > 0).collect();
        Self { id, schema, batches }
    }

    /// Its identifier.
    pub fn id(&self) -> i64 {
        self.id
    }

    /// The schema of its rows.
    pub fn schema(&self) -> &SchemaRef {
        &self.schema
    }

    /// Adds batches the execution gave later.
    pub fn push(&mut self, batch: RecordBatch) {
        if batch.num_rows() > 0 {
            self.batches.push_back(batch);
        }
    }

    /// The next `rows` rows at most, as pieces of its batches.
    pub fn next_rows(&mut self, rows: usize) -> Vec<RecordBatch> {
        let mut out = Vec::new();
        let mut wanted = rows;
        while wanted > 0 {
            let Some(batch) = self.batches.pop_front() else { break };
            let available = batch.num_rows();
            if available <= wanted {
                wanted -= available;
                out.push(batch);
            } else {
                out.push(batch.slice(0, wanted));
                self.batches.push_front(batch.slice(wanted, available - wanted));
                wanted = 0;
            }
        }
        out
    }

    /// Whether it has no rows left.
    pub fn is_exhausted(&self) -> bool {
        self.batches.is_empty()
    }
}
