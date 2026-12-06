// Origin: 3d9205673458da7fa19839267fd775fee79dc86ede37e36a08253dca751f75c6
// Origin: 803074b8d22d398f9da45cdad336bfd058bd9f0e4135395937bf8ee74edd54c4
//! TopK (026 T246, FR-117), from the original's kernel on the CPU (`top_k` of `core/providers/cpu/math`).
//!
//! TopK gives, along `axis` (the last by default), the `k` largest elements (the smallest with `largest` 0) and their
//! indices: `k` is an attribute up to opset 9 and the second input from 10. An element comes before another when its
//! value is greater (smaller) or, at equal values, when its index is lower, as the original's comparators; with `k` 1
//! the first best value of the axis wins, as the original's single pass. The elements are given in that order whether
//! `sorted` is 1 or 0: the original leaves the order unspecified with 0. A NaN, which the original's comparators do not
//! order, is placed by the IEEE total order.

use std::cmp::Ordering;

use teseladb_infer::exec::parallel::{
    degree_of_parallelism, partition_work, try_simple_parallel_for,
};
use teseladb_infer::exec::{
    KernelContext, KernelError, KernelInfo, KernelRegistry, KernelRegistryError, OpKernel, Parallel,
};
use teseladb_infer::tensor::{DataType, Element, Tensor};

use super::{Range, T, as_i64, def, handle_negative_axis, shape_of};

const FLOAT_RANGES: &[Range] = &[(1, Some(9)), (10, Some(10))];
const TYPED_RANGES: &[Range] = &[(11, Some(23)), (24, None)];
/// The element types of the kernels up to opset 10.
const FLOAT_TYPES: &[DataType] = &[DataType::F32, DataType::F64];
/// The element types of the kernels from opset 11.
const TYPED_TYPES: &[DataType] = &[
    DataType::F32,
    DataType::F64,
    DataType::I64,
    DataType::I32,
    DataType::I8,
    DataType::I16,
    DataType::U8,
];

/// An element type TopK orders.
trait Ranked: Element + PartialOrd {
    /// The order of `a` and `b`: by `<` and `>`, and by the IEEE total order where neither holds and they differ.
    fn rank(a: Self, b: Self) -> Ordering;
}

macro_rules! ranked_floats {
    ($($t:ty),*) => {$(
        impl Ranked for $t {
            fn rank(a: $t, b: $t) -> Ordering {
                a.partial_cmp(&b).unwrap_or_else(|| a.total_cmp(&b))
            }
        }
    )*};
}
macro_rules! ranked_integers {
    ($($t:ty),*) => {$(
        impl Ranked for $t {
            fn rank(a: $t, b: $t) -> Ordering {
                a.cmp(&b)
            }
        }
    )*};
}
ranked_floats!(f32, f64);
ranked_integers!(i8, u8, i16, i32, i64);

/// The kernel of TopK: its attributes, `k` up to opset 9.
struct TopK {
    axis: i64,
    k: Option<i64>,
    largest: bool,
}

/// The elements of work above which the original gives TopK one more thread (`top_k.cc:173`).
const ELEMENTS_PER_THREAD: usize = 128 * 1024;

/// The `k` best of each run of `x` along the axis, `values` and `indices` laid out as the output: the rows before the
/// axis shared among `min(threads, rows, ⌊size · k / 131072⌋)` threads with `PartitionWork`, at least one, run with
/// `TrySimpleParallelFor` (`top_k.cc:167-174,318-326`), each thread writing its rows.
fn top_k<E: Ranked + Send + Sync>(
    parallel: &dyn Parallel,
    x: &[E],
    (dims, axis): (&[usize], usize),
    (k, largest): (usize, bool),
    values: &mut [E],
    indices: &mut [i64],
) -> Result<(), KernelError> {
    let rows = dims[..axis].iter().product::<usize>();
    let threads_needed = x.len() * k / ELEMENTS_PER_THREAD;
    let num_threads = threads_needed.min(degree_of_parallelism(parallel).min(rows)).max(1);
    let row_len = values.len() / rows.max(1);
    let (mut values, mut indices) = (values, indices);
    let mut shares = Vec::with_capacity(num_threads);
    for batch in 0..num_threads {
        let work = partition_work(batch, num_threads, rows);
        let (v, v_rest) = std::mem::take(&mut values).split_at_mut(work.len() * row_len);
        let (i, i_rest) = std::mem::take(&mut indices).split_at_mut(work.len() * row_len);
        (values, indices) = (v_rest, i_rest);
        shares.push((work, v, i));
    }
    try_simple_parallel_for(parallel, shares, &|_, (work, v, i)| {
        top_k_rows(x, (dims, axis), work, (k, largest), v, i)
    })
}

