// Origin: 07890fcd8cfc1cbd5487f234f663b4d126ad0d4e0f377b64cf0a2ec20f9a7225
// Origin: 1035066830747c8399529293a7e5a6df784c1cd26df86e3988ed31e0661afb85
// Origin: dcf6574897796e6c8d082243658e62f15577f8815e9411899d670e11954a54b8
//! The attributes and the checks of the inputs of Attention, from the original's `AttentionBase`
//! (`attention_base.h`), with the kinds of mask of `attention_common.h` and the parameters of
//! `attention_parameters.h` that the CPU kernel reads.

use teseladb_infer::exec::{KernelError, KernelInfo};
use teseladb_infer::tensor::{Tensor, TensorShape};

use super::multihead_attention_helper::check_attention_bias;

/// The default of `mask_filter_value`.
const DEFAULT_MASK_FILTER_VALUE: f32 = -10000.0;

/// The original's `AttentionMaskType`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MaskType {
    /// No mask.
    None,
    /// `(B)`: the end of each batch's keys.
    KeySeqLen1d,
    /// `(2B)`: the end and the start of each batch's keys.
    EndStart1d,
    /// `(3B + 2)`: lengths and starts of packed keys, which the CPU kernel does not take.
    KeySeqLenStart1d,
    /// `(B, T)`: 0 or 1 for each key.
    KeyPadding2d,
    /// `(B or 1, 1)`: a mask that masks nothing.
    Dummy2d,
    /// `(B, S, T)`: 0 or 1 for each query and key.
    Attention3d,
    /// `(B, 1, M, M)`: the mask of Megatron, which the CPU kernel does not take.
    Megatron4d,
}

/// The original's `AttentionParameters`, the fields the CPU kernel reads.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Parameters {
    pub(crate) batch_size: usize,
    pub(crate) sequence_length: usize,
    pub(crate) past_sequence_length: usize,
    pub(crate) input_hidden_size: usize,
    pub(crate) hidden_size: usize,
    pub(crate) v_hidden_size: usize,
    pub(crate) head_size: usize,
    pub(crate) v_head_size: usize,
    pub(crate) do_rotary: bool,
    pub(crate) mask_type: MaskType,
}

/// The original's `AttentionBase`: the attributes of the node.
#[derive(Clone, Debug)]
pub(crate) struct AttentionBase {
    pub(crate) num_heads: usize,
    pub(crate) is_unidirectional: bool,
    pub(crate) qkv_hidden_sizes: Vec<i64>,
    pub(crate) require_same_hidden_size: bool,
    pub(crate) past_present_share_buffer: bool,
    pub(crate) do_rotary: bool,
    pub(crate) mask_filter_value: f32,
    pub(crate) scale: f32,
}

fn invalid(message: impl Into<String>) -> KernelError {
    KernelError::Invalid(message.into())
}

impl AttentionBase {
    /// The original's constructor: `num_heads` required and positive, the others with their defaults.
    pub(crate) fn new(
        info: &KernelInfo<'_>,
        require_same_hidden_size: bool,
    ) -> Result<AttentionBase, KernelError> {
        let num_heads = info.attr_int("num_heads")?;
        let num_heads = usize::try_from(num_heads)
            .ok()
            .filter(|&n| n > 0)
            .ok_or_else(|| invalid(format!("num_heads {num_heads} must be positive")))?;
        // The original keeps the number of heads in an `int` (`narrow<int>`).
        if i32::try_from(num_heads).is_err() {
            return Err(invalid("narrowing_error"));
        }
        let qkv_hidden_sizes = if info.attribute("qkv_hidden_sizes").is_some() {
            info.attr_ints("qkv_hidden_sizes")?.to_vec()
        } else {
            Vec::new()
        };
        Ok(AttentionBase {
            num_heads,
            is_unidirectional: info.attr_int_or("unidirectional", 0)? == 1,
            qkv_hidden_sizes,
            require_same_hidden_size,
            past_present_share_buffer: info.attr_int_or("past_present_share_buffer", 0)? != 0,
            do_rotary: info.attr_int_or("do_rotary", 0)? == 1,
            mask_filter_value: info
                .attr_float_or("mask_filter_value", DEFAULT_MASK_FILTER_VALUE)?,
            scale: info.attr_float_or("scale", 0.0)?,
        })
    }

