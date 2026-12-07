// Origin: 5bd9c54a0c18898d6a14b967db0b3217c7d96400201ee21021d4f93f0c3ba36a
// Origin: 7a2782ee17be74d1fe508f42d38d011361a00fef3a840c74eda5273816519504
//! AttnLSTM (026 T268, FR-117), from the original's `DeepCpuAttnLstmOp` (`deep_cpu_attn_lstm.cc`,
//! `deep_cpu_attn_lstm.h` of `contrib_ops/cpu/attnlstm`): an LSTM whose input at each step is followed by the state
//! of a Bahdanau attention over a memory, per direction with its own weights (the first half of each weight for the
//! forward direction of a bidirectional node, the second for the reverse one). The checks of the inputs and their
//! reasons are the original's. The original registers double and then refuses it in `Compute`; so does this kernel.

use teseladb_infer::exec::{KernelContext, KernelError, KernelInfo, OpKernel};
use teseladb_infer::tensor::{DataType, Tensor};
use teseladb_infer_math::platform::FloatKernel;

use super::attention_wrapper::AttentionWrapper;
use super::bahdanau_attention::BahdanauAttention;
use super::uni_dir_attn_lstm::{DirectionOutputs, UniDirectionalAttnLstm};
use crate::nn::conv::conv_attributes::{dims_string, invalid, signed_dims};
use crate::nn::conv::convolution::shape_of;
use crate::rnn::deepcpu::GateActivation;
use crate::rnn::gru::read_activations;
use crate::rnn::helpers::{ActivationEntry, Direction, make_direction};

/// The index of the first input of the attention.
const FIRST_ATTN_INPUT: usize = 8;

/// The kernel of AttnLSTM.
struct DeepCpuAttnLstmOp {
    direction: Direction,
    num_directions: usize,
    hidden_size: usize,
    clip: f32,
    input_forget: bool,
    activations: Vec<ActivationEntry>,
    kernel: FloatKernel,
}

pub(super) fn create(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    let clip = info.attr_float_or("clip", f32::MAX)?;
    let direction = info.attr_string("direction")?;
    let hidden_size = info.attr_int("hidden_size")?;
    if hidden_size <= 0 {
        return Err(invalid("hidden_size must be greater than 0"));
    }
    if clip <= 0.0 {
        return Err(invalid("clip must be greater than 0"));
    }
    let input_forget = info.attr_int_or("input_forget", 0)? != 0;
    let direction = make_direction(&String::from_utf8_lossy(direction))?;
    let num_directions = if direction == Direction::Bidirectional { 2 } else { 1 };
    let activations = read_activations(info, num_directions, &["sigmoid", "tanh", "tanh"])?;
    Ok(Box::new(DeepCpuAttnLstmOp {
        direction,
        num_directions,
        hidden_size: hidden_size as usize,
        clip,
        input_forget,
        activations,
        kernel: crate::cpu::float_kernel(info),
    }))
}

/// The dimensions of an optional input.
fn dims_of(t: Option<&Tensor<'_>>) -> Option<Vec<i64>> {
    t.map(|t| signed_dims(t.shape()))
}

/// The inputs `ValidateInputs` checks, by their dimensions, and the lengths it reads.
struct Shapes {
    x: Vec<i64>,
    w: Vec<i64>,
    r: Vec<i64>,
    b: Option<Vec<i64>>,
    sequence_lens: Option<Vec<i64>>,
    initial_h: Option<Vec<i64>>,
    initial_c: Option<Vec<i64>>,
    p: Option<Vec<i64>>,
    query_layer: Vec<i64>,
    memory_layer: Vec<i64>,
    v: Vec<i64>,
    memory: Vec<i64>,
    memory_seq_lens: Option<Vec<i64>>,
    attn_layer: Option<Vec<i64>>,
}

