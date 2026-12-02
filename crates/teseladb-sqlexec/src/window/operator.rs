//! The operator of the window functions (025 FR-051).
//!
//! The algorithm is the original's `WindowAggExec`: the input comes sorted by the keys of the partitions and the
//! order within them, each partition is cut where its key changes, and each window expression is evaluated over the
//! rows of the partition, its frames (`ROWS`, `RANGE`, `GROUPS`) computed by the brought window expressions. The
//! wrapper is the node's: a step reads the rows its budget pays for and holds only the open partition.
//!
//! When every expression uses bounded memory (its frame ends a bounded number of rows ahead: running and sliding
//! aggregates, ranks, `lag`, `lead`), the partition is evaluated by stretches as its rows come (`stream`), each step
//! paying for its own rows, and the partition is never held whole whatever its size. Otherwise a partition is held
//! and evaluated in the step that closes it. A partition over the operator's limit is written to the temporary store
//! and evaluated in two passes over its rows (`spilled`) when every expression can be so; otherwise it ends with 146.

use std::collections::VecDeque;
use std::rc::Rc;

use teseladb_columns::account::{Charge, MemoryError};
use teseladb_columns::array::ArrayRef;
use teseladb_columns::compute::concat_batches;
use teseladb_columns::compute::select::coalesce::BatchCoalescer;
use teseladb_columns::datatypes::{Field, FieldRef, Schema, SchemaRef};
use teseladb_columns::record_batch::{RecordBatch, RecordBatchOptions};
use teseladb_columns::row::{OwnedRow, RowConverter, Rows, SortField};
use teseladb_sqlplan::common::Result;
use teseladb_sqlplan::common::utils::memory::RecordBatchMemoryCounter;

use crate::budget::Budget;
use crate::cut::{rows_bytes, rows_within};
use crate::error;
use crate::error::Invariant;
use crate::operator::{Batch, InputId, Inputs, Operator, StatementEnv, Step};
use crate::physical_expr::PhysicalExpr;
use crate::physical_expr::window::WindowExpr;
use crate::spill::{ReadStep, SpillCodec, SpillReader, SpillWriter};
use crate::window::frame::can_spill;
use crate::window::spilled::SpilledPartition;
use crate::window::stream::PartitionStream;

/// The open partition written to the temporary store: its file, its two passes and, once closed, its reader.
#[derive(Debug)]
struct Spill {
    file: crate::operator::SpillFile,
    partition: SpilledPartition,
    closed: bool,
    reader: Option<SpillReader>,
}

const INPUT: InputId = InputId(0);

/// Evaluates window functions over an input sorted by the keys of their partitions and their order.
#[derive(Debug)]
pub struct WindowOperator {
    exprs: Vec<Rc<dyn WindowExpr>>,
    partition_by: Vec<Rc<dyn PhysicalExpr>>,
    input_schema: SchemaRef,
    schema: SchemaRef,
    converter: Option<RowConverter>,
    /// The rows of the open partition and its key.
    open: Vec<Batch>,
    open_key: Option<OwnedRow>,
    /// The bytes of the buffers the open partition's rows keep, each buffer once: its rows are slices the budget
    /// cut, several of the same input batch, and each keeps that batch's buffers whole.
    held: RecordBatchMemoryCounter,
    pending: Option<(Batch, usize)>,
    ready: VecDeque<Batch>,
    finished: bool,
    /// The open partition ended: the next step evaluates it.
    close_next: bool,
    /// Whether every expression uses bounded memory, so partitions are evaluated by stretches.
    streaming: bool,
    stream: Option<PartitionStream>,
    coalescer: Option<BatchCoalescer>,
    /// Whether a partition over the limit can be evaluated in two passes, the one being so, and its writes.
    can_spill: bool,
    spill: Option<Spill>,
    codec: Option<SpillCodec>,
    writer: SpillWriter,
    /// What the pickers of the spilled partition keep outside the buffers, charged to the statement (FR-034).
    picks: Charge,
}

