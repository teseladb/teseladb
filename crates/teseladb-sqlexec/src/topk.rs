//! The top-k (025 FR-033): `ORDER BY ... LIMIT k` keeps only the `k` rows the limit takes.
//!
//! The algorithm is the original's: a heap of the best `k` rows so far, whose worst is at the top, compared by their
//! keys in the row format; a row of the input replaces the top when it is better. The rows stay in the batches they
//! came in, which the heap refers to; when those batches hold far more rows than the heap, the heap's rows are copied
//! into one batch and the rest is let go. The worst key of a full heap is the threshold a fragment can use to skip
//! blocks (FR-052).
//!
//! A row is told out of a full heap by its first key alone, where that key is a column of numbers of 64 bits,
//! before any key is written ([`Gate`]): of the rows of an order with a limit nearly all are worse than the worst
//! row kept, and writing the key of each in the row format to learn so was 61 % of the CPU of a top-k of a hundred
//! rows of ten million, and comparing it another 14 % (025 campaign, profiled pass `o9-all`).

use std::collections::{BTreeMap, BinaryHeap, VecDeque};
use std::rc::Rc;

use teseladb_columns::array::{Array, UInt32Array};
use teseladb_columns::compute::{interleave_record_batch, take_record_batch};
use teseladb_columns::datatypes::{DataType, Schema, SchemaRef};
use teseladb_columns::record_batch::RecordBatch;
use teseladb_columns::row::OwnedRow;
use teseladb_sqlplan::common::utils::memory::RecordBatchMemoryCounter;
use teseladb_sqlplan::common::{Result, ScalarValue, SqlError};
use teseladb_sqlplan::physical_common::sort_expr::PhysicalSortExpr;

use crate::budget::Budget;
use crate::cut::{rows_bytes, rows_within};
use crate::dynamic_targets::column_index;
use crate::error;
use crate::error::Invariant;
use crate::join::{BoundsSink, KeyBounds};
use crate::operator::{Batch, InputId, Inputs, Operator, StatementEnv, Step, Took};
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

/// How a row is told out of a full heap by its first key alone: the key is a column of numbers of 64 bits, whose
/// values are compared, as the numbers they are ordered by, with that of the worst row kept. A row whose first key
/// is worse cannot enter, whatever its other keys; one whose first key is as good or better has its key written
/// and compared, as every row had.
#[derive(Debug, Clone, Copy)]
struct Gate {
    /// The column of the first key in the input.
    column: usize,
    /// Whether the column is of floats, ordered by the number [`float_order`] gives of their bits; else of whole
    /// numbers, dates or instants, ordered by their 64 bits as a number.
    floats: bool,
    descending: bool,
    nulls_first: bool,
}

/// The number the bits of a float are ordered by: whole numbers in the total order of floats, the order of the
/// row format.
#[inline]
fn float_order(bits: i64) -> i64 {
    bits ^ (((bits >> 63) as u64) >> 1) as i64
}

impl Gate {
    /// The gate of a top-k by `exprs` over rows of `schema`, when its first key is a column of numbers of 64 bits.
    fn of(exprs: &[PhysicalSortExpr], schema: &Schema) -> Option<Gate> {
        let first = exprs.first()?;
        let column = column_index(&first.expr)?;
        let floats = match schema.fields().get(column)?.data_type() {
            DataType::Float64 => true,
            DataType::Int64 | DataType::Timestamp(_, _) | DataType::Date64 => false,
            _ => return None,
        };
        let options = first.options;
        Some(Gate {
            column,
            floats,
            descending: options.descending,
            nulls_first: options.nulls_first,
        })
    }

    /// The number row `row` of `batch` is ordered by in its first key; `None` for a null.
    fn order_of(&self, batch: &RecordBatch, row: usize) -> Option<i64> {
        let data = batch.column(self.column).to_data();
        if data.is_null(row) {
            return None;
        }
        let bits = *data.buffers().first()?.typed_data::<i64>().get(data.offset() + row)?;
        Some(if self.floats { float_order(bits) } else { bits })
    }