impl DeepCpuAttnLstmOp {
    /// The original's `ValidateInputs`, `ValidateRnnInputsWithExtraInputFromState` included.
    fn validate_inputs(
        &self,
        s: &Shapes,
        (sequence_lens, memory_seq_lens): (Option<&[i32]>, Option<&[i32]>),
    ) -> Result<(), KernelError> {
        let nd = self.num_directions as i64;
        let hidden = self.hidden_size as i64;
        let batch_size = s.x.get(1).copied().unwrap_or(0);
        // Check memory of [batch_size, max_memory_step, memory_depth_], its sequence length of [batch_size]
        if s.memory.len() != 3 || s.memory[0] != batch_size {
            return Err(invalid(format!(
                "Attention mechanism memory shape error! Expected: {{{batch_size}}}, actural: {}",
                dims_string(&s.memory)
            )));
        }
        let (max_memory_step, memory_depth) = (s.memory[1], s.memory[2]);
        if let Some(shape) = &s.memory_seq_lens {
            if shape.len() != 1 || shape[0] != batch_size {
                return Err(invalid(format!(
                    "Attention mechanism memory sequence lengths must have shape {{{batch_size}}}, actural: {}",
                    dims_string(shape)
                )));
            }
            if let Some(&len) = memory_seq_lens
                .unwrap_or(&[])
                .iter()
                .find(|&&len| len <= 0 || i64::from(len) > max_memory_step)
            {
                return Err(invalid(format!(
                    "Attention mechanism memory sequence lengths value must in (0, {max_memory_step}], while \
                     {len} found!"
                )));
            }
        }
        // Check memory layer weights of [num_directions, memory_depth, am_attn_size]
        let ml = &s.memory_layer;
        if ml.len() != 3 || ml[0] != nd || ml[1] != memory_depth {
            return Err(invalid(format!(
                "Attention memory layer weight shape error! Expected:{{{nd},{memory_depth}, am_attn_size}}, Got:{}",
                dims_string(ml)
            )));
        }
        let am_attn_size = ml[2];
        // check query layer weights of [num_directions, query_depth(hidden_size of lstm), am_attn_size]
        let ql = &s.query_layer;
        if ql.len() != 3 || ql[0] != nd || ql[1] != hidden || ql[2] != am_attn_size {
            return Err(invalid(format!(
                "Attention query layer weight shape error! Expected:{{{nd}, {hidden}, {am_attn_size}}}, Got: {}",
                dims_string(ql)
            )));
        }
        // check attention v for [num_directions, am_attn_size]
        if s.v.len() != 2 || s.v[0] != nd || s.v[1] != am_attn_size {
            return Err(invalid(format!(
                "Attention v weight shape error! Expected:{{{nd}, {am_attn_size}}}. Got: {}",
                dims_string(&s.v)
            )));
        }
        // Check attention layer weights for [num_directions, memory_depth+cell_hidden_size, aw_attn_size]
        let mut aw_attn_size = memory_depth;
        if let Some(al) = &s.attn_layer {
            if al.len() != 3 || al[0] != nd || al[1] != memory_depth + hidden {
                return Err(invalid(format!(
                    "Attention layer weight shape error! Expected: {{{nd}, {}, aw_attn_size}}. Got:{}",
                    memory_depth + hidden,
                    dims_string(al)
                )));
            }
            aw_attn_size = al[2];
        }
        self.validate_rnn_inputs(s, sequence_lens, aw_attn_size)?;
        for (name, shape, second) in
            [("initial_c", &s.initial_c, batch_size), ("P", &s.p, 3 * hidden)]
        {
            let Some(shape) = shape else { continue };
            let expected: Vec<i64> =
                if name == "P" { vec![nd, second] } else { vec![nd, second, hidden] };
            if *shape != expected {
                let text: Vec<String> = expected.iter().map(ToString::to_string).collect();
                return Err(invalid(format!(
                    "Input {name} must have shape {{{}}}. Actual:{}",
                    text.join(","),
                    dims_string(shape)
                )));
            }
        }
        Ok(())
    }

