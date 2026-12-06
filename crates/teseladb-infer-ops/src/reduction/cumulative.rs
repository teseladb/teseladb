// Origin: 8c6980eaf751ca0c5b7bf2f0a9dcd6eb80e0e04d745aa4e5aa16139e7f5b099b
// Origin: d6bf9ecf301e33f893620e74d65028e7f10eb2beac3e05f6ce7dc73f971db259
// Origin: 65950cf7e9d0dcb68128757eb300c669129f4f13fa8323ee2ff3859f36d75031
// Origin: 0c48c9bf64500fb349ad361e4eba21efebf005f8b441738f90265103492446ea
//! CumSum and CumProd (026 T248, FR-117), from the original's kernels on the CPU (`cumsum` and `cumprod` of
//! `core/providers/cpu/math`).
//!
//! Each element of the output is the sum (the product) of the input's elements along the axis of the second input up
//! to it: from the start, or from the end with `reverse`, and with `exclusive` without the element itself, so that
//! the first is 0 (1). Integers wrap as the original's arithmetic does.

use teseladb_infer::exec::parallel::try_batch_parallel_for;
use teseladb_infer::exec::{
    KernelContext, KernelDef, KernelError, KernelInfo, KernelRegistry, KernelRegistryError,
    OpKernel,
};
use teseladb_infer::tensor::{DataType, Tensor};

use super::value::Value;
use super::{Range, T, handle_negative_axis};

/// The type constraint of the axis input.
const T2: &str = "T2";
const CUM_SUM_RANGES: &[Range] = &[(11, Some(13)), (14, None)];
const CUM_PROD_RANGES: &[Range] = &[(26, None)];
const CUM_SUM_TYPES: &[DataType] = &[DataType::F32, DataType::F64, DataType::I32, DataType::I64];
const CUM_PROD_TYPES: &[DataType] =
    &[DataType::F32, DataType::F64, DataType::I32, DataType::I64, DataType::U32, DataType::U64];
const AXIS_TYPES: &[DataType] = &[DataType::I32, DataType::I64];

/// The kernel of CumSum (`product` false) or CumProd (`product` true).
struct Cumulative {
    name: &'static str,
    product: bool,
    exclusive: bool,
    reverse: bool,
}

impl Cumulative {
    /// The original's `GetAxis` of each operator.
    fn axis(&self, axis: Option<&Tensor<'_>>, rank: usize) -> Result<usize, KernelError> {
        let invalid = |m: &str| KernelError::Invalid(m.into());
        let axis = axis.ok_or_else(|| {
            KernelError::Invalid(format!("Axis tensor must be provided to the {} op", self.name))
        })?;
        let dims = axis.shape().dims();
        if self.product {
            if dims.len() > 1 || axis.len() != 1 {
                return Err(invalid(
                    "Axis tensor must be a scalar (0-D) or 1-D tensor with exactly one element",
                ));
            }
        } else if dims.len() > 1 {
            return Err(invalid("Axis tensor should be 0D or 1D"));
        } else if axis.len() != 1 {
            return Err(invalid("Axis tensor must contain exactly one element"));
        }
        let value = match axis.dtype() {
            DataType::I32 => i64::from(axis.as_slice::<i32>()?[0]),
            DataType::I64 => axis.as_slice::<i64>()?[0],
            _ => return Err(invalid("Axis tensor should be of type `int32_t` or `int64_t`")),
        };
        handle_negative_axis(value, rank)
    }