impl WindowOperator {
    /// The window functions `exprs`, all partitioned by `partition_by`, over an input with `input_schema` sorted by
    /// the keys of the partitions and then the order of the functions.
    pub fn try_new(
        exprs: Vec<Rc<dyn WindowExpr>>,
        partition_by: Vec<Rc<dyn PhysicalExpr>>,
        input_schema: SchemaRef,
    ) -> Result<Self> {
        let mut fields: Vec<FieldRef> = input_schema.fields().iter().cloned().collect();
        for expr in &exprs {
            let field = expr.field()?;
            fields.push(Rc::new(Field::new(
                expr.name(),
                field.data_type().clone(),
                field.is_nullable(),
            )));
        }
        let converter = if partition_by.is_empty() {
            None
        } else {
            let sort_fields = partition_by
                .iter()
                .map(|expr| Ok(SortField::new(expr.data_type(&input_schema)?)))
                .collect::<Result<Vec<_>>>()?;
            Some(RowConverter::new(sort_fields)?)
        };
        let streaming = exprs.iter().all(|expr| expr.uses_bounded_memory());
        Ok(Self {
            can_spill: can_spill(&exprs),
            spill: None,
            codec: None,
            writer: SpillWriter::default(),
            streaming,
            stream: None,
            coalescer: None,
            exprs,
            partition_by,
            input_schema,
            schema: Rc::new(Schema::new(fields)),
            converter,
            open: Vec::new(),
            open_key: None,
            held: RecordBatchMemoryCounter::new(),
            pending: None,
            ready: VecDeque::new(),
            finished: false,
            close_next: false,
            picks: Charge::default(),
        })
    }

    /// The key of the partition of each row of `batch`; `None` without partitions.
    fn keys(&self, batch: &RecordBatch) -> Result<Option<Rows>> {
        let Some(converter) = &self.converter else { return Ok(None) };
        let columns = self
            .partition_by
            .iter()
            .map(|expr| expr.evaluate(batch)?.into_array(batch.num_rows()))
            .collect::<Result<Vec<ArrayRef>>>()?;
        Ok(Some(converter.convert_columns(&columns)?))
    }

    /// Adds the rows of `slice` to the open partition up to the first row of another partition, and gives how many
    /// it added: the open partition is then closed by the next step, which starts with its whole budget.
    fn consume(&mut self, slice: &Batch, env: &StatementEnv) -> Result<usize> {
        let Some(keys) = self.keys(slice)? else {
            self.hold(slice.clone(), env)?;
            return Ok(slice.num_rows());
        };
        for row in 0..slice.num_rows() {
            let key = keys.row(row);
            match &self.open_key {
                Some(open) if open.row() == key => {}
                Some(_) => {
                    self.hold(slice.slice(0, row), env)?;
                    return Ok(row);
                }
                None => self.open_key = Some(key.owned()),
            }
        }
        self.hold(slice.clone(), env)?;
        Ok(slice.num_rows())
    }

    fn hold(&mut self, rows: Batch, env: &StatementEnv) -> Result<()> {
        if rows.num_rows() == 0 {
            return Ok(());
        }
        if let Some(spill) = &mut self.spill {
            spill.partition.first(&rows)?;
            let file = spill.file;
            self.write(file, &rows)?;
            return self.charge_picks(env);
        }
        self.held.count_batch(&rows);
        self.open.push(rows);
        if self.held.memory_usage() > env.operator_memory_limit {
            if !self.can_spill {
                return Err(error::exceeded_memory_limit(
                    "a partition of a window function does not fit in the memory of the operator",
                ));
            }
            self.start_spill(env)?;
        }
        Ok(())
    }

    /// Queues the rows of `batch` to append to `file`.
    fn write(&mut self, file: crate::operator::SpillFile, batch: &Batch) -> Result<()> {
        let codec = match &mut self.codec {
            Some(codec) => codec,
            None => self.codec.insert(SpillCodec::try_new(Rc::clone(&self.input_schema))?),
        };
        let mut bytes = Vec::new();
        codec.encode_into(batch, &mut bytes)?;
        self.writer.queue(file, bytes);
        Ok(())
    }

