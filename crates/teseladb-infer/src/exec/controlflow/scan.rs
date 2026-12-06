// Origin: 3f1d6ea60f3d649e29c537f7b208991d737cdd10f50c2e775e8c038c7e988106
// Origin: 82617878dbe1fd0e56da890ae2d74cdbde760e633f6b61587567da52c308dae6
// Origin: 25f0ee7b8336a861813f5399b0b3090d797dd30de1a5903f0bf46e1cc9a07bb7
// Origin: 782ef6dcd2a59fc815afe561ed52956d3c9ad3d2c6de360aa82839202e98d499
// Origin: 5c440b9aa248b92a5cbe3294301864d3f81f3415e0fc6d9507b4396c5e85e0b4
//! `Scan` (026 FR-117, FR-122), from the original's `Scan<8>` (`scan_8.cc`), `Scan<9>` (`scan_9.cc`) and their common
//! part (`scan_utils.cc`).
//!
//! The body runs once per entry of the sequence: it gets the loop state and one entry of each scan input, and gives the
//! next loop state and one entry of each scan output. At the end the loop state is the node's first outputs and each
//! scan output holds its entries along the sequence axis.
//!
//! - Opset 8: every input and output has a batch axis first; the optional first input `sequence_lens` gives the length
//!   of each batch entry's sequence, the second axis of the scan inputs. Entries past a short sequence are zero in the
//!   scan outputs. `directions` reverses scan inputs.
//! - Opset 9 and later: no batch axis. `scan_input_axes` and `scan_output_axes` say which axis is the sequence, and
//!   `scan_input_directions` and `scan_output_directions` reverse scan inputs and outputs.

use super::{
    check_body_inputs, declared_dims, entry, handle_negative_axis, info_subgraph, place,
    release_all, set_outputs, shape, subgraph, transpose,
};
use crate::exec::frame::copy_tensor;
use crate::exec::kernel::{KernelContext, KernelError, KernelInfo, OpKernel};
use crate::model::Graph;
use crate::tensor::{JobMemory, Tensor};

const BODY: &str = "body";
/// The first version of the operator without a batch axis.
const FIRST_VERSION_WITHOUT_BATCH: i64 = 9;

/// The kernel of `Scan`.
#[derive(Debug)]
pub struct Scan {
    /// Opset 8, with a batch axis and `sequence_lens`.
    v8: bool,
    /// Loop state values.
    state: usize,
    /// Scan inputs.
    scan_inputs: usize,
    /// Per scan input, whether it runs in reverse.
    input_reverse: Vec<bool>,
    /// Per scan output, whether it is written in reverse (opset 9 and later).
    output_reverse: Vec<bool>,
    /// Per scan input, its sequence axis as the attribute gives it (opset 9 and later).
    input_axes: Vec<i64>,
    /// Per scan output, its sequence axis as the attribute gives it (opset 9 and later).
    output_axes: Vec<i64>,
}

/// The directions of attribute `name` for `count` values: 0 forward, 1 reverse, all forward without it (the original's
/// `ReadDirections`).
fn read_directions(
    info: &KernelInfo<'_>,
    name: &str,
    count: usize,
) -> Result<Vec<bool>, KernelError> {
    let Some(_) = info.attribute(name) else { return Ok(vec![false; count]) };
    let values = info.attr_ints(name)?;
    if values.len() != count {
        return Err(KernelError::Invalid(format!(
            "Number of entries in '{name}' was {} but expected {count}",
            values.len()
        )));
    }
    if values.iter().any(|&d| d != 0 && d != 1) {
        return Err(KernelError::Invalid(format!(
            "Invalid values in '{name}'. 0 == forward. 1 == reverse."
        )));
    }
    Ok(values.iter().map(|&d| d == 1).collect())
}

/// The axes of attribute `name` for `count` values, all 0 without it.
fn read_axes(info: &KernelInfo<'_>, name: &str, count: usize) -> Result<Vec<i64>, KernelError> {
    let Some(_) = info.attribute(name) else { return Ok(vec![0; count]) };
    let values = info.attr_ints(name)?;
    if values.len() != count {
        return Err(KernelError::Invalid(format!(
            "Number of entries in '{name}' was {} but expected {count}",
            values.len()
        )));
    }
    Ok(values.to_vec())
}