/// [`top_k`] of the rows `work`, into their part of the outputs.
fn top_k_rows<E: Ranked>(
    x: &[E],
    (dims, axis): (&[usize], usize),
    work: std::ops::Range<usize>,
    (k, largest): (usize, bool),
    values: &mut [E],
    indices: &mut [i64],
) -> Result<(), KernelError> {
    let (n, inner) = (dims[axis], dims[axis + 1..].iter().product::<usize>());
    let better = |a: E, b: E| {
        if largest { E::rank(a, b) == Ordering::Greater } else { E::rank(a, b) == Ordering::Less }
    };
    let mut order: Vec<usize> = Vec::with_capacity(n);
    for (local, r) in work.enumerate() {
        for j in 0..inner {
            let at = |l: usize| x[(r * n + l) * inner + j];
            let out = |l: usize| (local * k + l) * inner + j;
            if k == 1 {
                let mut best = 0;
                for l in 1..n {
                    if better(at(l), at(best)) {
                        best = l;
                    }
                }
                values[out(0)] = at(best);
                indices[out(0)] = as_i64(best)?;
                continue;
            }
            order.clear();
            order.extend(0..n);
            order.sort_by(|&a, &b| {
                let by_value = E::rank(at(a), at(b));
                (if largest { by_value.reverse() } else { by_value }).then(a.cmp(&b))
            });
            for (l, &pick) in order.iter().take(k).enumerate() {
                values[out(l)] = at(pick);
                indices[out(l)] = as_i64(pick)?;
            }
        }
    }
    Ok(())
}

impl TopK {
    fn k(&self, ctx: &KernelContext<'_>) -> Result<i64, KernelError> {
        if let Some(k) = self.k {
            return Ok(k);
        }
        let given = ctx.input(1).ok_or_else(|| {
            KernelError::Invalid(
                "input count mismatch, expected 2 inputs - the tensor to be processed and a tensor containing k value"
                    .into(),
            )
        })?;
        if given.shape().dims() != [1] {
            return Err(KernelError::Invalid("k tensor should be a 1D tensor of size 1".into()));
        }
        let k = given.as_slice::<i64>()?[0];
        if k < 0 {
            return Err(KernelError::Invalid("value of k must not be negative".into()));
        }
        Ok(k)
    }

    fn run<E: Ranked + Send + Sync>(
        &self,
        ctx: &mut KernelContext<'_>,
        x: &Tensor<'_>,
    ) -> Result<(), KernelError> {
        let dims = x.shape().dims();
        let axis = handle_negative_axis(self.axis, dims.len())?;
        let k = self.k(ctx)?;
        if as_i64(dims[axis])? < k {
            return Err(KernelError::Invalid(format!(
                "k argument [{k}] should not be greater than specified axis dim value [{}]",
                dims[axis]
            )));
        }
        let k = k as usize;
        let mut out_dims = dims.to_vec();
        out_dims[axis] = k;
        let shape = shape_of(&out_dims)?;
        let count: usize = out_dims.iter().product();
        let mut values = vec![E::default(); count];
        let mut indices = vec![0i64; count];
        if count > 0 {
            let (x, parallel) = (x.as_slice::<E>()?, ctx.parallel());
            top_k(parallel, x, (dims, axis), (k, self.largest), &mut values, &mut indices)?;
        }
        ctx.required_output(0, shape)?.as_mut_slice::<E>()?.copy_from_slice(&values);
        ctx.required_output(1, shape)?.as_mut_slice::<i64>()?.copy_from_slice(&indices);
        Ok(())
    }
}

impl OpKernel for TopK {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let x = ctx.required_input(0)?;
        match x.dtype() {
            DataType::F32 => self.run::<f32>(ctx, x),
            DataType::F64 => self.run::<f64>(ctx, x),
            DataType::I64 => self.run::<i64>(ctx, x),
            DataType::I32 => self.run::<i32>(ctx, x),
            DataType::I8 => self.run::<i8>(ctx, x),
            DataType::I16 => self.run::<i16>(ctx, x),
            DataType::U8 => self.run::<u8>(ctx, x),
            other => Err(KernelError::Invalid(format!("TopK: type {other} is not supported"))),
        }
    }
}

fn create_top_k(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    let axis = info.attr_int_or("axis", -1)?;
    if info.node().version < 10 {
        let k = info.attr_int("k")?;
        if k <= 0 {
            return Err(KernelError::Invalid(format!("TopK: k {k} must be positive")));
        }
        return Ok(Box::new(TopK { axis, k: Some(k), largest: true }));
    }
    Ok(Box::new(TopK { axis, k: None, largest: info.attr_int_or("largest", 1)? == 1 }))
}

/// Registers the kernels of TopK.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    for &range in FLOAT_RANGES {
        registry.register(def("TopK", range, &[(T, FLOAT_TYPES)]), create_top_k)?;
    }
    for &range in TYPED_RANGES {
        registry.register(def("TopK", range, &[(T, TYPED_TYPES)]), create_top_k)?;
    }
    Ok(())
}