    /// Writes the open partition, which passed the limit, to the temporary store: its first pass starts.
    fn start_spill(&mut self, env: &StatementEnv) -> Result<()> {
        let mut partition =
            SpilledPartition::try_new(&self.exprs, &self.input_schema, &self.schema)?;
        let file = env.new_spill_file();
        for batch in std::mem::take(&mut self.open) {
            partition.first(&batch)?;
            self.write(file, &batch)?;
        }
        self.held = RecordBatchMemoryCounter::new();
        self.spill = Some(Spill { file, partition, closed: false, reader: None });
        self.charge_picks(env)
    }

    /// Charges to the statement what the pickers of the spilled partition keep outside the buffers, and ends the
    /// statement with 146 once its account passes its limit: the values a picker keeps grow with `|n|` and with the
    /// values that are not NULL after a frame's start, and they are not the operator's to spill (FR-034).
    fn charge_picks(&mut self, env: &StatementEnv) -> Result<()> {
        let bytes = self.spill.as_ref().map_or(0, |spill| spill.partition.picked_bytes());
        self.picks.hold(&env.memory, bytes);
        if let Err(error @ MemoryError::StatementLimit { .. }) = env.memory.check() {
            return Err(error::from_memory(&error));
        }
        Ok(())
    }

    /// The second pass of a spilled partition: reads its rows back, in the rows the budget pays for, and gives them
    /// with their values. `None` when the partition is done and the operator goes on.
    fn read_back(
        &mut self,
        budget: &mut Budget,
        input: &mut Inputs,
        env: &StatementEnv,
    ) -> Result<Option<Step>> {
        let Some(spill) = &mut self.spill else { return Ok(None) };
        let codec =
            self.codec.as_ref().invariant("a spilled window partition without its codec")?;
        let reader = spill
            .reader
            .get_or_insert_with(|| SpillReader::new(spill.file, self.writer.chunks_of(spill.file)));
        let waiting_io = reader.is_waiting();
        if !waiting_io && budget.is_exhausted() {
            return Ok(Some(Step::Yield));
        }
        let rows = budget.remaining() / spill.partition.units_per_row();
        if !waiting_io && rows == 0 && budget.spent() > 0 {
            return Ok(Some(Step::Yield));
        }
        reader.set_max_rows(usize::try_from(rows).unwrap_or(usize::MAX));
        match reader.advance(codec, input.take_io())? {
            ReadStep::Io(request) => Ok(Some(Step::NeedIo(request))),
            ReadStep::Batch(None) => Ok(None),
            ReadStep::Batch(Some(batch)) => {
                budget.charge(batch.num_rows(), rows_bytes(&batch, 0, batch.num_rows()));
                let out = spill.partition.second(batch)?;
                self.charge_picks(env)?;
                self.emit(out, env)?;
                Ok(None)
            }
            ReadStep::Done => {
                if !spill.partition.is_read() {
                    return Err(error::internal("a spilled window partition came back short"));
                }
                let out = spill.partition.finish()?;
                self.spill = None;
                self.charge_picks(env)?;
                self.emit(out, env)?;
                self.flush()?;
                Ok(None)
            }
        }
    }

    /// Gives the rows the coalescer holds, so the next partition's rows come after them.
    fn flush(&mut self) -> Result<()> {
        if let Some(mut coalescer) = self.coalescer.take() {
            coalescer.finish_buffered_batch()?;
            while let Some(batch) = coalescer.next_completed_batch() {
                self.ready.push_back(batch);
            }
        }
        Ok(())
    }

