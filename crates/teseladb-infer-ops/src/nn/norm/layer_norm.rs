// Origin: 6b116ee45e23b43f5482e48e469ad3b67692d57aa1e30c7fb5d7c1a953c48ecf
// Origin: cd473e79fa915f2b3480608b0067834d07f35608fd65b70621ef05d9863b2369
// Origin: 5100922d450f433a647c615975e5125acbc6370df33d6785a8f04984e36f6d1b
// Origin: 21d2d5371f152b8b0c0453df40b0025a315cf6048c8d7988d20ca920e7d5fe31
// Origin: 0ae44930c5713718c3d4fc53d2f7fede52f8dc21a21d3a4c0b405657d977d3bf
// Origin: 02eb2de43efca27829f464ab7c2b863b732938164068d72f96cc29c7799899b7
// Origin: f67ccf28ff8451dc261839e53a0ad4a590d5f7795806b3852028eee01fe2aa82
// Origin: b0ba9112a3fd63648e91ff8d03537ed98e23353bfc71723450328fc72f668a56
//! LayerNormalization and RMSNormalization (026 T252, FR-117), from the original's `LayerNormImpl` on the CPU
//! (`layer_norm_impl`, `layer_norm_helper.h`, `layer_norm_macro.h`, `layer_norm` and `rms_norm` of
//! `core/providers/cpu/nn`).
//!
//! Each row of the dimensions from `axis` on is normalized: its mean taken away and divided by the root of its
//! variance plus `epsilon` (RMSNormalization, the simplified form: divided by the root of its mean square plus
//! `epsilon`), then times the scale and plus the bias, both broadcast to the row. When the scale and the bias are the
//! row's shape, or follow the original's `broadcast_param` patterns for `axis` 2, a row runs in the element type with
//! Welford's mean and variance; any other NumPy broadcast runs in `f64` with the scale and bias found by their strides.
//! The optional outputs take the mean and the inverse of the deviation of each row: as `float` for the standard
//! LayerNormalization of opset 17, in the element type for the original's kernel of opsets 1 to 16. The original's
//! vector kernel of MLAS (`MlasLayerNormF32`) only exists for an architecture TeselaDB does not run on, so the portable
//! path is the one on every CPU here. The rows go to the job's threads as the original's batches.

use teseladb_infer::exec::{
    KernelContext, KernelError, KernelInfo, KernelRegistry, KernelRegistryError, OpKernel,
};
use teseladb_infer::tensor::{DataType, TensorError, TensorShape};

use super::{Float, Range, def_with, for_each_row, handle_negative_axis};

const LAYER_NORM_CONTRIB_RANGES: &[Range] = &[(1, Some(16))];
const LAYER_NORM_RANGES: &[Range] = &[(17, None)];
const RMS_NORM_RANGES: &[Range] = &[(23, None)];
const TYPES: &[DataType] = &[DataType::F32, DataType::F64];

const INPUT_SHAPE_MISMATCH: &str =
    "Scale and (optional) bias must match X.shape[axis:] or be NumPy-broadcastable to it.";
const INVALID_SIZE: &str = "Size of X.shape[axis:] must be at least 1, got ";
/// The original's `kLayerNormInvalidInput`: no `broadcast_param` pattern fits.
const INVALID_INPUT: i64 = -1;

/// The original's `LayerNormParams`.
#[derive(Debug, Default)]
struct Params {
    num_rows: usize,
    norm_size: usize,
    broadcast_param: i64,
    use_generic_broadcast: bool,
    x_dims: Vec<usize>,
    x_inner_dims: Vec<usize>,
    scale_strides: Vec<usize>,
    bias_strides: Vec<usize>,
    axis: usize,
    scale_inner_inc: Vec<usize>,
    bias_inner_inc: Vec<usize>,
    x_outer_strides: Vec<usize>,
}

/// The original's `MakeStrides`: 0 for a dimension of 1.
fn make_strides(dims: &[usize]) -> Vec<usize> {
    let mut strides = vec![0; dims.len()];
    let mut running = 1;
    for i in (0..dims.len()).rev() {
        strides[i] = if dims[i] == 1 { 0 } else { running };
        running *= dims[i].max(1);
    }
    strides
}