    /// The rows of `batch` whose first key is not worse than that of the worst row kept, which is ordered by
    /// `worst` or is a null without one, in their order: those that may enter a full heap. `None` when every
    /// row may: the worst row kept has a null that comes last.
    fn may_enter(&self, batch: &RecordBatch, worst: Option<i64>) -> Option<Vec<u32>> {
        let data = batch.column(self.column).to_data();
        let Some(worst) = worst else {
            if !self.nulls_first {
                return None;
            }
            // A null that comes first is the best first key: only another null is as good, and a batch
            // without nulls has no row that is.
            return Some(match data.nulls() {
                Some(nulls) => {
                    (0..data.len() as u32).filter(|row| nulls.is_null(*row as usize)).collect()
                }
                None => Vec::new(),
            });
        };
        let words = data.buffers().first()?.typed_data::<i64>();
        let words = words.get(data.offset()..data.offset() + data.len())?;
        let (floats, descending) = (self.floats, self.descending);
        let passes = |bits: i64| {
            let order = if floats { float_order(bits) } else { bits };
            if descending { order >= worst } else { order <= worst }
        };
        let mut rows = Vec::new();
        match data.nulls() {
            // A null is better than every number when nulls come first, and worse when they come last.
            Some(nulls) if data.null_count() > 0 => {
                for (row, bits) in words.iter().enumerate() {
                    let enters = match nulls.is_valid(row) {
                        true => passes(*bits),
                        false => self.nulls_first,
                    };
                    if enters {
                        rows.push(row as u32);
                    }
                }
            }
            _ => {
                for (row, bits) in words.iter().enumerate() {
                    if passes(*bits) {
                        rows.push(row as u32);
                    }
                }
            }
        }
        Some(rows)
    }
}