    /// The original's `ValidateRnnInputsWithExtraInputFromState` with 4 gates.
    fn validate_rnn_inputs(
        &self,
        s: &Shapes,
        sequence_lens: Option<&[i32]>,
        extra_input_size: i64,
    ) -> Result<(), KernelError> {
        let (nd, hidden, multiplier) = (self.num_directions as i64, self.hidden_size as i64, 4);
        let x = &s.x;
        if x.len() != 3 {
            return Err(invalid(format!(
                "Input X must have 3 dimensions only. Actual:{}",
                dims_string(x)
            )));
        }
        let (seq_length, batch_size, input_size) = (x[0], x[1], x[2] + extra_input_size);
        let w = &s.w;
        if w.len() != 3 || w[0] != nd || w[1] != hidden * multiplier || w[2] != input_size {
            return Err(invalid(format!(
                "Input W must have shape {{{nd},{multiplier}*{hidden},{input_size}}}. Actual:{}",
                dims_string(w)
            )));
        }
        let r = &s.r;
        if r.len() != 3 || r[0] != nd || r[1] != hidden * multiplier || r[2] != hidden {
            return Err(invalid(format!(
                "Input R must have shape {{{nd},{multiplier}*{hidden},{hidden}}}. Actual:{}",
                dims_string(r)
            )));
        }
        if let Some(b) = &s.b
            && (b.len() != 2 || b[0] != nd || b[1] != 2 * multiplier * hidden)
        {
            return Err(invalid(format!(
                "Input B must have shape {{{nd},{}*{hidden}}}. Actual:{}",
                2 * multiplier,
                dims_string(b)
            )));
        }
        if let Some(shape) = &s.sequence_lens {
            if shape.len() != 1 || shape[0] != batch_size {
                return Err(invalid(format!(
                    "Input sequence_lens must have shape {{{batch_size}}}. Actual:{}",
                    dims_string(shape)
                )));
            }
            if sequence_lens
                .unwrap_or(&[])
                .iter()
                .any(|&len| len <= 0 || i64::from(len) > seq_length)
            {
                return Err(invalid(format!(
                    "Invalid value/s in sequence_lens. All values must be > 0 and < seq_length. \
                     seq_length={seq_length}"
                )));
            }
        }
        if let Some(h) = &s.initial_h
            && (h.len() != 3 || h[0] != nd || h[1] != batch_size || h[2] != hidden)
        {
            return Err(invalid(format!(
                "Input initial_h must have shape {{{nd},{batch_size},{hidden}}}. Actual:{}",
                dims_string(h)
            )));
        }
        Ok(())
    }
}

/// The `f32` data of an optional input, empty without it.
fn data_or_empty<'a>(t: Option<&'a Tensor<'_>>) -> Result<&'a [f32], KernelError> {
    Ok(t.map(Tensor::as_slice::<f32>).transpose()?.unwrap_or(&[]))
}

/// The half `d` of `data` when the node has two directions, all of it otherwise; empty stays empty.
fn half(data: &[f32], d: usize, num_directions: usize) -> &[f32] {
    let size = data.len() / num_directions;
    &data[d * size..(d + 1) * size]
}

impl OpKernel for DeepCpuAttnLstmOp {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let x = ctx.required_input(0)?;
        match x.dtype() {
            DataType::F32 => {}
            DataType::F64 => return Err(invalid("LSTM operator does not support double yet")),
            other => {
                return Err(invalid(format!("Invalid data type for LSTM operator of {other}")));
            }
        }
        let (w, r) = (ctx.required_input(1)?, ctx.required_input(2)?);
        let (b, sequence_lens, initial_h, initial_c, p) =
            (ctx.input(3), ctx.input(4), ctx.input(5), ctx.input(6), ctx.input(7));
        let query_layer = ctx.required_input(FIRST_ATTN_INPUT)?;
        let memory_layer = ctx.required_input(FIRST_ATTN_INPUT + 1)?;
        let v = ctx.required_input(FIRST_ATTN_INPUT + 2)?;
        let memory = ctx.required_input(FIRST_ATTN_INPUT + 3)?;
        let memory_seq_lens = ctx.input(FIRST_ATTN_INPUT + 4);
        let attn_layer = ctx.input(FIRST_ATTN_INPUT + 5);

        let shapes = Shapes {
            x: signed_dims(x.shape()),
            w: signed_dims(w.shape()),
            r: signed_dims(r.shape()),
            b: dims_of(b),
            sequence_lens: dims_of(sequence_lens),
            initial_h: dims_of(initial_h),
            initial_c: dims_of(initial_c),
            p: dims_of(p),
            query_layer: signed_dims(query_layer.shape()),
            memory_layer: signed_dims(memory_layer.shape()),
            v: signed_dims(v.shape()),
            memory: signed_dims(memory.shape()),
            memory_seq_lens: dims_of(memory_seq_lens),
            attn_layer: dims_of(attn_layer),
        };
        let lens = sequence_lens.map(Tensor::as_slice::<i32>).transpose()?;
        let mem_lens = memory_seq_lens.map(Tensor::as_slice::<i32>).transpose()?;
        self.validate_inputs(&shapes, (lens, mem_lens))?;