    /// Evaluates the functions over the open partition and queues its rows with their values.
    fn close(&mut self, budget: &mut Budget, env: &StatementEnv) -> Result<()> {
        self.open_key = None;
        if let Some(spill) = &mut self.spill {
            // The second pass reads the rows back once the last ones are written.
            spill.closed = true;
            return Ok(());
        }
        let open = std::mem::take(&mut self.open);
        self.held = RecordBatchMemoryCounter::new();
        if open.is_empty() {
            return Ok(());
        }
        let partition = concat_batches(&self.input_schema, &open)?;
        drop(open);
        let rows = partition.num_rows();
        // The evaluation of a partition is one call of the brought expressions: charged as units, not cut.
        budget.charge_units(rows as u64);
        let mut columns = partition.columns().to_vec();
        for expr in &self.exprs {
            columns.push(expr.evaluate(&partition)?);
        }
        let options = RecordBatchOptions::new().with_row_count(Some(rows));
        let out = RecordBatch::try_new_with_options(Rc::clone(&self.schema), columns, &options)?;
        let mut from = 0;
        while from < rows {
            let len = env.batch_rows.min(rows - from);
            self.ready.push_back(out.slice(from, len));
            from += len;
        }
        Ok(())
    }

    /// How many of the first rows of `slice` belong to the open partition, which the first row opens if none is.
    fn open_prefix(&mut self, slice: &Batch) -> Result<usize> {
        let Some(keys) = self.keys(slice)? else { return Ok(slice.num_rows()) };
        for row in 0..slice.num_rows() {
            let key = keys.row(row);
            match &self.open_key {
                Some(open) if open.row() == key => {}
                Some(_) => return Ok(row),
                None => self.open_key = Some(key.owned()),
            }
        }
        Ok(slice.num_rows())
    }

    /// Gives the rows the stream answered, coalesced into batches of `batch_rows` rows so they do not depend on the
    /// budget.
    fn emit(&mut self, out: Option<Batch>, env: &StatementEnv) -> Result<()> {
        let Some(out) = out else { return Ok(()) };
        let coalescer = self
            .coalescer
            .get_or_insert_with(|| BatchCoalescer::new(Rc::clone(&self.schema), env.batch_rows));
        coalescer.push_batch(out)?;
        while let Some(batch) = coalescer.next_completed_batch() {
            self.ready.push_back(batch);
        }
        Ok(())
    }

    /// Ends the open partition of the stream: the rows whose frames waited for its end get their values.
    fn end_stream(&mut self, env: &StatementEnv) -> Result<()> {
        if let Some(mut stream) = self.stream.take() {
            let empty = RecordBatch::new_empty(Rc::clone(&self.input_schema));
            let out = stream.push(&self.exprs, &empty, true)?;
            self.emit(out, env)?;
        }
        self.open_key = None;
        Ok(())
    }

    /// The step of an operator whose expressions use bounded memory.
    fn step_streaming(
        &mut self,
        budget: &mut Budget,
        input: &mut Inputs,
        env: &StatementEnv,
    ) -> Result<Step> {
        loop {
            if let Some(batch) = self.ready.pop_front() {
                return Ok(Step::Output(batch));
            }
            if self.finished {
                return Ok(Step::Done);
            }
            let (batch, from) = match self.pending.take() {
                Some(pending) => pending,
                None => match input.take(INPUT) {
                    Some(batch) if batch.num_rows() == 0 => continue,
                    Some(batch) => (batch, 0),
                    None if input.is_finished(INPUT) => {
                        self.end_stream(env)?;
                        if let Some(mut coalescer) = self.coalescer.take() {
                            coalescer.finish_buffered_batch()?;
                            while let Some(batch) = coalescer.next_completed_batch() {
                                self.ready.push_back(batch);
                            }
                        }
                        self.finished = true;
                        continue;
                    }
                    None => return Ok(Step::NeedInput(INPUT)),
                },
            };
            if budget.is_exhausted() {
                self.pending = Some((batch, from));
                return Ok(Step::Yield);
            }
            let rows = rows_within(&batch, from, budget);
            if rows == 0 {
                self.pending = Some((batch, from));
                return Ok(Step::Yield);
            }
            let slice = batch.slice(from, rows);
            let taken = self.open_prefix(&slice)?;
            if taken == 0 {
                // The first row opens another partition: the open one ends first.
                self.pending = Some((batch, from));
                self.end_stream(env)?;
                continue;
            }
            budget.charge(taken, rows_bytes(&batch, from, from + taken));
            let mut stream = match self.stream.take() {
                Some(stream) => stream,
                None => PartitionStream::new(
                    self.exprs.len(),
                    &self.input_schema,
                    Rc::clone(&self.schema),
                ),
            };
            let out = stream.push(&self.exprs, &slice.slice(0, taken), false)?;
            self.stream = Some(stream);
            self.emit(out, env)?;
            if from + taken < batch.num_rows() {
                self.pending = Some((batch, from + taken));
            }
        }
    }