#[cfg(test)]
thread_local! {
    /// The rows this thread's top-ks wrote the key of ([`keys_written`]).
    static KEYS_WRITTEN: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Counts, in the tests, the rows a top-k wrote the key of.
#[inline]
fn keys_written(_rows: usize) {
    #[cfg(test)]
    KEYS_WRITTEN.with(|rows| rows.set(rows.get() + _rows as u64));
}

/// The first `k` rows of its input in the order of its keys.
#[derive(Debug)]
pub struct TopK {
    keys: Rc<SortKeys>,
    /// How its rows are told out by their first key alone, when that key allows it.
    gate: Option<Gate>,
    schema: SchemaRef,
    k: usize,
    heap: BinaryHeap<Entry>,
    batches: BTreeMap<u64, (RecordBatch, usize)>,
    next_batch: u64,
    seq: u64,
    pending: Option<(Batch, usize)>,
    output: Option<VecDeque<Batch>>,
    threshold: Option<Threshold>,
    /// Where it says what it took, for whoever asked.
    told: Option<Rc<Took>>,
}

impl TopK {
    /// The first `k` rows of an input with `schema` by `exprs`.
    pub fn try_new(exprs: Vec<PhysicalSortExpr>, schema: SchemaRef, k: usize) -> Result<Self> {
        let gate = Gate::of(&exprs, &schema);
        let keys = SortKeys::try_new(exprs, &schema)?;
        Ok(Self {
            keys,
            gate,
            schema,
            k,
            heap: BinaryHeap::new(),
            batches: BTreeMap::new(),
            next_batch: 0,
            seq: 0,
            pending: None,
            output: None,
            threshold: None,
            told: None,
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

    /// The same top-k, which leaves in `told` what it took.
    pub fn with_took(mut self, told: Rc<Took>) -> Self {
        self.told = Some(told);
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
        // The order each of these rows came in: after all the rows before them.
        let first = self.seq;
        self.seq += slice.num_rows() as u64;
        match self.may_enter(&slice) {
            // Few of the rows may enter: only theirs are the keys written. None may: nothing is.
            Some(rows) if rows.len() * 2 <= slice.num_rows() => {
                if !rows.is_empty() {
                    let those = take_record_batch(&slice, &UInt32Array::from(rows.clone()))?;
                    self.offer(those, first, Some(&rows))?;
                }
            }
            _ => self.offer(slice, first, None)?,
        }
        // The worst row may have changed: the fragments still reading hear its value (025 FR-052).
        self.send_threshold()?;
        if self.batches.len() > MAX_BATCHES || self.retained_rows() > 2 * self.k.max(env.batch_rows)
        {
            self.compact()?;
        }
        let mut held = self.held();
        if let Some(told) = &self.told {
            told.rows.set(self.seq);
            told.held(held);
        }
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

    /// The rows of `batch` that may enter the heap by their first key alone, when the heap is full, the key is one
    /// a [`Gate`] tells by and the worst row kept has a value in it; `None` otherwise, and every row is offered.
    /// The worst row is that of before the batch: one that enters while the batch is offered makes the heap
    /// harder to enter, so these rows are at least all those that may.
    fn may_enter(&self, batch: &RecordBatch) -> Option<Vec<u32>> {
        let gate = self.gate.as_ref()?;
        let top = self.heap.peek().filter(|_| self.heap.len() == self.k)?;
        let (kept, _) = self.batches.get(&top.batch)?;
        gate.may_enter(batch, gate.order_of(kept, top.row))
    }

    /// Offers the heap the rows of `rows`, whose keys are written here. Row `at` of them came, of all the rows of
    /// the input, the one after `first` plus `places[at]`, or plus `at` without `places`.
    fn offer(&mut self, rows: RecordBatch, first: u64, places: Option<&[u32]>) -> Result<()> {
        keys_written(rows.num_rows());
        let keys = self.keys.rows(&rows)?;
        let id = self.next_batch;
        let mut uses = 0;
        for row in 0..rows.num_rows() {
            let key = keys.row(row);
            let place =
                places.and_then(|places| places.get(row)).map_or(row, |place| *place as usize);
            let seq = first + place as u64 + 1;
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
            self.heap.push(Entry { key: key.owned(), seq, batch: id, row });
            uses += 1;
        }
        if uses > 0 {
            self.next_batch += 1;
            self.batches.insert(id, (rows, uses));
        }
        Ok(())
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

    /// A top-k wrote the key of every row of its input in the row format to compare it with the worst row kept:
    /// 61 % of the CPU of the first hundred rows of ten million by an amount, and comparing each another 14 %
    /// (025 campaign, profiled pass `o9-all`). A row whose first key is worse than that of the worst row kept is
    /// told out by that key alone. The rows given are those of the whole order, whatever the first key holds:
    /// whole numbers, instants, floats with their NaN of either sign, both zeros and the infinities, and nulls
    /// first or last, in either direction, with a second key that decides among equal first keys.
    #[test]
    fn a_row_worse_by_its_first_key_than_the_worst_kept_has_no_key_written() {
        use teseladb_columns::account::MemoryAccount;
        use teseladb_columns::array::{Float64Array, TimestampMillisecondArray};
        use teseladb_columns::datatypes::TimeUnit;

        use crate::driver::{Driver, Node};
        use crate::source::BatchSource;

        const ROWS: usize = 20_000;
        const BATCH: usize = 1_000;
        const K: usize = 25;
        // A number that follows `n` without order.
        let mixed = |n: usize| (n * 7_919 + 13) % 10_007;
        let negative_nan = f64::from_bits(f64::NAN.to_bits() | (1 << 63));
        let float = |n: usize| match mixed(n) % 211 {
            0 => None,
            1 => Some(f64::NAN),
            2 => Some(negative_nan),
            3 => Some(0.0),
            4 => Some(-0.0),
            5 => Some(f64::INFINITY),
            6 => Some(f64::NEG_INFINITY),
            // Few values, so that many rows have the first key of the worst row kept.
            _ => Some((mixed(n) % 400) as f64 / 4.0 - 50.0),
        };
        let whole = |n: usize| (mixed(n) % 211 != 0).then(|| (mixed(n) % 400) as i64 - 200);
        type Column<'a> = Box<dyn Fn(std::ops::Range<usize>) -> ArrayRef + 'a>;
        let kinds: [(DataType, Column<'_>); 3] = [
            (
                DataType::Int64,
                Box::new(move |rows| Rc::new(Int64Array::from_iter(rows.map(whole)))),
            ),
            (
                DataType::Float64,
                Box::new(move |rows| Rc::new(Float64Array::from_iter(rows.map(float)))),
            ),
            (
                DataType::Timestamp(TimeUnit::Millisecond, None),
                Box::new(move |rows| {
                    Rc::new(TimestampMillisecondArray::from_iter(rows.map(whole)))
                }),
            ),
        ];
        let env = StatementEnv::new(0, 7, MemoryAccount::new(1 << 30));
        for (kind, column) in &kinds {
            let schema = Rc::new(Schema::new(vec![
                Field::new("first", kind.clone(), true),
                Field::new("n", DataType::Int64, false),
            ]));
            let batches: Vec<RecordBatch> = (0..ROWS)
                .step_by(BATCH)
                .map(|from| {
                    // The second key comes down as the rows come: the later of two rows of one first key is
                    // the better.
                    let n: ArrayRef = Rc::new(Int64Array::from_iter_values(
                        (from..from + BATCH).map(|n| (ROWS - n) as i64),
                    ));
                    RecordBatch::try_new(Rc::clone(&schema), vec![column(from..from + BATCH), n])
                        .expect("a batch")
                })
                .collect();
            for (descending, nulls_first) in
                [(false, false), (true, false), (false, true), (true, true)]
            {
                let order = || {
                    vec![
                        PhysicalSortExpr {
                            expr: col("first", &schema).expect("first"),
                            options: SortOptions { descending, nulls_first },
                        },
                        PhysicalSortExpr {
                            expr: col("n", &schema).expect("n"),
                            options: SortOptions::default(),
                        },
                    ]
                };
                // The whole order: the second key of each row tells it, and no two rows have one.
                let keys = SortKeys::try_new(order(), &schema).expect("keys");
                let mut all: Vec<(OwnedRow, i64)> = Vec::with_capacity(ROWS);
                for batch in &batches {
                    let rows = keys.rows(batch).expect("rows");
                    let n = batch.column(1).as_any().downcast_ref::<Int64Array>().expect("n");
                    all.extend(
                        (0..batch.num_rows()).map(|row| (rows.row(row).owned(), n.value(row))),
                    );
                }
                all.sort();
                let wanted: Vec<i64> = all.iter().take(K).map(|(_, n)| *n).collect();
                for units in [BATCH as u64 * 4, 317] {
                    let top = TopK::try_new(order(), Rc::clone(&schema), K).expect("a top-k");
                    let source =
                        Node::leaf(Box::new(BatchSource::new(Rc::clone(&schema), batches.clone())));
                    let mut root = Node::new(Box::new(top), vec![source]);
                    KEYS_WRITTEN.with(|rows| rows.set(0));
                    let out = Driver::with_units(&env, units).run(&mut root).expect("rows");
                    let written = KEYS_WRITTEN.with(std::cell::Cell::get);
                    let given: Vec<i64> = out
                        .iter()
                        .flat_map(|batch| {
                            let n =
                                batch.column(1).as_any().downcast_ref::<Int64Array>().expect("n");
                            n.values().to_vec()
                        })
                        .collect();
                    let case = format!(
                        "{kind:?}, descending {descending}, nulls first {nulls_first}, {units} units"
                    );
                    assert_eq!(given, wanted, "{case}");
                    // The rows of the first batches and, after them, those of the best first keys alone.
                    assert!(
                        written <= (ROWS / 4) as u64,
                        "{written} keys written of {ROWS} rows: {case}"
                    );
                }
            }
        }
    }
}
