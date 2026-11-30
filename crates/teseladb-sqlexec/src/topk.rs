//! The top-k (025 FR-033): `ORDER BY ... LIMIT k` keeps only the `k` rows the limit takes.
//!
//! The algorithm is the original's: a heap of the best `k` rows so far, whose worst is at the top, compared by their
//! keys in the row format; a row of the input replaces the top when it is better. The rows stay in the batches they
//! came in, which the heap refers to; when those batches hold far more rows than the heap, the heap's rows are copied
//! into one batch and the rest is let go. The worst key of a full heap is the threshold a fragment can use to skip
//! blocks (FR-052).

use std::collections::{BTreeMap, BinaryHeap, VecDeque};
use std::rc::Rc;

use teseladb_columns::compute::interleave_record_batch;
use teseladb_columns::datatypes::SchemaRef;
use teseladb_columns::record_batch::RecordBatch;
use teseladb_columns::row::OwnedRow;
use teseladb_sqlplan::common::utils::memory::RecordBatchMemoryCounter;
use teseladb_sqlplan::common::{Result, SqlError};
use teseladb_sqlplan::physical_common::sort_expr::PhysicalSortExpr;

use crate::budget::Budget;
use crate::cut::{rows_bytes, rows_within};
use crate::error;
use crate::operator::{Batch, InputId, Inputs, Operator, StatementEnv, Step};
use crate::sort::keys::SortKeys;

const INPUT: InputId = InputId(0);
/// The batches the heap may refer to before its rows are copied into one.
const MAX_BATCHES: usize = 16;

/// A row of the heap: its key, then the order it came in, so that of two equal keys the earlier is better.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Entry {
    key: OwnedRow,
    seq: u64,
    batch: u64,
    row: usize,
}

/// The first `k` rows of its input in the order of its keys.
#[derive(Debug)]
pub struct TopK {
    keys: Rc<SortKeys>,
    schema: SchemaRef,
    k: usize,
    heap: BinaryHeap<Entry>,
    batches: BTreeMap<u64, (RecordBatch, usize)>,
    next_batch: u64,
    seq: u64,
    pending: Option<(Batch, usize)>,
    output: Option<VecDeque<Batch>>,
}

impl TopK {
    /// The first `k` rows of an input with `schema` by `exprs`.
    pub fn try_new(exprs: Vec<PhysicalSortExpr>, schema: SchemaRef, k: usize) -> Result<Self> {
        let keys = SortKeys::try_new(exprs, &schema)?;
        Ok(Self {
            keys,
            schema,
            k,
            heap: BinaryHeap::new(),
            batches: BTreeMap::new(),
            next_batch: 0,
            seq: 0,
            pending: None,
            output: None,
        })
    }

    /// The worst key the heap keeps once it is full: a row whose key is not better cannot enter.
    pub fn threshold(&self) -> Option<&OwnedRow> {
        (self.heap.len() == self.k).then(|| self.heap.peek().map(|entry| &entry.key)).flatten()
    }

    /// The rows the batches the heap refers to hold.
    pub fn retained_rows(&self) -> usize {
        self.batches.values().map(|(batch, _)| batch.num_rows()).sum()
    }

    fn release(&mut self, batch: u64) {
        if let Some((_, uses)) = self.batches.get_mut(&batch) {
            *uses -= 1;
            if *uses == 0 {
                self.batches.remove(&batch);
            }
        }
    }

    /// Offers the heap the rows the budget pays for; false when it pays for none and the step must yield.
    fn insert(&mut self, budget: &mut Budget, env: &StatementEnv) -> Result<bool> {
        let Some((batch, from)) = self.pending.take() else { return Ok(true) };
        let rows = rows_within(&batch, from, budget);
        if rows == 0 {
            self.pending = Some((batch, from));
            return Ok(false);
        }
        budget.charge(rows, rows_bytes(&batch, from, from + rows));
        let slice = batch.slice(from, rows);
        if from + rows < batch.num_rows() {
            self.pending = Some((batch, from + rows));
        }
        if self.k == 0 {
            return Ok(true);
        }
        let keys = self.keys.rows(&slice)?;
        let id = self.next_batch;
        let mut uses = 0;
        for row in 0..slice.num_rows() {
            let key = keys.row(row);
            self.seq += 1;
            if self.heap.len() == self.k {
                let better = self.heap.peek().is_some_and(|top| key < top.key.row());
                if !better {
                    continue;
                }
                if let Some(top) = self.heap.pop() {
                    if top.batch == id {
                        uses -= 1;
                    } else {
                        self.release(top.batch);
                    }
                }
            }
            self.heap.push(Entry { key: key.owned(), seq: self.seq, batch: id, row });
            uses += 1;
        }
        if uses > 0 {
            self.next_batch += 1;
            self.batches.insert(id, (slice, uses));
        }
        if self.batches.len() > MAX_BATCHES || self.retained_rows() > 2 * self.k.max(env.batch_rows)
        {
            self.compact()?;
        }
        let held = self.held();
        if held > env.operator_memory_limit {
            return Err(error::exceeded_memory_limit(format!(
                "a top-k of {} rows holds {held} bytes, over the limit of {} bytes",
                self.k, env.operator_memory_limit
            )));
        }
        Ok(true)
    }