    fn step_inner(
        &mut self,
        budget: &mut Budget,
        input: &mut Inputs,
        env: &StatementEnv,
    ) -> Result<Step> {
        if self.streaming {
            return self.step_streaming(budget, input, env);
        }
        loop {
            if let Some(batch) = self.ready.pop_front() {
                return Ok(Step::Output(batch));
            }
            if self.writer.is_busy() {
                if let Some(request) = self.writer.advance(input.take_io())? {
                    return Ok(Step::NeedIo(request));
                }
                continue;
            }
            if self.spill.as_ref().is_some_and(|spill| spill.closed) {
                match self.read_back(budget, input, env)? {
                    Some(step) => return Ok(step),
                    None => continue,
                }
            }
            if self.finished {
                return Ok(Step::Done);
            }
            if self.close_next {
                // A partition is closed at the start of a step: its evaluation is the step's work.
                if budget.spent() > 0 {
                    return Ok(Step::Yield);
                }
                self.close_next = false;
                self.close(budget, env)?;
                continue;
            }
            let (batch, from) = match self.pending.take() {
                Some(pending) => pending,
                None => match input.take(INPUT) {
                    Some(batch) if batch.num_rows() == 0 => continue,
                    Some(batch) => (batch, 0),
                    None if input.is_finished(INPUT) => {
                        if budget.spent() > 0 {
                            return Ok(Step::Yield);
                        }
                        self.finished = true;
                        self.close(budget, env)?;
                        continue;
                    }
                    None => return Ok(Step::NeedInput(INPUT)),
                },
            };
            if budget.is_exhausted() {
                self.pending = Some((batch, from));
                return Ok(Step::Yield);
            }
            let rows = rows_within(&batch, from, budget);
            if rows == 0 {
                self.pending = Some((batch, from));
                return Ok(Step::Yield);
            }
            budget.charge(rows, rows_bytes(&batch, from, from + rows));
            let taken = self.consume(&batch.slice(from, rows), env)?;
            if taken < rows {
                self.close_next = true;
            }
            if from + taken < batch.num_rows() {
                self.pending = Some((batch, from + taken));
            }
        }
    }
}

impl Operator for WindowOperator {
    fn step(&mut self, budget: &mut Budget, input: &mut Inputs, env: &StatementEnv) -> Step {
        self.step_inner(budget, input, env).unwrap_or_else(Step::Failed)
    }

    fn schema(&self) -> SchemaRef {
        Rc::clone(&self.schema)
    }

    fn inputs(&self) -> usize {
        1
    }

    fn name(&self) -> &'static str {
        "Window"
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_columns::account::MemoryAccount;
    use teseladb_columns::array::{Int64Array, StringArray};
    use teseladb_columns::datatypes::DataType;

    use super::*;

    fn batch() -> RecordBatch {
        let schema = Rc::new(Schema::new(vec![
            Field::new("n", DataType::Int64, false),
            Field::new("s", DataType::Utf8, false),
        ]));
        let n: ArrayRef = Rc::new(Int64Array::from_iter_values(0..1_000));
        let s: ArrayRef = Rc::new(StringArray::from_iter_values((0..1_000).map(|v| v.to_string())));
        RecordBatch::try_new(schema, vec![n, s]).expect("a batch")
    }