    /// The original's `CheckMask`.
    fn check_mask(
        &self,
        mask_index: &Tensor<'_>,
        batch_size: usize,
        sequence_length: usize,
        total_sequence_length: usize,
    ) -> Result<MaskType, KernelError> {
        let dims = mask_index.shape().dims();
        match dims.len() {
            1 => {
                let mask_type = if dims[0] == batch_size {
                    MaskType::KeySeqLen1d
                } else if dims[0] == 2 * batch_size {
                    MaskType::EndStart1d
                } else if dims[0] == 3 * batch_size + 2 {
                    MaskType::KeySeqLenStart1d
                } else {
                    return Err(invalid(
                        "Inputs 'mask_index' with 1D data shall have length of batch_size or 2 * batch_size or 3 \
                         * batch_size + 2",
                    ));
                };
                let data = mask_index.as_slice::<i32>()?;
                if let Some((i, v)) =
                    data.iter().take(batch_size).enumerate().find(|(_, v)| **v < 0)
                {
                    return Err(invalid(format!(
                        "mask_index value {v} at index {i} is negative. mask_index end_position values must be \
                         non-negative."
                    )));
                }
                Ok(mask_type)
            }
            2 if dims[0] == batch_size && dims[1] == total_sequence_length => {
                Ok(MaskType::KeyPadding2d)
            }
            2 if (dims[0] == batch_size || dims[0] == 1) && dims[1] == 1 => Ok(MaskType::Dummy2d),
            2 => Err(invalid(
                "Inputs 'mask_index' with 2D data shall have shape batch_size x total_sequence_length",
            )),
            3 if dims[0] != batch_size
                || dims[1] != sequence_length
                || dims[2] != total_sequence_length =>
            {
                Err(invalid(
                    "Inputs 'mask_index' with 3D data shall have shape batch_size x sequence_length x \
                     total_sequence_length",
                ))
            }
            3 => Ok(MaskType::Attention3d),
            4 if dims[0] != batch_size
                || dims[1] != 1
                || dims[2] != dims[3]
                || dims[2] < total_sequence_length =>
            {
                Err(invalid(
                    "Inputs 'mask_index' with 4D data shall have shape batch_size x 1 x max_sequence_length x \
                     max_sequence_length)",
                ))
            }
            4 if self.is_unidirectional => Err(invalid(
                "Inputs 'mask_index' with 4D data shall have is_unidirectional set to false",
            )),
            4 => Ok(MaskType::Megatron4d),
            rank => Err(invalid(format!(
                "Input 'mask_index' is expected to have 1, 2, 3 or 4 dimensions, got {rank}"
            ))),
        }
    }