/// Builds the kernel of a `Scan` node from its attributes, as the original's `Init`.
///
/// # Errors
///
/// [`KernelError::MissingAttribute`] without a body or `num_scan_inputs`, and [`KernelError::Invalid`] for directions
/// or axes that do not match the inputs and outputs.
pub fn create(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    let body = info_subgraph(info, BODY)?;
    let v8 = info.def().since_version().0 < FIRST_VERSION_WITHOUT_BATCH;
    let value = info.attr_int("num_scan_inputs")?;
    let scan_inputs = usize::try_from(value)
        .map_err(|_| KernelError::Invalid("a negative num_scan_inputs".into()))?;
    let variadic = info.input_count().saturating_sub(usize::from(v8));
    // The original's `ValidateNumScanInputs` of 1.31.1: one scan input at least, and no more than the inputs.
    if scan_inputs == 0 || scan_inputs > variadic {
        return Err(KernelError::Invalid(format!(
            "Invalid 'num_scan_inputs' of {value}. Value must be between 1 and {variadic}"
        )));
    }
    // From opset 9 the inputs of the node map one to one onto the body's; the session checks them after the kernel.
    if !v8 {
        check_body_inputs(info, body)?;
    }
    let state = variadic - scan_inputs;
    let scan_outputs = info.output_count().checked_sub(state).ok_or_else(|| {
        KernelError::Invalid("the node has fewer outputs than loop state values".into())
    })?;
    let scan = if v8 {
        Scan {
            v8,
            state,
            scan_inputs,
            input_reverse: read_directions(info, "directions", scan_inputs)?,
            output_reverse: vec![false; scan_outputs],
            input_axes: vec![0; scan_inputs],
            output_axes: vec![0; scan_outputs],
        }
    } else {
        Scan {
            v8,
            state,
            scan_inputs,
            input_reverse: read_directions(info, "scan_input_directions", scan_inputs)?,
            output_reverse: read_directions(info, "scan_output_directions", scan_outputs)?,
            input_axes: read_axes(info, "scan_input_axes", scan_inputs)?,
            output_axes: read_axes(info, "scan_output_axes", scan_outputs)?,
        }
    };
    Ok(Box::new(scan))
}

/// The name of input `i` of `body`.
fn input_name(body: &Graph, i: usize) -> String {
    body.inputs.get(i).and_then(|&v| body.value(v)).map_or_else(String::new, |x| x.name.clone())
}

/// What one sequence gives: the loop state after its last entry (`None` with no entry) and the entries of each scan
/// output, in the order they were computed.
struct Sequence {
    state: Option<Vec<Tensor<'static>>>,
    outputs: Vec<Vec<Tensor<'static>>>,
}

impl Sequence {
    fn release(self, memory: &mut JobMemory) {
        release_all(self.state.into_iter().flatten(), memory);
        for list in self.outputs {
            release_all(list, memory);
        }
    }
}