        let (nd, hidden) = (self.num_directions, self.hidden_size);
        let (seq_length, batch_size, input_size) =
            (shapes.x[0] as usize, shapes.x[1] as usize, shapes.x[2] as usize);
        let max_memory_step = shapes.memory[1] as usize;
        let memory_depth = shapes.memory_layer[1] as usize;
        let am_attn_size = shapes.memory_layer[2] as usize;
        let query_depth = shapes.query_layer[1] as usize;
        let attn_layer_depth = shapes.attn_layer.as_ref().map_or(0, |s| s[2] as usize);

        let frame = batch_size * hidden;
        let y_dims = [seq_length as i64, nd as i64, batch_size as i64, hidden as i64];
        let state_dims = [nd as i64, batch_size as i64, hidden as i64];
        let produce_y = ctx.output(0, shape_of(&y_dims)?)?.is_some();
        let mut y = vec![0.0f32; if produce_y { seq_length * nd * frame } else { 0 }];
        let mut y_h = vec![0.0f32; nd * frame];
        let mut y_c = vec![0.0f32; nd * frame];

        let x_data = x.as_slice::<f32>()?;
        let (w_data, r_data) = (w.as_slice::<f32>()?, r.as_slice::<f32>()?);
        let (b_data, p_data) = (data_or_empty(b)?, data_or_empty(p)?);
        let (h0, c0) = (data_or_empty(initial_h)?, data_or_empty(initial_c)?);
        let (v_data, ql_data, ml_data) =
            (v.as_slice::<f32>()?, query_layer.as_slice::<f32>()?, memory_layer.as_slice::<f32>()?);
        let memory_data = memory.as_slice::<f32>()?;
        let aw_data = data_or_empty(attn_layer)?;

        for d in 0..nd {
            let direction = match self.direction {
                Direction::Bidirectional if d == 0 => Direction::Forward,
                Direction::Bidirectional => Direction::Reverse,
                other => other,
            };
            let mut mechanism = BahdanauAttention::new(
                (batch_size, max_memory_step, memory_depth, query_depth, am_attn_size),
                (half(v_data, d, nd), half(ql_data, d, nd), half(ml_data, d, nd)),
                self.kernel,
            );
            mechanism.prepare_memory(memory_data, mem_lens)?;
            let wrapper = AttentionWrapper::new(
                (batch_size, memory_depth, attn_layer_depth, hidden),
                mechanism,
                half(aw_data, d, nd),
                self.kernel,
            );
            let mut lstm = UniDirectionalAttnLstm {
                seq_length,
                batch_size,
                input_size,
                hidden_size: hidden,
                direction,
                input_forget: self.input_forget,
                clip: self.clip,
                bias: half(b_data, d, nd),
                peepholes: half(p_data, d, nd),
                initial_states: (half(h0, d, nd), half(c0, d, nd)),
                activations: (
                    GateActivation::new(&self.activations[3 * d])?,
                    GateActivation::new(&self.activations[3 * d + 1])?,
                    GateActivation::new(&self.activations[3 * d + 2])?,
                ),
                attention_wrapper: wrapper,
                kernel: self.kernel,
            };
            let outputs = if produce_y { Some(&mut y[d * frame..]) } else { None };
            lstm.compute(
                x_data,
                lens,
                nd,
                (half(w_data, d, nd), half(r_data, d, nd)),
                DirectionOutputs {
                    outputs,
                    final_hidden_state: &mut y_h[d * frame..(d + 1) * frame],
                    final_cell_state: &mut y_c[d * frame..(d + 1) * frame],
                },
            )?;
        }
        for (index, data, dims) in
            [(0, &y, &y_dims[..]), (1, &y_h, &state_dims[..]), (2, &y_c, &state_dims[..])]
        {
            if let Some(t) = ctx.output(index, shape_of(dims)?)? {
                t.as_mut_slice::<f32>()?.copy_from_slice(data);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
#[path = "deep_cpu_attn_lstm_shape_tests.rs"]
mod shape_tests;