    #[test]
    fn the_slices_of_one_batch_held_weigh_what_the_batch_held_whole_weighs() {
        let env = StatementEnv::new(1_700_000_000_000_000, 42, MemoryAccount::new(1 << 34));
        let batch = batch();
        let mut whole =
            WindowOperator::try_new(Vec::new(), Vec::new(), batch.schema()).expect("an operator");
        assert_eq!((whole.name(), whole.inputs(), whole.schema()), ("Window", 1, batch.schema()));
        whole.hold(batch.clone(), &env).expect("held");

        // The same rows held as the budget cuts them: ten slices of the same batch.
        let mut sliced =
            WindowOperator::try_new(Vec::new(), Vec::new(), batch.schema()).expect("an operator");
        for from in (0..1_000).step_by(100) {
            sliced.hold(batch.slice(from, 100), &env).expect("held");
        }

        assert!(whole.held.memory_usage() > 8_000);
        assert_eq!(sliced.held.memory_usage(), whole.held.memory_usage());
        assert!(sliced.spill.is_none());
    }

    /// A sum over `frame`, ordered by `n`, over rows of `schema`.
    fn sum_over(
        schema: &SchemaRef,
        frame: teseladb_sqlplan::expr::WindowFrame,
    ) -> Rc<dyn crate::physical_expr::window::WindowExpr> {
        use teseladb_sqlfn::aggregate::sum::sum_udaf;
        use teseladb_sqlplan::expr::WindowFunctionDefinition;

        use crate::physical_expr::PhysicalSortExpr;
        use crate::physical_expr::expressions::Column;
        use crate::window::expr::create_window_expr;

        let order = [PhysicalSortExpr::new_default(Rc::new(Column::new("n", 0)))];
        let value: Rc<dyn PhysicalExpr> = Rc::new(Column::new("n", 0));
        create_window_expr(
            &WindowFunctionDefinition::AggregateUDF(sum_udaf()),
            "total".to_owned(),
            &[value],
            &order,
            Rc::new(frame),
            Rc::clone(schema),
            false,
            false,
            None,
        )
        .expect("a window expression")
    }

    /// The rows the operator of `expr` gives over `batches` with steps of `units` units.
    fn run(
        expr: &Rc<dyn crate::physical_expr::window::WindowExpr>,
        schema: &SchemaRef,
        batches: Vec<RecordBatch>,
        units: u64,
    ) -> Vec<String> {
        use crate::driver::{Driver, Node};
        use crate::source::BatchSource;

        let operator =
            WindowOperator::try_new(vec![Rc::clone(expr)], Vec::new(), Rc::clone(schema))
                .expect("an operator");
        let source = Node::leaf(Box::new(BatchSource::new(Rc::clone(schema), batches)));
        let mut root = Node::new(Box::new(operator), vec![source]);
        let env = StatementEnv::new(1_700_000_000_000_000, 42, MemoryAccount::new(1 << 34));
        let out = Driver::with_units(&env, units).run(&mut root).expect("rows");
        let mut rows = Vec::new();
        for batch in &out {
            let n = batch.column(0).as_any().downcast_ref::<Int64Array>().expect("n");
            let total = batch.column(2);
            for row in 0..batch.num_rows() {
                let value = teseladb_sqlplan::common::ScalarValue::try_from_array(total, row)
                    .expect("a value");
                rows.push(format!("{}|{value}", n.value(row)));
            }
        }
        rows
    }

