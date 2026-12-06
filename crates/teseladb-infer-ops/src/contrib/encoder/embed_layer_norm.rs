// Origin: 16cba648516f31fd6620621c67c915615515b6a3c4922590afc6fefb8130afa4
// Origin: 857850c1602969d80f041d9d5e73af6365faf985fef363194b8e58d7fd6c9b30
// Origin: b8ad9ce261e2983910bd484f425f2b98093a1da79001409da815a95cdee6adc9
//! EmbedLayerNormalization (026 T262, FR-117), from the original's kernel on the CPU
//! (`contrib_ops/cpu/bert/embed_layer_norm` and its checks): for each token, the row of `word_embedding` of its id
//! plus the row of `position_embedding` of its position (its index in the sequence, or `position_ids`, which may hold
//! one sequence for the whole batch) plus, when there are segments, the row of `segment_embedding` of its segment,
//! normalized by its mean and the square root of its variance plus `epsilon`, times `gamma` plus `beta`. An id,
//! position or segment outside its embedding fails the node. Output 1 is, for each sequence of the batch, the number
//! of ones of `mask` (zero without a mask), and output 2 the sum before the normalization. The original registers the
//! kernel for float alone.

use teseladb_infer::exec::{
    KernelContext, KernelError, KernelInfo, KernelRegistry, KernelRegistryError, OpKernel,
};
use teseladb_infer::tensor::{DataType, Tensor, TensorShape};

use super::def;

/// Default epsilon of the operator's schema.
pub(crate) const DEFAULT_EPSILON: f32 = 1e-12;
/// The output of the mask index.
const MASK_INDEX: usize = 1;
/// The output of the sum of the embeddings.
const EMBEDDING_SUM: usize = 2;

/// The kernel: its epsilon.
struct EmbedLayerNorm {
    epsilon: f32,
}

fn create(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    let epsilon = info.attr_float_or("epsilon", DEFAULT_EPSILON)?;
    if epsilon < 0.0 {
        return Err(KernelError::Invalid(format!("epsilon {epsilon} is negative")));
    }
    Ok(Box::new(EmbedLayerNorm { epsilon }))
}

fn invalid(message: impl Into<String>) -> KernelError {
    KernelError::Invalid(message.into())
}

fn required<'a>(ctx: &KernelContext<'a>, index: usize) -> Result<&'a Tensor<'a>, KernelError> {
    ctx.required_input(index)
}

/// The original's `embed_layer_norm::CheckInputs`, without the check of `position_ids` when `quantized` holds.
pub(crate) fn check_inputs(ctx: &KernelContext<'_>, quantized: bool) -> Result<(), KernelError> {
    let input_ids = required(ctx, 0)?.shape();
    let ids = input_ids.dims();
    if !quantized && let Some(position_ids) = ctx.input(8) {
        let p = position_ids.shape().dims();
        if p.len() < 2 || ids.len() < 2 || ids[1] != p[1] {
            return Err(invalid("input_ids and position_ids shall have same sequence_length"));
        }
        if p[0] != ids[0] && p[0] != 1 {
            return Err(invalid("position_ids's first dimension shall be 1 or batch_size"));
        }
    }
    if let Some(segment_ids) = ctx.input(1)
        && segment_ids.shape() != input_ids
    {
        return Err(invalid("Input 0 and 1 shall have same shape"));
    }
    if let Some(mask) = ctx.input(7)
        && mask.shape() != input_ids
    {
        return Err(invalid("Input 0 and 7 (mask) shall have same shape"));
    }
    if ids.len() != 2 {
        return Err(invalid(format!(
            "input_ids is expected to have 2 dimensions, got {}",
            ids.len()
        )));
    }
    let word = required(ctx, 2)?.shape().dims();
    if word.len() != 2 {
        return Err(invalid(format!(
            "word_embedding is expected to have 2 dimensions, got {}",
            word.len()
        )));
    }
    let hidden_size = word[1];
    let position = required(ctx, 3)?.shape().dims();
    if position.len() != 2 {
        return Err(invalid(format!(
            "position_embedding is expected to have 2 dimensions, got {}",
            position.len()
        )));
    }
    if let Some(segment) = ctx.input(4) {
        let segment = segment.shape().dims();
        if segment.len() != 2 {
            return Err(invalid(format!(
                "segment_embedding is expected to have 2 dimensions, got {}",
                segment.len()
            )));
        }
        if segment[1] != hidden_size {
            return Err(invalid(
                "word_embedding and segment_embedding shall have same dimension 1",
            ));
        }
    }
    if position[1] != hidden_size {
        return Err(invalid("word_embedding and position_embedding shall have same dimension 1"));
    }
    for (name, index) in [("gamma", 5), ("beta", 6)] {
        let dims = required(ctx, index)?.shape().dims();
        if dims.len() != 1 {
            return Err(invalid(format!(
                "{name} is expected to have 1 dimensions, got {}",
                dims.len()
            )));
        }
        if dims[0] != hidden_size {
            return Err(invalid(format!(
                "{name} is expected to have size of {hidden_size}, got {}",
                dims[0]
            )));
        }
    }
    Ok(())
}