    fn run<V: Value + Send + Sync>(
        &self,
        ctx: &mut KernelContext<'_>,
        input: &Tensor<'_>,
    ) -> Result<(), KernelError> {
        let dims = input.shape().dims();
        if dims.is_empty() {
            return Err(KernelError::Invalid(format!(
                "Cannot apply {} operator on a scalar",
                self.name
            )));
        }
        // The original reads the axis only when the output has elements.
        let axis = self.axis(ctx.input(1), dims.len());
        let parallel = ctx.parallel();
        let output = ctx.required_output(0, *input.shape())?;
        if output.is_empty() {
            return Ok(());
        }
        let axis = axis?;
        let (outer, n, inner) = (
            dims[..axis].iter().product::<usize>(),
            dims[axis],
            dims[axis + 1..].iter().product::<usize>(),
        );
        let x = input.as_slice::<V>()?;
        let y = output.as_mut_slice::<V>()?;
        let start = if self.product { V::one() } else { V::zero() };
        let combine = |a: V, b: V| if self.product { a.mul(b) } else { a.add(b) };
        let slice = n * inner;
        let slices = |outers: std::ops::Range<usize>, y: &mut [V]| {
            for (o, y) in outers.zip(y.chunks_mut(slice.max(1))) {
                let x = &x[o * slice..(o + 1) * slice];
                for i in 0..inner {
                    let at = |k: usize| k * inner + i;
                    let order: Vec<usize> =
                        if self.reverse { (0..n).rev().collect() } else { (0..n).collect() };
                    let mut acc = start;
                    for (step, &k) in order.iter().enumerate() {
                        if self.exclusive {
                            y[at(k)] = acc;
                            acc = combine(acc, x[at(k)]);
                        } else {
                            acc = if step == 0 { x[at(k)] } else { combine(acc, x[at(k)]) };
                            y[at(k)] = acc;
                        }
                    }
                }
            }
        };
        if self.product {
            // `cumprod.cc:153-240`: `TryBatchParallelFor` over the slices before the axis, one batch per thread.
            try_batch_parallel_for(parallel, y, slice, 0, |_, outers, y| slices(outers, y));
        } else {
            slices(0..outer, y);
        }
        Ok(())
    }
}

impl OpKernel for Cumulative {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let input = ctx.required_input(0)?;
        match input.dtype() {
            DataType::F32 => self.run::<f32>(ctx, input),
            DataType::F64 => self.run::<f64>(ctx, input),
            DataType::I32 => self.run::<i32>(ctx, input),
            DataType::I64 => self.run::<i64>(ctx, input),
            DataType::U32 => self.run::<u32>(ctx, input),
            DataType::U64 => self.run::<u64>(ctx, input),
            other => {
                Err(KernelError::Invalid(format!("{}: type {other} is not supported", self.name)))
            }
        }
    }
}

/// The original's check of a 0-or-1 attribute.
fn flag(info: &KernelInfo<'_>, name: &str) -> Result<bool, KernelError> {
    match info.attr_int_or(name, 0)? {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(KernelError::Invalid(format!("attribute {name} can only be 0 or 1"))),
    }
}

fn create(
    info: &KernelInfo<'_>,
    name: &'static str,
    product: bool,
) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(Cumulative {
        name,
        product,
        exclusive: flag(info, "exclusive")?,
        reverse: flag(info, "reverse")?,
    }))
}

fn create_cum_sum(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    create(info, "CumSum", false)
}

fn create_cum_prod(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    create(info, "CumProd", true)
}

/// The definition of a kernel of `op` for `range`.
fn def(op: &'static str, range: Range, types: &[DataType]) -> KernelDef {
    let builder = KernelDef::builder(op);
    let builder = match range {
        (start, Some(end)) => builder.since_versions(start, end),
        (start, None) => builder.since_version(start),
    };
    builder.type_constraint(T, types).type_constraint(T2, AXIS_TYPES).build()
}

/// Registers the kernels of CumSum and CumProd.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    for &range in CUM_SUM_RANGES {
        registry.register(def("CumSum", range, CUM_SUM_TYPES), create_cum_sum)?;
    }
    for &range in CUM_PROD_RANGES {
        registry.register(def("CumProd", range, CUM_PROD_TYPES), create_cum_prod)?;
    }
    Ok(())
}
