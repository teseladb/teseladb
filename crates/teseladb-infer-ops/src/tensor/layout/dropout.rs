// Origin: 0e845a0914afe0906de7c887c4aec9ff867d476f12ebfd68207d7874909a9ace
// Origin: 8b3d71c4a855d51ac200ed3852c31e6859feeaa3ea0dac0683389a5fc8aaefc0
// Origin: c3526944c7a6773a59218fc214db96ead953e4388d9e7daeaf3f2c37e18f299b
//! Dropout (026 T244, FR-117), from the original's kernels on the CPU. Opsets 7 to 11 (`identity_op` of
//! `core/providers/cpu/tensor`): a copy of the input and, when asked for, a mask of zeros (of the input's type at
//! opset 7, bool from 10). Opset 12 on (`dropout_op` of `core/providers/cpu/nn`): without `training_mode`, or with it
//! false or a zero ratio, a copy of the input and a mask of trues; in training, each element kept when a draw of
//! `std::uniform_real_distribution<float>` in [0, 1) is not below the ratio (0.5 without the input) and divided by
//! `1 - ratio`, the others zero. The draws come from `std::default_random_engine` as the original's Linux build has
//! it (libstdc++'s `minstd_rand0`), seeded with the attribute `seed`, or 0 without it. The original adds one to the
//! seed on each run of the same kernel and, without the attribute, seeds from the clock; the kernels of the
//! embeddings keep no state between runs and read no clock (026 FR-007), so every run draws from the same seed, and
//! the first run of a node with `seed` draws what the original's first run draws. The types are float and double (the
//! 16-bit float of opsets 7 to 11 stays out with its type).

use teseladb_infer::exec::{
    KernelContext, KernelError, KernelInfo, KernelRegistry, KernelRegistryError, OpKernel,
};
use teseladb_infer::tensor::{DataType, Tensor};

use super::{Range, T, T1, copy_elements, def};
use crate::math::binary::num::Num;

/// The type constraint of the mask from opset 12.
const T2: &str = "T2";
/// The ratio without the second input.
const DEFAULT_RATIO: f32 = 0.5;

const FLOATS: &[DataType] = &[DataType::F32, DataType::F64];
const INFERENCE_RANGES: &[Range] = &[(7, Some(9)), (10, Some(11))];
const TRAINING_RANGES: &[Range] = &[(12, Some(12)), (13, Some(21)), (22, None)];

/// The kernel of opsets 7 to 11: a copy, and a mask of zeros.
struct DropoutCopy;

fn create_dropout_copy(_info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(DropoutCopy))
}

impl OpKernel for DropoutCopy {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let x = ctx.required_input(0)?;
        let y = ctx.required_output(0, *x.shape())?;
        copy_elements(x, y)?;
        // The outputs start zeroed: the mask asked for stays all zeros (false).
        ctx.output(1, *x.shape())?;
        Ok(())
    }
}

/// Modulus of `minstd_rand0`.
const MINSTD_MODULUS: u64 = (1 << 31) - 1;
/// Multiplier of `minstd_rand0`.
const MINSTD_MULTIPLIER: u64 = 16_807;

/// libstdc++'s `std::default_random_engine` (`minstd_rand0`) with `std::uniform_real_distribution<float>(0, 1)`.
struct Draws {
    state: u64,
}

impl Draws {
    /// The engine seeded as `std::default_random_engine(seed)`, whose `result_type` is 64 bits on Linux.
    fn new(seed: i64) -> Draws {
        let state = (seed as u64) % MINSTD_MODULUS;
        Draws { state: if state == 0 { 1 } else { state } }
    }

    /// `generate_canonical<float, 24>`: one draw over the engine's range rounded to a float, below 1.
    fn next(&mut self) -> f32 {
        self.state = self.state * MINSTD_MULTIPLIER % MINSTD_MODULUS;
        let value = (self.state - 1) as f32 / (MINSTD_MODULUS - 1) as f32;
        if value >= 1.0 { 1.0f32.next_down() } else { value }
    }
}

/// The kernel of opset 12 on: the seed of its draws.
struct Dropout {
    seed: i64,
}

fn create_dropout(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(Dropout { seed: info.attr_int_or("seed", 0)? }))
}

/// The ratio of the second input as a float, 0.5 without it.
fn ratio_of<R: Num>(ratio: &Tensor<'_>) -> Result<f32, KernelError> {
    if ratio.len() != 1 {
        return Err(KernelError::Invalid("ratio input should have a single value.".into()));
    }
    let value = ratio.as_slice::<R>()?[0].to_f64() as f32;
    if !(0.0..1.0).contains(&value) {
        return Err(KernelError::Invalid("ratio must be in the range [0, 1)".into()));
    }
    Ok(value)
}

/// `y` and the mask: in training, `x` kept where the draw is not below `ratio`, divided by `1 - ratio`.
fn drop<E: Num>(
    x: &Tensor<'_>,
    y: &mut Tensor<'static>,
    mask: &mut [bool],
    training: Option<(f32, i64)>,
) -> Result<(), KernelError> {
    let (x, y) = (x.as_slice::<E>()?, y.as_mut_slice::<E>()?);
    let Some((ratio, seed)) = training else {
        y.copy_from_slice(x);
        mask.fill(true);
        return Ok(());
    };
    let mut draws = Draws::new(seed);
    for m in mask.iter_mut() {
        *m = draws.next() >= ratio;
    }
    let scale = E::from_f64(f64::from(1.0f32 - ratio));
    for ((y, &x), &m) in y.iter_mut().zip(x).zip(mask.iter()) {
        *y = E::from_f64(if m { 1.0 } else { 0.0 }).mul(x).div(scale);
    }
    Ok(())
}

impl OpKernel for Dropout {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let x = ctx.required_input(0)?;
        let ratio = match ctx.input(1) {
            None => DEFAULT_RATIO,
            Some(r) if r.dtype() == DataType::F64 => ratio_of::<f64>(r)?,
            Some(r) => ratio_of::<f32>(r)?,
        };
        let training_mode = match ctx.input(2) {
            None => false,
            Some(t) => t.as_slice::<bool>()?.first().copied().unwrap_or(false),
        };
        let training = (ratio != 0.0 && training_mode).then_some((ratio, self.seed));
        let mut mask = vec![false; x.len()];
        let dtype = x.dtype();
        let y = ctx.required_output(0, *x.shape())?;
        match dtype {
            DataType::F64 => drop::<f64>(x, y, &mut mask, training)?,
            _ => drop::<f32>(x, y, &mut mask, training)?,
        }
        if let Some(out) = ctx.output(1, *x.shape())? {
            out.as_mut_slice::<bool>()?.copy_from_slice(&mask);
        }
        Ok(())
    }
}

/// Registers the kernels of Dropout.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    let boolean: &[DataType] = &[DataType::Bool];
    registry.register(def("Dropout", INFERENCE_RANGES[0], &[(T, FLOATS)]), create_dropout_copy)?;
    let def10 = def("Dropout", INFERENCE_RANGES[1], &[(T, FLOATS), (T1, boolean)]);
    registry.register(def10, create_dropout_copy)?;
    for &range in TRAINING_RANGES {
        for data in [DataType::F32, DataType::F64] {
            for ratio in [DataType::F32, DataType::F64] {
                let types = [(T, &[data][..]), (T1, &[ratio][..]), (T2, boolean)];
                registry.register(def("Dropout", range, &types), create_dropout)?;
            }
        }
    }
    Ok(())
}