/// The original's `GetBroadcastParam`. Its test of a rank of at least 3 is the axis's: an axis of 2 is inside the
/// input's rank.
fn broadcast_param(x: &[usize], scale: &[usize], bias: Option<&[usize]>, axis: usize) -> i64 {
    if axis == 2 && x.len() == scale.len() && bias.is_none_or(|b| b == scale) {
        if x[2..] != scale[2..] {
            return INVALID_INPUT;
        }
        let as_i64 = |v: usize| i64::try_from(v).unwrap_or(i64::MAX);
        if x[0] == scale[0] {
            if x[1] == scale[1] {
                return 1;
            }
            if scale[1] == 1 {
                return as_i64(x[1]);
            }
        } else if scale[0] == 1 && x[1] == scale[1] {
            return -as_i64(x[1]);
        }
    }
    INVALID_INPUT
}

/// Each dimension of `dims` right-aligned in `rank`, 1 before them.
fn aligned(dims: &[usize], rank: usize) -> Vec<usize> {
    let mut out = vec![1; rank];
    out[rank - dims.len()..].copy_from_slice(dims);
    out
}

/// The original's `LayerNormHelper::CheckInputs`.
fn check_inputs(
    x: &TensorShape,
    scale: &TensorShape,
    bias: Option<&TensorShape>,
    axis: usize,
) -> Result<Params, KernelError> {
    let xd = x.dims();
    let mut p = Params {
        num_rows: xd[..axis].iter().product(),
        norm_size: xd[axis..].iter().product(),
        axis,
        ..Params::default()
    };
    let scale_size: usize = scale.dims().iter().product();
    let bias_size: usize = bias.map_or(0, |b| b.dims().iter().product());
    if p.norm_size < 1 {
        return Err(KernelError::Invalid(format!("{INVALID_SIZE}{}", p.norm_size)));
    } else if scale_size != p.norm_size || (bias.is_some() && bias_size != scale_size) {
        p.broadcast_param = broadcast_param(xd, scale.dims(), bias.map(TensorShape::dims), axis);
    }
    let xr = xd.len();
    if scale.rank() > xr || bias.is_some_and(|b| b.rank() > xr) {
        return Err(KernelError::Invalid(format!(
            "{INPUT_SHAPE_MISMATCH} Scale/Bias rank cannot exceed Input rank."
        )));
    }
    p.x_dims = xd.to_vec();
    let scale_dims = aligned(scale.dims(), xr);
    let bias_dims = bias.map(|b| aligned(b.dims(), xr));
    let broadcastable = |a: &[usize]| a.iter().zip(xd).all(|(&ak, &bk)| ak == 1 || ak == bk);
    if !broadcastable(&scale_dims) || bias_dims.as_deref().is_some_and(|b| !broadcastable(b)) {
        let bias_text = bias.map_or_else(|| "{}".to_string(), |b| b.to_string());
        return Err(KernelError::Invalid(format!(
            "{INPUT_SHAPE_MISMATCH} X.shape={x} scale.shape={scale} bias.shape={bias_text} and axis={axis}"
        )));
    }
    p.scale_strides = make_strides(&scale_dims);
    p.bias_strides = bias_dims.as_deref().map(make_strides).unwrap_or_default();
    let outer_dep = (0..axis)
        .any(|i| p.scale_strides[i] != 0 || p.bias_strides.get(i).is_some_and(|&s| s != 0));
    p.use_generic_broadcast = outer_dep || p.broadcast_param == INVALID_INPUT;
    if p.use_generic_broadcast {
        p.x_inner_dims = xd[axis..].to_vec();
        p.scale_inner_inc = p.scale_strides[axis..].to_vec();
        if bias.is_some() {
            p.bias_inner_inc = p.bias_strides[axis..].to_vec();
        }
        p.x_outer_strides = vec![1; axis];
        for d in (0..axis.saturating_sub(1)).rev() {
            p.x_outer_strides[d] = p.x_outer_strides[d + 1] * xd[d + 1];
        }
    }
    Ok(p)
}

/// The original's `LAYER_NORM_SCALE_BIAS_OFFSET`: where the scale and the bias of row `row` start.
fn scale_bias_offset(broadcast_param: i64, row: usize, norm_size: usize) -> usize {
    match broadcast_param {
        0 => 0,
        p if p > 0 => norm_size * (row / p.unsigned_abs() as usize),
        p => norm_size * (row % p.unsigned_abs() as usize),
    }
}

/// What a row writes besides its output: its mean and the inverse of its deviation, in `f64` until stored.
type Stats = (f64, f64);