/// The row of an embedding of `rows` rows for index `index`, `None` when it is outside.
pub(crate) fn row(index: i32, rows: usize) -> Option<usize> {
    usize::try_from(index).ok().filter(|&i| i < rows)
}

/// The inputs of one run, as slices.
struct Embeddings<'a> {
    input_ids: &'a [i32],
    segment_ids: Option<&'a [i32]>,
    position_ids: Option<&'a [i32]>,
    broadcast_position_ids: bool,
    word: &'a [f32],
    position: &'a [f32],
    segment: Option<&'a [f32]>,
    gamma: &'a [f32],
    beta: &'a [f32],
    sequence_length: usize,
    hidden_size: usize,
}

impl Embeddings<'_> {
    /// The rows of word, position and segment of token `index`, `None` when one is outside its embedding.
    fn rows(&self, index: usize) -> Option<(usize, usize, Option<usize>)> {
        let h = self.hidden_size;
        let word = row(self.input_ids[index], self.word.len() / h)?;
        let position_id = match self.position_ids {
            None => i32::try_from(index % self.sequence_length).ok()?,
            Some(ids) if self.broadcast_position_ids => ids[index % self.sequence_length],
            Some(ids) => ids[index],
        };
        let position = row(position_id, self.position.len() / h)?;
        let segment = match (self.segment_ids, self.segment) {
            (Some(ids), Some(segment)) => Some(row(ids[index], segment.len() / h)?),
            (Some(ids), None) => Some(row(ids[index], 0)?),
            (None, _) => None,
        };
        Some((word, position, segment))
    }

    /// The original's job of token `index`: the sum into `y` (and `sum`), then its normalization in `y`.
    fn token(
        &self,
        index: usize,
        epsilon: f32,
        y: &mut [f32],
        sum: &mut [f32],
    ) -> Result<(), KernelError> {
        let (word, position, segment) =
            self.rows(index).ok_or_else(|| invalid("input index out of range"))?;
        let h = self.hidden_size;
        let word = &self.word[word * h..(word + 1) * h];
        let position = &self.position[position * h..(position + 1) * h];
        let segment = match (segment, self.segment) {
            (Some(s), Some(table)) => Some(&table[s * h..(s + 1) * h]),
            _ => None,
        };
        let mut total = 0.0f32;
        for i in 0..h {
            let mut subtotal = word[i] + position[i];
            if let Some(segment) = segment {
                subtotal += segment[i];
            }
            y[i] = subtotal;
            total += subtotal;
        }
        sum.copy_from_slice(y);
        normalize(y, total, epsilon, self.gamma, self.beta);
        Ok(())
    }
}