    /// The original's `CheckInputs` of Attention, for a node without the input `past_sequence_length`: the parameters
    /// of the run. A dummy mask gives [`MaskType::None`], and the run leaves the mask out.
    pub(crate) fn check_inputs(
        &self,
        input_shape: &TensorShape,
        weights_shape: &TensorShape,
        bias_shape: &TensorShape,
        mask_index: Option<&Tensor<'_>>,
        past: Option<&Tensor<'_>>,
        attention_bias: Option<&Tensor<'_>>,
    ) -> Result<Parameters, KernelError> {
        if past.is_some() && attention_bias.is_some() {
            return Err(invalid("Attention cannot have both past and attention_bias"));
        }
        let dims = input_shape.dims();
        if dims.len() != 3 {
            return Err(invalid(format!(
                "Input 'input' is expected to have 3 dimensions, got {}",
                dims.len()
            )));
        }
        let (batch_size, sequence_length, input_hidden_size) = (dims[0], dims[1], dims[2]);
        let bias_dims = bias_shape.dims();
        if bias_dims.len() != 1 {
            return Err(invalid(format!(
                "Input 'bias' is expected to have 1 dimension, got {}",
                bias_dims.len()
            )));
        }
        let weights_dims = weights_shape.dims();
        if weights_dims.len() != 2 {
            return Err(invalid(format!(
                "Input 'weights' is expected to have 2 dimensions, got {}",
                weights_dims.len()
            )));
        }
        if weights_dims[0] != input_hidden_size {
            return Err(invalid(
                "Input 1 dimension 0 should have same length as dimension 2 of input 0",
            ));
        }
        if bias_dims[0] != weights_dims[1] {
            return Err(invalid(
                "Input 'bias' dimension 0 should have same length as dimension 1 of input 'weights'",
            ));
        }
        if self.require_same_hidden_size && !bias_dims[0].is_multiple_of(3) {
            return Err(invalid(format!(
                "Input 'bias' dimension 0 ({}) must be a multiple of 3 (Q, K, V are packed and have equal hidden \
                 sizes).",
                bias_dims[0]
            )));
        }
        let n = self.num_heads as i64;
        let mut q_hidden_size = bias_dims[0] as i64 / 3;
        let mut k_hidden_size = q_hidden_size;
        let mut v_hidden_size = k_hidden_size;
        if !self.qkv_hidden_sizes.is_empty() {
            if self.qkv_hidden_sizes.len() != 3 {
                return Err(invalid("qkv_hidden_sizes attribute should have 3 elements"));
            }
            if let Some(size) = self.qkv_hidden_sizes.iter().find(|&&size| size % n != 0) {
                return Err(invalid(format!(
                    "hidden_size should be divisible by num_heads:{size}"
                )));
            }
            (q_hidden_size, k_hidden_size, v_hidden_size) =
                (self.qkv_hidden_sizes[0], self.qkv_hidden_sizes[1], self.qkv_hidden_sizes[2]);
        } else if q_hidden_size % n != 0 {
            return Err(invalid(format!(
                "hidden_size should be divisible by num_heads:{q_hidden_size}"
            )));
        }
        let kv_sequence_length = sequence_length;
        if q_hidden_size != k_hidden_size {
            return Err(invalid("qkv_hidden_sizes first element should be same as the second"));
        }
        if self.require_same_hidden_size && k_hidden_size != v_hidden_size {
            return Err(invalid("Hidden size of Q, K and V shall be same"));
        }
        if bias_dims[0] as i64 != q_hidden_size + k_hidden_size + v_hidden_size {
            return Err(invalid(format!(
                "Input 'bias' dimension 0 should have same length as sum of Q/K/V hidden sizes: \
                 q_hidden_size={q_hidden_size} k_hidden_size={k_hidden_size} v_hidden_size={v_hidden_size}\
                 bias_dims[0]={}",
                bias_dims[0]
            )));
        }
        let mut past_sequence_length = 0;
        if let Some(past) = past {
            past_sequence_length =
                self.check_past(past, k_hidden_size, v_hidden_size, batch_size)?;
        }
        let total_sequence_length = kv_sequence_length + past_sequence_length;
        let mut mask_type = MaskType::None;
        if let Some(mask_index) = mask_index {
            mask_type =
                self.check_mask(mask_index, batch_size, sequence_length, total_sequence_length)?;
            if mask_type == MaskType::Dummy2d {
                mask_type = MaskType::None;
            }
        }
        if let Some(attention_bias) = attention_bias {
            check_attention_bias(
                attention_bias.shape().dims(),
                batch_size,
                self.num_heads,
                sequence_length,
                total_sequence_length,
            )?;
        }
        let as_size = |v: i64| {
            usize::try_from(v).map_err(|_| invalid(format!("hidden size {v} is negative")))
        };
        let hidden_size = as_size(q_hidden_size)?;
        let v_hidden_size = as_size(v_hidden_size)?;
        Ok(Parameters {
            batch_size,
            sequence_length,
            past_sequence_length,
            input_hidden_size,
            hidden_size,
            v_hidden_size,
            head_size: hidden_size / self.num_heads,
            v_head_size: v_hidden_size / self.num_heads,
            do_rotary: self.do_rotary,
            mask_type,
        })
    }

    /// The checks of `past`, `(2, B, N, P, H)`: its `P`. A node that shares the buffers of the past and the present
    /// needs the input `past_sequence_length`, which the original's CPU kernel of Attention does not read.
    fn check_past(
        &self,
        past: &Tensor<'_>,
        k_hidden_size: i64,
        v_hidden_size: i64,
        batch_size: usize,
    ) -> Result<usize, KernelError> {
        if k_hidden_size != v_hidden_size {
            return Err(invalid("Input 'past' expect k_hidden_size == v_hidden_size"));
        }
        let past_dims = past.shape().dims();
        if past_dims.len() != 5 {
            return Err(invalid(format!(
                "Input 'past' is expected to have 5 dimension, got {}",
                past_dims.len()
            )));
        }
        if past_dims[0] != 2 {
            return Err(invalid("Inputs 'past' dimension 0 shall have length of 2"));
        }
        if past_dims[1] != batch_size {
            return Err(invalid(
                "Inputs 'past' dimension 1 shall have same length as dimension 0 of input 0",
            ));
        }
        if past_dims[2] != self.num_heads {
            return Err(invalid(format!(
                "Inputs 'past' dimension 2 shall have length of num_heads{}",
                self.num_heads
            )));
        }
        let head_size = k_hidden_size / self.num_heads as i64;
        if past_dims[4] as i64 != head_size {
            return Err(invalid(format!(
                "Inputs 'past' dimension 4 shall have length of {head_size}"
            )));
        }
        if self.past_present_share_buffer {
            return Err(invalid(
                "past_sequence_length tensor must be of one element when past_present_share_buffer is set",
            ));
        }
        Ok(past_dims[3])
    }
}