    /// The bytes the top-k holds: the buffers of the batches the heap refers to, each buffer once, and the keys of the
    /// heap. The batches are the slices the budget cut, several of the same input batch, and each keeps that batch's
    /// buffers whole: weighed one by one, a batch cut in N steps would be counted N times.
    fn held(&self) -> usize {
        let mut buffers = RecordBatchMemoryCounter::new();
        for (batch, _) in self.batches.values() {
            buffers.count_batch(batch);
        }
        buffers.memory_usage()
            + self.heap.iter().map(|entry| entry.key.row().data().len()).sum::<usize>()
    }

    /// Copies the rows of the heap into one batch and lets the others go.
    fn compact(&mut self) -> Result<()> {
        let entries = std::mem::take(&mut self.heap).into_vec();
        let ids: Vec<u64> = self.batches.keys().copied().collect();
        let batches: Vec<&RecordBatch> = ids.iter().map(|id| &self.batches[id].0).collect();
        let indices: Vec<(usize, usize)> = entries
            .iter()
            .map(|entry| (ids.binary_search(&entry.batch).unwrap_or(0), entry.row))
            .collect();
        let merged = interleave_record_batch(&batches, &indices)?;
        let id = self.next_batch;
        self.next_batch += 1;
        self.batches.clear();
        self.batches.insert(id, (merged, entries.len()));
        self.heap = entries
            .into_iter()
            .enumerate()
            .map(|(row, entry)| Entry { batch: id, row, ..entry })
            .collect();
        Ok(())
    }

    /// The rows of the heap in order, in batches of `batch_rows` rows.
    fn emit(&mut self, batch_rows: usize) -> Result<VecDeque<Batch>> {
        let entries = std::mem::take(&mut self.heap).into_sorted_vec();
        let ids: Vec<u64> = self.batches.keys().copied().collect();
        let batches: Vec<&RecordBatch> = ids.iter().map(|id| &self.batches[id].0).collect();
        let mut out = VecDeque::new();
        for chunk in entries.chunks(batch_rows.max(1)) {
            let indices = chunk
                .iter()
                .map(|entry| {
                    let slot = ids.binary_search(&entry.batch).map_err(|_| {
                        SqlError::Internal("a row of the top-k lost its batch".into())
                    })?;
                    Ok((slot, entry.row))
                })
                .collect::<Result<Vec<_>>>()?;
            out.push_back(interleave_record_batch(&batches, &indices)?);
        }
        self.batches.clear();
        Ok(out)
    }

    fn step_inner(
        &mut self,
        budget: &mut Budget,
        input: &mut Inputs,
        env: &StatementEnv,
    ) -> Result<Step> {
        loop {
            if let Some(output) = &mut self.output {
                return Ok(match output.pop_front() {
                    Some(batch) => Step::Output(batch),
                    None => Step::Done,
                });
            }
            if self.pending.is_none() {
                match input.take(INPUT) {
                    Some(batch) if batch.num_rows() == 0 => continue,
                    Some(batch) => self.pending = Some((batch, 0)),
                    None if input.is_finished(INPUT) => {
                        budget.charge_units(self.heap.len() as u64);
                        self.output = Some(self.emit(env.batch_rows)?);
                        continue;
                    }
                    None => return Ok(Step::NeedInput(INPUT)),
                }
            }
            if budget.is_exhausted() {
                return Ok(Step::Yield);
            }
            if !self.insert(budget, env)? {
                return Ok(Step::Yield);
            }
        }
    }
}

impl Operator for TopK {
    fn step(&mut self, budget: &mut Budget, input: &mut Inputs, env: &StatementEnv) -> Step {
        self.step_inner(budget, input, env).unwrap_or_else(Step::Failed)
    }

    fn schema(&self) -> SchemaRef {
        self.schema.clone()
    }

    fn inputs(&self) -> usize {
        1
    }

    fn name(&self) -> &'static str {
        "TopK"
    }
}

#[cfg(test)]
mod tests {
    use teseladb_columns::array::{ArrayRef, Int64Array, StringArray};
    use teseladb_columns::datatypes::{DataType, Field, Schema};
    use teseladb_columns::schema::SortOptions;

    use super::*;
    use crate::physical_expr::expressions::col;

    #[test]
    fn the_slices_of_one_batch_the_heap_refers_to_weigh_what_the_batch_weighs() {
        let schema = Rc::new(Schema::new(vec![
            Field::new("n", DataType::Int64, false),
            Field::new("s", DataType::Utf8, false),
        ]));
        let n: ArrayRef = Rc::new(Int64Array::from_iter_values(0..1_000));
        let s: ArrayRef = Rc::new(StringArray::from_iter_values((0..1_000).map(|v| v.to_string())));
        let batch = RecordBatch::try_new(Rc::clone(&schema), vec![n, s]).expect("a batch");
        let by_n = || {
            vec![PhysicalSortExpr {
                expr: col("n", &schema).expect("n"),
                options: SortOptions::default(),
            }]
        };

        let mut whole = TopK::try_new(by_n(), Rc::clone(&schema), 1_000).expect("a top-k");
        whole.batches.insert(0, (batch.clone(), 1_000));
        // The same rows as the budget cuts them: ten slices of the same batch.
        let mut sliced = TopK::try_new(by_n(), Rc::clone(&schema), 1_000).expect("a top-k");
        for (id, from) in (0..1_000).step_by(100).enumerate() {
            sliced.batches.insert(id as u64, (batch.slice(from, 100), 100));
        }

        assert!(whole.held() > 8_000);
        assert_eq!(sliced.held(), whole.held());
    }
}