impl Scan {
    /// Runs the body over `len` entries of `inputs` (each with the sequence on axis 0) from `state` (the original's
    /// `IterateSequence`); a reversed input is read from entry `len - 1` down.
    fn iterate(
        &self,
        ctx: &mut KernelContext<'_>,
        state: &[&Tensor<'_>],
        inputs: &[&Tensor<'_>],
        len: usize,
        scan_outputs: usize,
    ) -> Result<Sequence, KernelError> {
        let mut seq =
            Sequence { state: None, outputs: (0..scan_outputs).map(|_| Vec::new()).collect() };
        for t in 0..len {
            let mut entries = Vec::with_capacity(inputs.len());
            let mut failed = None;
            for (j, input) in inputs.iter().enumerate() {
                let index = if self.input_reverse[j] { len - 1 - t } else { t };
                match entry(input, index, ctx.memory()) {
                    Ok(e) => entries.push(e),
                    Err(e) => {
                        failed = Some(e);
                        break;
                    }
                }
            }
            let ran = match failed {
                Some(e) => Err(e),
                None => {
                    let mut feeds: Vec<&Tensor<'_>> = match &seq.state {
                        Some(s) => s.iter().collect(),
                        None => state.to_vec(),
                    };
                    feeds.extend(entries.iter());
                    ctx.run_subgraph(BODY, &feeds)
                }
            };
            release_all(entries, ctx.memory());
            let outputs = match ran {
                Ok(o) => o,
                Err(e) => {
                    seq.release(ctx.memory());
                    return Err(e);
                }
            };
            let mut outputs = outputs.into_iter();
            let next: Vec<Tensor<'static>> = outputs.by_ref().take(self.state).collect();
            if let Some(old) = seq.state.replace(next) {
                release_all(old, ctx.memory());
            }
            for (list, o) in seq.outputs.iter_mut().zip(outputs) {
                list.push(o);
            }
        }
        Ok(seq)
    }

    /// The dimensions of one entry of scan output `j` of the body: those of its first entry, or those the body declares.
    fn entry_dims(
        body: &Graph,
        state: usize,
        j: usize,
        entries: &[&[Tensor<'static>]],
    ) -> Vec<usize> {
        entries
            .iter()
            .find_map(|list| list.first())
            .map(|t| t.shape().dims().to_vec())
            .or_else(|| declared_dims(body, body.outputs[state + j]))
            .unwrap_or_default()
    }

    fn compute_v9(&self, ctx: &mut KernelContext<'_>, body: &Graph) -> Result<(), KernelError> {
        let outputs = ctx.output_count();
        if body.outputs.len() != outputs {
            return Err(KernelError::Invalid(format!(
                "Subgraph in 'body' produces {} outputs but Scan expects {outputs}",
                body.outputs.len()
            )));
        }
        let mut axes = Vec::with_capacity(self.scan_inputs);
        let mut len: Option<usize> = None;
        for i in 0..self.scan_inputs {
            let input = ctx.required_input(self.state + i)?;
            let rank = input.shape().rank();
            let axis = handle_negative_axis(self.input_axes[i], rank).ok_or_else(|| {
                KernelError::Invalid(format!(
                    "Invalid value in scan_input_axes for input {i} of {}. Input tensor rank was {rank}",
                    self.input_axes[i]
                ))
            })?;
            let this = input.shape().dims()[axis];
            match len {
                None => len = Some(this),
                Some(l) if l != this => {
                    return Err(KernelError::Invalid(format!(
                        "Scan inputs have inconsistent sequence lengths. Previous value was {l} but input '{}' \
                         dimension {axis} has length of {this}",
                        input_name(body, self.state + i)
                    )));
                }
                Some(_) => {}
            }
            axes.push(axis);
        }
        let len = len.unwrap_or(0);
        // The scan inputs with their sequence on axis 0: those on another axis are transposed.
        let mut transposed: Vec<Option<Tensor<'static>>> = Vec::with_capacity(self.scan_inputs);
        for (i, &axis) in axes.iter().enumerate() {
            if axis == 0 {
                transposed.push(None);
                continue;
            }
            let input = ctx.required_input(self.state + i)?;
            let rank = input.shape().rank();
            let perm: Vec<usize> =
                std::iter::once(axis).chain((0..rank).filter(|&a| a != axis)).collect();
            match transpose(input, &perm, ctx.memory()) {
                Ok(t) => transposed.push(Some(t)),
                Err(e) => {
                    release_all(transposed.into_iter().flatten(), ctx.memory());
                    return Err(e);
                }
            }
        }
        let state: Vec<&Tensor<'_>> =
            (0..self.state).map(|i| ctx.required_input(i)).collect::<Result<_, _>>()?;
        let inputs: Vec<&Tensor<'_>> = (0..self.scan_inputs)
            .map(|i| match &transposed[i] {
                Some(t) => Ok(t),
                None => ctx.required_input(self.state + i),
            })
            .collect::<Result<_, _>>()?;
        let ran = self.iterate(ctx, &state, &inputs, len, outputs - self.state);
        release_all(transposed.into_iter().flatten(), ctx.memory());
        let seq = ran?;
        self.finish_v9(ctx, body, len, seq)
    }

    /// The outputs of opset 9 and later from one sequence.
    fn finish_v9(
        &self,
        ctx: &mut KernelContext<'_>,
        body: &Graph,
        len: usize,
        mut seq: Sequence,
    ) -> Result<(), KernelError> {
        let state = match seq.state.take() {
            Some(s) => s,
            None => {
                let mut copies = Vec::with_capacity(self.state);
                for i in 0..self.state {
                    let input = ctx.required_input(i)?;
                    match copy_tensor(input, ctx.memory()) {
                        Ok(t) => copies.push(t),
                        Err(e) => {
                            release_all(copies, ctx.memory());
                            seq.release(ctx.memory());
                            return Err(e.into());
                        }
                    }
                }
                copies
            }
        };
        if let Err(e) = set_outputs(ctx, 0, state) {
            seq.release(ctx.memory());
            return Err(e);
        }
        let lists = std::mem::take(&mut seq.outputs);
        let mut result = Ok(());
        for (j, list) in lists.into_iter().enumerate() {
            if result.is_ok() {
                result = self.scan_output_v9(ctx, body, len, j, &list);
            }
            release_all(list, ctx.memory());
        }
        result
    }

    /// Scan output `j` of opset 9 and later: its entries stacked along axis 0, reversed if asked, then moved to its
    /// output axis.
    fn scan_output_v9(
        &self,
        ctx: &mut KernelContext<'_>,
        body: &Graph,
        len: usize,
        j: usize,
        list: &[Tensor<'static>],
    ) -> Result<(), KernelError> {
        let per = Scan::entry_dims(body, self.state, j, &[list]);
        let per_len: usize = per.iter().product();
        let mut dims = vec![len];
        dims.extend_from_slice(&per);
        let rank = dims.len();
        let axis = handle_negative_axis(self.output_axes[j], rank).ok_or_else(|| {
            KernelError::Invalid(format!(
                "Invalid value in scan_output_axes for output {j} of {}. Output tensor rank was {rank}",
                self.output_axes[j]
            ))
        })?;
        let output = self.state + j;
        let position = |t: usize| if self.output_reverse[j] { len - 1 - t } else { t };
        if axis == 0 {
            let out = ctx.required_output(output, shape(&dims)?)?;
            for (t, value) in list.iter().enumerate() {
                place(out, position(t) * per_len, value)?;
            }
            return Ok(());
        }
        let dtype = ctx.output_type(output).ok_or(KernelError::MissingOutput { index: output })?;
        let mut stacked = Tensor::zeroed(dtype, shape(&dims)?, ctx.memory())?;
        let mut placed = Ok(());
        for (t, value) in list.iter().enumerate() {
            placed = placed.and_then(|()| place(&mut stacked, position(t) * per_len, value));
        }
        let perm: Vec<usize> = (0..rank)
            .map(|i| match i.cmp(&axis) {
                std::cmp::Ordering::Less => i + 1,
                std::cmp::Ordering::Equal => 0,
                std::cmp::Ordering::Greater => i,
            })
            .collect();
        let moved = placed.and_then(|()| transpose(&stacked, &perm, ctx.memory()));
        stacked.release(ctx.memory());
        ctx.set_output(output, moved?)
    }

    fn compute_v8(&self, ctx: &mut KernelContext<'_>, body: &Graph) -> Result<(), KernelError> {
        let outputs = ctx.output_count();
        if body.outputs.len() != outputs {
            return Err(KernelError::Invalid(format!(
                "Subgraph in 'body' produces {} outputs but Scan expects {outputs}",
                body.outputs.len()
            )));
        }
        let mut batch: Option<usize> = None;
        let mut max_len: Option<usize> = None;
        for i in 0..self.state + self.scan_inputs {
            let input = ctx.required_input(1 + i)?;
            let is_state = i < self.state;
            let min_rank = if is_state { 1 } else { 2 };
            let name = || input_name(body, i);
            if input.shape().rank() < min_rank {
                return Err(KernelError::Invalid(format!(
                    "Invalid scan input:{} Expected {min_rank} dimensions or more but input had shape of {}",
                    name(),
                    input.shape()
                )));
            }
            let this = input.shape().dims()[0];
            match batch {
                None => batch = Some(this),
                Some(b) if b != this => {
                    return Err(KernelError::Invalid(format!(
                        "Scan inputs have inconsistent batch size. Previous value was {b} but {} has batch size of \
                         {this}",
                        name()
                    )));
                }
                Some(_) => {}
            }
            if !is_state {
                let this = input.shape().dims()[1];
                match max_len {
                    None => max_len = Some(this),
                    Some(l) if l != this => {
                        return Err(KernelError::Invalid(format!(
                            "Scan inputs have inconsistent sequence lengths. Previous value was {l} but {} has \
                             length of {this}",
                            name()
                        )));
                    }
                    Some(_) => {}
                }
            }
        }
        let batch = batch.unwrap_or(0);
        let max_len = max_len.unwrap_or(0);
        let lens: Vec<usize> = match ctx.input(0) {
            None => vec![max_len; batch],
            Some(t) => {
                if t.len() != batch {
                    return Err(KernelError::Invalid(format!(
                        "sequence_lens length of {} did not match batch size of {batch}",
                        t.len()
                    )));
                }
                let lens = t.as_slice::<i64>()?;
                if !lens.iter().all(|&l| l > 0 && l as usize <= max_len) {
                    return Err(KernelError::Invalid(format!(
                        "Invalid entries in sequence_lens. Max sequence length was {max_len}"
                    )));
                }
                lens.iter().map(|&l| l as usize).collect()
            }
        };
        let mut sequences: Vec<Sequence> = Vec::with_capacity(batch);
        let mut rows: Vec<Tensor<'static>> = Vec::new();
        let result = self.run_batches(ctx, &lens, &mut sequences, &mut rows);
        let result = result.and_then(|()| self.finish_v8(ctx, body, max_len, &sequences, &rows));
        release_all(rows, ctx.memory());
        for s in sequences {
            s.release(ctx.memory());
        }
        result
    }

    /// Runs the sequence of each batch entry; `rows` keeps the batch entry of each loop state input, the starting
    /// state of an entry whose sequence is empty.
    fn run_batches(
        &self,
        ctx: &mut KernelContext<'_>,
        lens: &[usize],
        sequences: &mut Vec<Sequence>,
        rows: &mut Vec<Tensor<'static>>,
    ) -> Result<(), KernelError> {
        let scan_outputs = ctx.output_count() - self.state;
        for (b, &len) in lens.iter().enumerate() {
            let first = rows.len();
            for i in 0..self.state + self.scan_inputs {
                let input = ctx.required_input(1 + i)?;
                rows.push(entry(input, b, ctx.memory())?);
            }
            let (state, inputs) = rows[first..].split_at(self.state);
            let state: Vec<&Tensor<'_>> = state.iter().collect();
            let inputs: Vec<&Tensor<'_>> = inputs.iter().collect();
            let seq = self.iterate(ctx, &state, &inputs, len, scan_outputs)?;
            sequences.push(seq);
            // The scan inputs of this entry are no longer read.
            for t in rows.drain(first + self.state..) {
                t.release(ctx.memory());
            }
        }
        Ok(())
    }

    /// The outputs of opset 8: each loop state with the batch axis first, and each scan output of
    /// `[batch, max_len, ...]` with zeros past a short sequence.
    fn finish_v8(
        &self,
        ctx: &mut KernelContext<'_>,
        body: &Graph,
        max_len: usize,
        sequences: &[Sequence],
        rows: &[Tensor<'static>],
    ) -> Result<(), KernelError> {
        let batch = sequences.len();
        for i in 0..self.state {
            let input = ctx.required_input(1 + i)?;
            let out = ctx.required_output(i, *input.shape())?;
            for (b, seq) in sequences.iter().enumerate() {
                let value = match &seq.state {
                    Some(s) => &s[i],
                    None => &rows[b * self.state + i],
                };
                place(out, b * value.len(), value)?;
            }
        }
        for j in 0..ctx.output_count() - self.state {
            let lists: Vec<&[Tensor<'static>]> =
                sequences.iter().map(|s| s.outputs[j].as_slice()).collect();
            let per = Scan::entry_dims(body, self.state, j, &lists);
            let per_len: usize = per.iter().product();
            let mut dims = vec![batch, max_len];
            dims.extend_from_slice(&per);
            let out = ctx.required_output(self.state + j, shape(&dims)?)?;
            for (b, list) in lists.iter().enumerate() {
                for (t, value) in list.iter().enumerate() {
                    place(out, (b * max_len + t) * per_len, value)?;
                }
            }
        }
        Ok(())
    }
}

impl OpKernel for Scan {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let body = subgraph(ctx.node(), BODY)?;
        if self.v8 { self.compute_v8(ctx, body) } else { self.compute_v9(ctx, body) }
    }
}