    #[test]
    fn empty_batches_and_rows_wider_than_a_step_give_the_rows_of_one_whole_step() {
        use teseladb_sqlplan::common::ScalarValue;
        use teseladb_sqlplan::expr::{WindowFrame, WindowFrameBound, WindowFrameUnits};

        // Rows of 4 KiB each: a step of a few units pays for one at most.
        let schema = Rc::new(Schema::new(vec![
            Field::new("n", DataType::Int64, false),
            Field::new("s", DataType::Utf8, false),
        ]));
        let rows = |range: std::ops::Range<i64>| {
            let n: ArrayRef = Rc::new(Int64Array::from_iter_values(range.clone()));
            let s: ArrayRef =
                Rc::new(StringArray::from_iter_values(range.map(|v| v.to_string().repeat(4096))));
            RecordBatch::try_new(Rc::clone(&schema), vec![n, s]).expect("a batch")
        };
        let empty = RecordBatch::new_empty(Rc::clone(&schema));
        let batches = vec![empty.clone(), rows(0..20), empty.clone(), rows(20..40), empty.clone()];
        // A bounded frame is streamed; a frame to the end of the partition is held.
        let bounded = WindowFrame::new_bounds(
            WindowFrameUnits::Rows,
            WindowFrameBound::Preceding(ScalarValue::UInt64(Some(1))),
            WindowFrameBound::CurrentRow,
        );
        let to_the_end = WindowFrame::new_bounds(
            WindowFrameUnits::Rows,
            WindowFrameBound::Preceding(ScalarValue::UInt64(Some(1))),
            WindowFrameBound::Following(ScalarValue::UInt64(None)),
        );
        for frame in [bounded, to_the_end] {
            let expr = sum_over(&schema, frame);
            let whole = run(&expr, &schema, batches.clone(), u64::MAX / 4);
            assert_eq!(whole.len(), 40);
            for units in [1, 3, 97] {
                assert_eq!(run(&expr, &schema, batches.clone(), units), whole, "{units}");
            }
            // An input of empty batches only gives no rows.
            assert!(run(&expr, &schema, vec![empty.clone(), empty.clone()], 97).is_empty());
            assert!(run(&expr, &schema, Vec::new(), 97).is_empty());
        }
    }

    #[test]
    fn a_partition_over_the_limit_that_cannot_be_spilled_ends_with_146() {
        use teseladb_sqlfn::aggregate::sum::sum_udaf;
        use teseladb_sqlplan::common::ScalarValue;
        use teseladb_sqlplan::expr::{
            WindowFrame, WindowFrameBound, WindowFrameUnits, WindowFunctionDefinition,
        };

        use crate::driver::{Driver, Node};
        use crate::physical_expr::PhysicalSortExpr;
        use crate::physical_expr::expressions::Column;
        use crate::source::BatchSource;
        use crate::window::expr::create_window_expr;

        let batch = batch();
        let schema = batch.schema();
        // A range frame by an offset over two order keys: no pass of a spilled partition knows where it starts, so
        // the partition is held whole, and the frame reaches its end, so it is not streamed.
        let order = [
            PhysicalSortExpr::new_default(Rc::new(Column::new("n", 0))),
            PhysicalSortExpr::new_default(Rc::new(Column::new("s", 1))),
        ];
        let frame = Rc::new(WindowFrame::new_bounds(
            WindowFrameUnits::Range,
            WindowFrameBound::Preceding(ScalarValue::Int64(Some(1))),
            WindowFrameBound::Following(ScalarValue::Int64(None)),
        ));
        let value: Rc<dyn PhysicalExpr> = Rc::new(Column::new("n", 0));
        let sum = create_window_expr(
            &WindowFunctionDefinition::AggregateUDF(sum_udaf()),
            "total".to_owned(),
            &[value],
            &order,
            frame,
            Rc::clone(&schema),
            false,
            false,
            None,
        )
        .expect("a window expression");
        let operator = WindowOperator::try_new(vec![sum], Vec::new(), Rc::clone(&schema))
            .expect("an operator");
        assert!(!operator.can_spill && !operator.streaming);
        let source = Node::leaf(Box::new(BatchSource::new(Rc::clone(&schema), vec![batch])));
        let mut root = Node::new(Box::new(operator), vec![source]);
        let env = StatementEnv::new(1_700_000_000_000_000, 42, MemoryAccount::new(1 << 34))
            .with_operator_memory_limit(1024);
        let error = Driver::with_units(&env, 97).run(&mut root).expect_err("past the limit");
        assert_eq!(error::code_of(&error), Some(error::EXCEEDED_MEMORY_LIMIT), "{error}");
    }
}