/// The original's normalization of the sum `y` of one token, whose elements add up to `total`: minus its mean, over
/// the square root of its variance plus `epsilon`, times `gamma` plus `beta`. QEmbedLayerNormalization shares it.
pub(crate) fn normalize(y: &mut [f32], total: f32, epsilon: f32, gamma: &[f32], beta: &[f32]) {
    let h = y.len() as f32;
    let mean = total / h;
    let mut squares = 0.0f32;
    for v in y.iter_mut() {
        let a = *v - mean;
        *v = a;
        squares += a * a;
    }
    let e = (squares / h + epsilon).sqrt();
    for (i, v) in y.iter_mut().enumerate() {
        *v = *v / e * gamma[i] + beta[i];
    }
}

/// The number of ones of each sequence of `mask`, as the original's mask index.
pub(crate) fn mask_index(
    mask: Option<&[i32]>,
    batch_size: usize,
    sequence_length: usize,
) -> Vec<i32> {
    match mask {
        None => vec![0; batch_size],
        Some(mask) => (0..batch_size)
            .map(|b| {
                let sequence = &mask[b * sequence_length..(b + 1) * sequence_length];
                sequence.iter().filter(|&&m| m == 1).sum()
            })
            .collect(),
    }
}

fn shape(dims: &[usize]) -> Result<TensorShape, KernelError> {
    TensorShape::new(dims).map_err(|e| invalid(e.to_string()))
}

impl OpKernel for EmbedLayerNorm {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        check_inputs(ctx, false)?;
        let ids = required(ctx, 0)?;
        let (batch_size, sequence_length) = (ids.shape().dims()[0], ids.shape().dims()[1]);
        let word = required(ctx, 2)?;
        let hidden_size = word.shape().dims()[1];
        let position_ids = ctx.input(8);
        let tables = Embeddings {
            input_ids: ids.as_slice::<i32>()?,
            segment_ids: ctx.input(1).map(|t| t.as_slice::<i32>()).transpose()?,
            position_ids: position_ids.map(|t| t.as_slice::<i32>()).transpose()?,
            broadcast_position_ids: position_ids.is_some_and(|p| p.shape().dims()[0] == 1),
            word: word.as_slice::<f32>()?,
            position: required(ctx, 3)?.as_slice::<f32>()?,
            segment: ctx.input(4).map(|t| t.as_slice::<f32>()).transpose()?,
            gamma: required(ctx, 5)?.as_slice::<f32>()?,
            beta: required(ctx, 6)?.as_slice::<f32>()?,
            sequence_length,
            hidden_size,
        };
        let mask = ctx.input(7).map(|t| t.as_slice::<i32>()).transpose()?;
        let output_shape = shape(&[batch_size, sequence_length, hidden_size])?;
        let tokens = batch_size * sequence_length;
        let mut sums = vec![0.0f32; tokens * hidden_size];
        let output = ctx.required_output(0, output_shape)?.as_mut_slice::<f32>()?;
        if hidden_size > 0 {
            for (index, (y, sum)) in output
                .chunks_exact_mut(hidden_size)
                .zip(sums.chunks_exact_mut(hidden_size))
                .enumerate()
            {
                tables.token(index, self.epsilon, y, sum)?;
            }
        } else if (0..tokens).any(|i| tables.rows(i).is_none()) {
            // Rows of no elements: the original still checks each token's indices.
            return Err(invalid("input index out of range"));
        }
        if let Some(out) = ctx.output(MASK_INDEX, shape(&[batch_size])?)? {
            out.as_mut_slice::<i32>()?.copy_from_slice(&mask_index(
                mask,
                batch_size,
                sequence_length,
            ));
        }
        if let Some(out) = ctx.output(EMBEDDING_SUM, output_shape)? {
            out.as_mut_slice::<f32>()?.copy_from_slice(&sums);
        }
        Ok(())
    }
}

/// Registers the kernel of EmbedLayerNormalization.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(crate) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    registry.register(def("EmbedLayerNormalization", &[DataType::F32]), create)
}