/// The operands of the rows.
struct Rows<'a, T> {
    x: &'a [T],
    scale: &'a [T],
    bias: Option<&'a [T]>,
    params: &'a Params,
    epsilon: f32,
    simplified: bool,
}

impl<T: Float> Rows<'_, T> {
    /// The original's `ComputeJob` for floats: Welford's mean and variance in the element type.
    fn job(&self, row: usize, y: &mut [T]) -> Stats {
        let n = self.params.norm_size;
        let input = &self.x[row * n..(row + 1) * n];
        let mut i = scale_bias_offset(self.params.broadcast_param, row, n);
        let epsilon = T::from_f64(f64::from(self.epsilon));
        let mut mean = T::from_f64(0.0);
        let std_dev = if self.simplified {
            let mut sum_sq = T::from_f64(0.0);
            for &v in input {
                sum_sq = sum_sq + v * v;
            }
            (sum_sq / T::from_usize(n) + epsilon).sqrt()
        } else {
            let mut m2 = T::from_f64(0.0);
            for (h, &v) in input.iter().enumerate() {
                let delta = v - mean;
                mean = mean + delta / T::from_usize(h + 1);
                let delta2 = v - mean;
                // The original's compiler contracts `M2 += delta * delta2` into one fused multiply-add.
                m2 = delta.mul_add(delta2, m2);
            }
            (m2 / T::from_usize(n) + epsilon).sqrt()
        };
        for (out, &v) in y.iter_mut().zip(input) {
            *out = if self.simplified {
                v / std_dev * self.scale[i]
            } else {
                match self.bias {
                    None => (v - mean) / std_dev * self.scale[i],
                    // The original's compiler contracts `... * scale + bias` into one fused multiply-add.
                    Some(b) => ((v - mean) / std_dev).mul_add(self.scale[i], b[i]),
                }
            };
            i += 1;
        }
        let inv = T::from_f64(1.0) / std_dev;
        (mean.to_f64(), inv.to_f64())
    }

    /// The original's `ComputeJobGenericShared`: the sums in `f64` and the scale and bias by their strides.
    fn generic_job(&self, row: usize, y: &mut [T]) -> Stats {
        let p = self.params;
        let n = p.norm_size;
        let input = &self.x[row * n..(row + 1) * n];
        let (mut mean, mut mean_sq) = (0.0f64, 0.0f64);
        for &v in input {
            let xv = v.to_f64();
            mean += xv;
            mean_sq += xv * xv;
        }
        mean /= n as f64;
        let epsilon = f64::from(self.epsilon);
        let denom = if self.simplified {
            (mean_sq / n as f64 + epsilon).sqrt()
        } else {
            (mean_sq / n as f64 - mean * mean + epsilon).sqrt()
        };
        let (mut off_sc_row, mut off_bi_row) = (0, 0);
        for d in 0..p.axis {
            let dim = p.x_dims[d];
            // A row exists, so no outer dimension is 0.
            let idx = (row / p.x_outer_strides[d]) % dim;
            off_sc_row += idx * p.scale_strides[d];
            if self.bias.is_some() {
                off_bi_row += idx * p.bias_strides[d];
            }
        }
        let last_rank = p.x_inner_dims.len();
        let last_dim = p.x_inner_dims[last_rank - 1];
        let sc_last = p.scale_inner_inc.last().copied().unwrap_or(0);
        let bi_last =
            if self.bias.is_some() { p.bias_inner_inc.last().copied().unwrap_or(0) } else { 0 };
        let mut idx = vec![0usize; last_rank];
        for c in 0..n / last_dim {
            let (mut off_sc, mut off_bi) = (off_sc_row, off_bi_row);
            for (d, &i) in idx[..last_rank - 1].iter().enumerate() {
                off_sc += i * p.scale_inner_inc[d];
                if self.bias.is_some() {
                    off_bi += i * p.bias_inner_inc[d];
                }
            }
            for i in 0..last_dim {
                let h = c * last_dim + i;
                let x = input[h].to_f64();
                let s = self.scale[off_sc + i * sc_last].to_f64();
                let b = self.bias.map_or(0.0, |b| b[off_bi + i * bi_last].to_f64());
                let value =
                    if self.simplified { (x / denom) * s } else { ((x - mean) / denom) * s + b };
                y[h] = T::from_f64(value);
            }
            for d in (0..last_rank - 1).rev() {
                idx[d] += 1;
                if idx[d] < p.x_inner_dims[d] {
                    break;
                }
                idx[d] = 0;
            }
        }
        (mean, 1.0 / denom)
    }
}

