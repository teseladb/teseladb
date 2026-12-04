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
use teseladb_sqlplan::common::{Result, ScalarValue, SqlError};
use teseladb_sqlplan::physical_common::sort_expr::PhysicalSortExpr;

use crate::budget::Budget;
use crate::cut::{rows_bytes, rows_within};
use crate::error;
use crate::error::Invariant;
use crate::join::{BoundsSink, KeyBounds};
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

/// Where a top-k sends its threshold (025 FR-052): the value of its first key in its worst row, each time a better row
/// replaces that one once the heap is full, as the bound a row must not pass to still enter.
#[derive(Debug)]
struct Threshold {
    /// The column of the first key in the input.
    column: usize,
    /// Whether the first key orders descending: the threshold is then a least bound, else a greatest one.
    descending: bool,
    sink: BoundsSink,
    /// The row (by its order of arrival) whose value was sent last.
    sent: Option<u64>,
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
    threshold: Option<Threshold>,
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
            threshold: None,
        })
    }

    /// The same top-k, which sends to `sink` the value of its first key, the column `column` of its input, in its
    /// worst row each time that row changes once the heap is full (025 FR-052): a greatest bound when the key orders
    /// ascending, a least one when it orders descending. The key must put nulls last
    /// ([`crate::dynamic_targets::top_k_column`]): a null row then never enters a full heap. A null worst row sends
    /// nothing.
    pub fn with_threshold(mut self, column: usize, descending: bool, sink: BoundsSink) -> Self {
        self.threshold = Some(Threshold { column, descending, sink, sent: None });
        self
    }

    /// Sends the value of the first key of the worst row of a full heap when that row is not the one last sent.
    fn send_threshold(&mut self) -> Result<()> {
        let Self { threshold, heap, batches, k, schema, .. } = self;
        let Some(threshold) = threshold else { return Ok(()) };
        // Only a full heap has a worst row that bounds the rows to come.
        let full = heap.len() >= *k;
        let Some(top) = heap.peek().filter(|_| full) else { return Ok(()) };
        if threshold.sent == Some(top.seq) {
            return Ok(());
        }
        // `insert` adds the batch of every row it pushes before it sends the threshold.
        let (batch, _) =
            batches.get(&top.batch).invariant("the batch of the worst row of a top-k")?;
        let value = ScalarValue::try_from_array(batch.column(threshold.column), top.row)?;
        threshold.sent = Some(top.seq);
        if value.is_null() {
            return Ok(());
        }
        let column = schema.field(threshold.column).name().clone();
        let (low, high) =
            if threshold.descending { (Some(value), None) } else { (None, Some(value)) };
        let bounds = KeyBounds { column, low, high, values: None };
        (threshold.sink.0)(std::slice::from_ref(&bounds));
        Ok(())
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

    /// Offers the heap the rows of `batch` from `from` the budget pays for; false when it pays for none and the
    /// step must yield.
    fn insert(
        &mut self,
        budget: &mut Budget,
        env: &StatementEnv,
        batch: Batch,
        from: usize,
    ) -> Result<bool> {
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
        // The worst row may have changed: the fragments still reading hear its value (025 FR-052).
        self.send_threshold()?;
        if self.batches.len() > MAX_BATCHES || self.retained_rows() > 2 * self.k.max(env.batch_rows)
        {
            self.compact()?;
        }
        let mut held = self.held();
        // Over its limit with batches whose other rows it no longer needs: it lets them go before it gives up.
        // How many rows it may keep referred to grows with the rows of a batch, and a small limit is passed
        // first.
        if held > env.operator_memory_limit && self.retained_rows() > self.heap.len() {
            self.compact()?;
            held = self.held();
        }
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
            let (batch, from) = match self.pending.take() {
                Some(pending) => pending,
                None => match input.take(INPUT) {
                    Some(batch) if batch.num_rows() == 0 => continue,
                    Some(batch) => (batch, 0),
                    None if input.is_finished(INPUT) => {
                        budget.charge_units(self.heap.len() as u64);
                        self.output = Some(self.emit(env.batch_rows)?);
                        continue;
                    }
                    None => return Ok(Step::NeedInput(INPUT)),
                },
            };
            if budget.is_exhausted() {
                self.pending = Some((batch, from));
                return Ok(Step::Yield);
            }
            if !self.insert(budget, env, batch, from)? {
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
#[cfg_attr(coverage, coverage(off))]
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
        assert_eq!((whole.name(), whole.inputs(), whole.schema()), ("TopK", 1, Rc::clone(&schema)));
        whole.batches.insert(0, (batch.clone(), 1_000));
        // The same rows as the budget cuts them: ten slices of the same batch.
        let mut sliced = TopK::try_new(by_n(), Rc::clone(&schema), 1_000).expect("a top-k");
        for (id, from) in (0..1_000).step_by(100).enumerate() {
            sliced.batches.insert(id as u64, (batch.slice(from, 100), 100));
        }

        assert!(whole.held() > 8_000);
        assert_eq!(sliced.held(), whole.held());
    }

    /// The rows of `batches` a top-k of `k` by `n` gives with steps of `units` units, and the bounds it sent.
    fn top_of(
        schema: &SchemaRef,
        batches: Vec<RecordBatch>,
        k: usize,
        units: u64,
    ) -> (Vec<Option<i64>>, Vec<KeyBounds>) {
        use std::cell::RefCell;

        use teseladb_columns::account::MemoryAccount;
        use teseladb_columns::array::Array;

        use crate::driver::{Driver, Node};
        use crate::source::BatchSource;

        let sent: Rc<RefCell<Vec<KeyBounds>>> = Rc::default();
        let into = Rc::clone(&sent);
        let sink = BoundsSink(Rc::new(move |bounds: &[KeyBounds]| {
            into.borrow_mut().extend_from_slice(bounds);
        }));
        let order = vec![PhysicalSortExpr {
            expr: col("n", schema).expect("n"),
            options: SortOptions { descending: false, nulls_first: false },
        }];
        let top = TopK::try_new(order, Rc::clone(schema), k)
            .expect("a top-k")
            .with_threshold(0, false, sink);
        let source = Node::leaf(Box::new(BatchSource::new(Rc::clone(schema), batches)));
        let mut root = Node::new(Box::new(top), vec![source]);
        let env = StatementEnv::new(0, 7, MemoryAccount::new(1 << 30));
        let out = Driver::with_units(&env, units).run(&mut root).expect("rows");
        let given = out
            .iter()
            .flat_map(|b| {
                let n = b.column(0).as_any().downcast_ref::<Int64Array>().expect("ints");
                (0..n.len()).map(|i| n.is_valid(i).then(|| n.value(i))).collect::<Vec<_>>()
            })
            .collect();
        let sent = sent.borrow().clone();
        (given, sent)
    }

    #[test]
    fn a_heap_not_yet_full_or_whose_worst_row_is_null_sends_no_bound() {
        let schema = Rc::new(Schema::new(vec![
            Field::new("n", DataType::Int64, true),
            Field::new("s", DataType::Utf8, true),
        ]));
        let batch = |values: Vec<Option<i64>>| {
            let s: ArrayRef = Rc::new(StringArray::from_iter_values(
                values.iter().map(|v| format!("{v:?}").repeat(512)),
            ));
            let n: ArrayRef = Rc::new(Int64Array::from(values));
            RecordBatch::try_new(Rc::clone(&schema), vec![n, s]).expect("a batch")
        };
        // Fewer rows than k: the heap is never full.
        let (given, sent) = top_of(&schema, vec![batch(vec![Some(3), Some(1), Some(2)])], 10, 97);
        assert_eq!(given, vec![Some(1), Some(2), Some(3)]);
        assert!(sent.is_empty(), "{sent:?}");
        // Two values and nulls for a heap of four: its worst row is null, which bounds nothing.
        let rows = vec![None, Some(5), None, None, Some(4), None];
        let (given, sent) = top_of(&schema, vec![batch(rows.clone())], 4, 97);
        assert_eq!(given, vec![Some(4), Some(5), None, None]);
        assert!(sent.is_empty(), "{sent:?}");
        // Rows wider than a step of three units: one row a step, with the same rows.
        let (narrow, _) = top_of(&schema, vec![batch(rows.clone()), batch(rows)], 4, 3);
        assert_eq!(narrow, vec![Some(4), Some(4), Some(5), Some(5)]);
    }

    /// 025 FR-052: once the heap is full, each better row that replaces the worst sends the worst row's first key as
    /// a bound (greatest when ascending, least when descending), tighter each time, never past the k-th value; the
    /// rows given do not change.
    #[test]
    fn a_full_heap_sends_its_worst_key_as_a_bound_each_time_it_tightens() {
        use std::cell::RefCell;

        use teseladb_columns::account::MemoryAccount;
        use teseladb_columns::array::Array;

        use crate::driver::{Driver, Node};
        use crate::source::BatchSource;

        let schema = Rc::new(Schema::new(vec![Field::new("n", DataType::Int64, true)]));
        // 0..1000 in a scattered order, with nulls, in ten batches.
        let values: Vec<Option<i64>> = (0..1_000i64)
            .map(|i| if i % 97 == 0 { None } else { Some((i * 389) % 1_000) })
            .collect();
        let batches: Vec<RecordBatch> = values
            .chunks(100)
            .map(|chunk| {
                let n: ArrayRef = Rc::new(Int64Array::from(chunk.to_vec()));
                RecordBatch::try_new(Rc::clone(&schema), vec![n]).expect("a batch")
            })
            .collect();
        let env = StatementEnv::new(0, 7, MemoryAccount::new(1 << 30));
        for descending in [false, true] {
            let sent: Rc<RefCell<Vec<KeyBounds>>> = Rc::default();
            let into = Rc::clone(&sent);
            let sink = BoundsSink(Rc::new(move |bounds: &[KeyBounds]| {
                into.borrow_mut().extend_from_slice(bounds);
            }));
            let order = vec![PhysicalSortExpr {
                expr: col("n", &schema).expect("n"),
                options: SortOptions { descending, nulls_first: false },
            }];
            let top = TopK::try_new(order, Rc::clone(&schema), 5)
                .expect("a top-k")
                .with_threshold(0, descending, sink);
            let source =
                Node::leaf(Box::new(BatchSource::new(Rc::clone(&schema), batches.clone())));
            let mut root = Node::new(Box::new(top), vec![source]);
            let out = Driver::with_units(&env, 37).run(&mut root).expect("rows");
            let given: Vec<i64> = out
                .iter()
                .flat_map(|b| {
                    b.column(0)
                        .as_any()
                        .downcast_ref::<Int64Array>()
                        .expect("ints")
                        .values()
                        .to_vec()
                })
                .collect();
            let mut present: Vec<i64> = values.iter().flatten().copied().collect();
            present.sort_unstable();
            if descending {
                present.reverse();
            }
            assert_eq!(given, present[..5].to_vec(), "descending {descending}");
            let sent = sent.borrow();
            assert!(sent.len() >= 2, "it tightened more than once: {sent:?}");
            let bound = |bounds: &KeyBounds| {
                assert_eq!(bounds.column, "n");
                assert_eq!(bounds.values, None);
                let (value, other) = if descending {
                    (&bounds.low, &bounds.high)
                } else {
                    (&bounds.high, &bounds.low)
                };
                assert_eq!(*other, None);
                match value {
                    Some(ScalarValue::Int64(Some(v))) => *v,
                    other => panic!("an integer bound: {other:?}"),
                }
            };
            let each: Vec<i64> = sent.iter().map(bound).collect();
            // Tighter each time, and never past the k-th value.
            for pair in each.windows(2) {
                assert!(if descending { pair[0] < pair[1] } else { pair[0] > pair[1] }, "{each:?}");
            }
            assert_eq!(each.last().copied(), Some(present[4]));
        }
    }
}