/// The kernel of LayerNormalization (`simplified` false) or RMSNormalization (`simplified` true).
struct LayerNorm {
    axis: i64,
    epsilon: f32,
    simplified: bool,
}

impl LayerNorm {
    fn run<T: Float>(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let x = ctx.required_input(0)?;
        let scale = ctx.required_input(1)?;
        let bias = if self.simplified { None } else { ctx.input(2) };
        let axis = handle_negative_axis(self.axis, x.shape().rank())?;
        let params = check_inputs(x.shape(), scale.shape(), bias.map(|b| b.shape()), axis)?;
        let parallel = ctx.parallel();
        let stat_dims: Vec<usize> = x
            .shape()
            .dims()
            .iter()
            .enumerate()
            .map(|(i, &d)| if i < axis { d } else { 1 })
            .collect();
        let stat_shape =
            TensorShape::new(&stat_dims).map_err(TensorError::from).map_err(KernelError::Tensor)?;
        let rows = Rows {
            x: x.as_slice::<T>()?,
            scale: scale.as_slice::<T>()?,
            bias: bias.map(|b| b.as_slice::<T>()).transpose()?,
            params: &params,
            epsilon: self.epsilon,
            simplified: self.simplified,
        };
        let y = ctx.required_output(0, *x.shape())?.as_mut_slice::<T>()?;
        let mut stats = vec![(0.0, 0.0); params.num_rows];
        for_each_row(parallel, y, params.norm_size, &mut stats, &|row, out| {
            if params.use_generic_broadcast {
                rows.generic_job(row, out)
            } else {
                rows.job(row, out)
            }
        });
        let mut index = 1;
        if !self.simplified {
            self.store(ctx, index, stat_shape, stats.iter().map(|s| s.0))?;
            index += 1;
        }
        self.store(ctx, index, stat_shape, stats.iter().map(|s| s.1))
    }

    /// Output `index`, when the node has it, with one statistic per row in its type: the element type for the kernel
    /// of opsets 1 to 16, `float` for the others.
    fn store(
        &self,
        ctx: &mut KernelContext<'_>,
        index: usize,
        shape: TensorShape,
        values: impl Iterator<Item = f64>,
    ) -> Result<(), KernelError> {
        let Some(out) = ctx.output(index, shape)? else { return Ok(()) };
        match out.dtype() {
            DataType::F64 => {
                out.as_mut_slice::<f64>()?.iter_mut().zip(values).for_each(|(o, v)| *o = v)
            }
            _ => out.as_mut_slice::<f32>()?.iter_mut().zip(values).for_each(|(o, v)| *o = v as f32),
        }
        Ok(())
    }
}

impl OpKernel for LayerNorm {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        match ctx.required_input(0)?.dtype() {
            DataType::F32 => self.run::<f32>(ctx),
            DataType::F64 => self.run::<f64>(ctx),
            other => Err(KernelError::Invalid(format!(
                "LayerNormalization: type {other} is not supported"
            ))),
        }
    }
}

fn create(info: &KernelInfo<'_>, simplified: bool) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(LayerNorm {
        axis: info.attr_int_or("axis", -1)?,
        epsilon: info.attr_float_or("epsilon", 1e-5)?,
        simplified,
    }))
}

fn create_layer_norm(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    create(info, false)
}

/// The kernel of the simplified form (the original's `LayerNormImpl` with `simplified`), that of RMSNormalization and
/// of the original's own SimplifiedLayerNormalization.
pub(crate) fn create_rms_norm(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    create(info, true)
}

/// Registers the kernels of LayerNormalization and RMSNormalization.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    for &range in LAYER_NORM_CONTRIB_RANGES {
        registry.register(
            def_with("LayerNormalization", range, &[("T", TYPES), ("U", TYPES), ("V", TYPES)]),
            create_layer_norm,
        )?;
    }
    for &range in LAYER_NORM_RANGES {
        registry.register(
            def_with("LayerNormalization", range, &[("T", TYPES), ("U", &[DataType::F32])]),
            create_layer_norm,
        )?;
    }
    for &range in RMS_NORM_RANGES {
        registry.register(
            def_with("RMSNormalization", range, &[("T", TYPES), ("V", TYPES)]),
            create_rms_norm,
        )?;
    }
    Ok(())
}
