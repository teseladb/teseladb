// Origin: 49c2b32d725977cd8db08b6430325c2a81684d1bdbd38b02393f458655761d04
// Origin: b4e71da4cfe0e42edaf6e875033472af1def850788933213a3d43ca8fc745c0e
// Origin: 79a751996f6abbd244472cefbb5d3e1065ffaab2b4fd61f1452707e799e82325
//! The poolings (026 T254, FR-117), from the original's kernels on the CPU (`pool.cc`, `pool.h` and `pool_base.h` of
//! `core/providers/cpu/nn`): AveragePool, MaxPool, LpPool, GlobalAveragePool, GlobalMaxPool and GlobalLpPool.
//!
//! As the original, AveragePool before opset 19, GlobalAveragePool, MaxPool before opset 8, GlobalMaxPool and a float
//! MaxPool from opset 8 with one output, row-major storage and no dilation go to the pooling of `teseladb-infer-math`
//! (the original's `MlasPool`), but an AveragePool with `ceil_mode` and `count_include_pad` goes to the reference loop
//! that clamps each window to the input and its tail padding. AveragePool from opset 19 always takes that loop;
//! MaxPool from opset 8 otherwise takes its loop with dilations and the index of each maximum; LpPool before opset 18
//! and GlobalLpPool take the plain loop of [`pool_task`], and LpPool from opset 18 its loop with dilations. The
//! original splits the channels among the threads of its pool; here they go to the job's threads (D-237, T280).

use teseladb_infer::exec::parallel::{TensorOpCost, blocks, degree_of_parallelism};
use teseladb_infer::exec::{
    KernelContext, KernelDef, KernelError, KernelInfo, KernelRegistry, KernelRegistryError,
    OpKernel, Parallel,
};
use teseladb_infer::tensor::{DataType, Element, TensorError, TensorShape};
use teseladb_infer_math::pool::{Pool, PoolKind};

use super::pool_attributes::PoolAttributes;
use super::pool_functors::{
    Geometry, MaxValue, PoolType, average_pool_task, lp_pool_task, max_pool_task, pool_task,
};

/// A range of opsets, the last one included; `None` for a range still open.
type Range = (i64, Option<i64>);

const FLOAT: &[DataType] = &[DataType::F32];
const MAX_POOL_8: &[DataType] = &[DataType::F32, DataType::F64];
const MAX_POOL_12: &[DataType] = &[DataType::F64, DataType::F32, DataType::I8, DataType::U8];
const INDICES: &[DataType] = &[DataType::I64];

fn invalid(message: impl Into<String>) -> KernelError {
    KernelError::Invalid(message.into())
}

/// Which of the original's kernels a node runs.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    /// `Pool<float, PoolType>`.
    Pool(PoolType),
    /// `AveragePoolV19<float>`.
    AveragePoolV19,
    /// `MaxPoolV8`.
    MaxPoolV8,
    /// `LpPoolV18<float>`.
    LpPoolV18 { p: i64 },
}

/// The kernel of a pooling: which loop it runs, its attributes and the number of outputs of its node.
struct PoolKernel {
    kind: Kind,
    attrs: PoolAttributes,
    output_count: usize,
}

/// The shape of `dims`.
fn shape_of(dims: &[i64]) -> Result<TensorShape, KernelError> {
    let dims: Vec<usize> = dims.iter().map(|&d| usize::try_from(d).unwrap_or(0)).collect();
    TensorShape::new(&dims).map_err(TensorError::from).map_err(KernelError::Tensor)
}

/// The loop of one channel: its index, its output and, for MaxPool, the indices of its maxima.
type ChannelTask<'a, T> = dyn Fn(usize, &mut [T], Option<&mut [i64]>) + Sync + 'a;

/// Runs `f` on every channel (its index, its output and the matching part of `indices`), the channels split among
/// the job's threads as the original's `RunLoop` splits them (`nn/pool.cc:40-42`): `TryParallelFor` over the
/// channels with the cost of its task, `{L, L, L}` for `L` the output elements of a channel times the elements of
/// the kernel (`nn/pool_functors.h:22-705`).
fn run_channels<T: Send>(
    parallel: &dyn Parallel,
    (total_channels, y_step): (usize, usize),
    kernel_shape: &[i64],
    y: &mut [T],
    indices: Option<&mut [i64]>,
    f: &ChannelTask<'_, T>,
) {
    if total_channels == 0 || y_step == 0 {
        return;
    }
    let loop_count = (y_step as i64 * kernel_shape.iter().product::<i64>()) as f64;
    let cost = TensorOpCost {
        bytes_loaded: loop_count,
        bytes_stored: loop_count,
        compute_cycles: loop_count,
    };
    let ranges = blocks(total_channels, &cost, degree_of_parallelism(parallel));
    let channel = |first: usize, y: &mut [T], mut i: Option<&mut [i64]>| {
        for (k, y_d) in y.chunks_mut(y_step).enumerate() {
            let i_d = i.as_deref_mut().map(|i| &mut i[k * y_step..(k + 1) * y_step]);
            f(first + k, y_d, i_d);
        }
    };
    if ranges.len() <= 1 {
        channel(0, y, indices);
        return;
    }
    let (mut y_rest, mut i_rest) = (y, indices);
    let mut tasks = Vec::with_capacity(ranges.len());
    for range in ranges {
        let (y_block, y_tail) = std::mem::take(&mut y_rest).split_at_mut(range.len() * y_step);
        y_rest = y_tail;
        let i_block = match i_rest.take() {
            Some(i) => {
                let (block, tail) = i.split_at_mut(range.len() * y_step);
                i_rest = Some(tail);
                Some(block)
            }
            None => None,
        };
        let mut i_block = i_block;
        tasks.push(move || channel(range.start, &mut *y_block, i_block.take()));
    }
    let mut refs: Vec<&mut (dyn FnMut() + Send)> =
        tasks.iter_mut().map(|t| t as &mut (dyn FnMut() + Send)).collect();
    parallel.run(&mut refs);
}

impl PoolKernel {
    /// The geometry of a pooling of `x_dims` into `output_dims` with `kernel_shape` and `pads`.
    fn geometry(
        &self,
        x_dims: &[i64],
        output_dims: &[i64],
        kernel_shape: &[i64],
        pads: &[i64],
    ) -> Geometry {
        let rank = kernel_shape.len();
        let ones = vec![1i64; rank];
        Geometry {
            input: x_dims[2..].to_vec(),
            pooled: output_dims[2..].to_vec(),
            kernel: kernel_shape.to_vec(),
            strides: if self.attrs.global_pooling {
                ones.clone()
            } else {
                self.attrs.strides.clone()
            },
            dilations: if self.attrs.global_pooling { ones } else { self.attrs.dilations.clone() },
            pads: pads.to_vec(),
        }
    }

    /// The original's `PoolBase::Compute`: the pooling of `teseladb-infer-math` of kind `kind`.
    fn pool_base_compute(
        &self,
        ctx: &mut KernelContext<'_>,
        kind: PoolKind,
    ) -> Result<(), KernelError> {
        let x = ctx.required_input(0)?;
        let x_shape = x.shape();
        let input_dims = x_shape.rank();
        if input_dims < 3 {
            return Err(invalid("Input dimension cannot be less than 3."));
        }
        let pooling_dims = input_dims - 2;
        if pooling_dims > 3 {
            return Err(invalid("Unsupported pooling size."));
        }
        if !self.attrs.global_pooling && pooling_dims != self.attrs.kernel_shape.len() {
            return Err(invalid("kernel_shape num_dims is not compatible with X num_dims."));
        }
        let mut pads = self.attrs.pads.clone();
        let output_dims =
            self.attrs.set_output_size(x_shape, x_shape.dims()[1] as i64, &mut pads)?;
        let output_shape = shape_of(&output_dims)?;
        let parallel = ctx.parallel();
        let y = ctx.required_output(0, output_shape)?.as_mut_slice::<f32>()?;
        if y.is_empty() {
            return Ok(());
        }
        let to_usize = |values: &[i64]| -> Result<Vec<usize>, KernelError> {
            values
                .iter()
                .map(|&v| {
                    usize::try_from(v)
                        .map_err(|_| invalid(format!("Unsupported pooling value: {v}")))
                })
                .collect()
        };
        let (kernel, padding, strides) =
            (to_usize(&self.attrs.kernel_shape)?, to_usize(&pads)?, to_usize(&self.attrs.strides)?);
        let output = to_usize(&output_dims)?;
        let global = self.attrs.global_pooling;
        let pool = Pool {
            kind,
            input_shape: x_shape.dims(),
            kernel_shape: (!global).then_some(kernel.as_slice()),
            padding: (!global).then_some(padding.as_slice()),
            strides: (!global).then_some(strides.as_slice()),
            output_shape: &output,
        };
        pool.run_threaded(parallel, x.as_slice::<f32>()?, y).map_err(|e| invalid(e.to_string()))
    }

    /// The original's `Pool<float, PoolType>::Compute`: the plain loop of [`pool_task`].
    fn pool_compute(&self, ctx: &mut KernelContext<'_>, pool: PoolType) -> Result<(), KernelError> {
        let x = ctx.required_input(0)?;
        let x_shape = x.shape();
        if x_shape.rank() < 3 {
            return Err(invalid("Input dimension cannot be less than 3."));
        }
        let x_dims: Vec<i64> = x_shape.dims().iter().map(|&d| d as i64).collect();
        let mut pads = self.attrs.pads.clone();
        let mut kernel_shape = self.attrs.kernel_shape.clone();
        if self.attrs.global_pooling {
            kernel_shape = x_dims[2..].to_vec();
            pads = vec![0; kernel_shape.len()];
        }
        let output_dims = self.attrs.set_output_size(x_shape, x_dims[1], &mut pads)?;
        if !(1..=3).contains(&kernel_shape.len()) {
            return Err(invalid("Unsupported pooling size : "));
        }
        let geometry = self.geometry(&x_dims, &output_dims, &kernel_shape, &pads);
        let x_data = x.as_slice::<f32>()?;
        let parallel = ctx.parallel();
        let y = ctx.required_output(0, shape_of(&output_dims)?)?.as_mut_slice::<f32>()?;
        let (x_step, y_step) = (steps(&x_dims), steps(&output_dims));
        let total_channels = (x_dims[0] * x_dims[1]) as usize;
        run_channels(parallel, (total_channels, y_step), &kernel_shape, y, None, &|c, y_d, _| {
            pool_task(&geometry, pool, &x_data[c * x_step..(c + 1) * x_step], y_d);
        });
        Ok(())
    }

    /// The original's `ComputeAveragePoolReference`: the loop of [`average_pool_task`].
    fn average_pool_reference(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let x = ctx.required_input(0)?;
        let x_shape = x.shape();
        if x_shape.rank() < 3 {
            return Err(invalid("Input dimension cannot be less than 3."));
        }
        let pooling_dims = x_shape.rank() - 2;
        if pooling_dims > 3 {
            return Err(invalid("Unsupported pooling size."));
        }
        if pooling_dims != self.attrs.kernel_shape.len() {
            return Err(invalid("kernel_shape num_dims is not compatible with X num_dims."));
        }
        let x_dims: Vec<i64> = x_shape.dims().iter().map(|&d| d as i64).collect();
        let mut pads = self.attrs.pads.clone();
        let output_dims = self.attrs.set_output_size(x_shape, x_dims[1], &mut pads)?;
        let geometry = self.geometry(&x_dims, &output_dims, &self.attrs.kernel_shape, &pads);
        let x_data = x.as_slice::<f32>()?;
        let parallel = ctx.parallel();
        let y = ctx.required_output(0, shape_of(&output_dims)?)?.as_mut_slice::<f32>()?;
        let (x_step, y_step) = (steps(&x_dims), steps(&output_dims));
        let total_channels = (x_dims[0] * x_dims[1]) as usize;
        let count_include_pad = self.attrs.count_include_pad;
        let kernel_shape = &self.attrs.kernel_shape;
        run_channels(parallel, (total_channels, y_step), kernel_shape, y, None, &|c, y_d, _| {
            average_pool_task(
                &geometry,
                count_include_pad,
                &x_data[c * x_step..(c + 1) * x_step],
                y_d,
            );
        });
        Ok(())
    }

    /// The original's `MaxPoolV8::ComputeImpl<T>`.
    fn max_pool_v8<T: MaxValue + Element + Send + Sync>(
        &self,
        ctx: &mut KernelContext<'_>,
    ) -> Result<(), KernelError> {
        let need_dilation = self.attrs.dilations.iter().any(|&d| d > 1);
        if T::DATA_TYPE == DataType::F32
            && self.output_count == 1
            && self.attrs.storage_order == 0
            && !need_dilation
        {
            return self.pool_base_compute(ctx, PoolKind::Maximum);
        }
        let x = ctx.required_input(0)?;
        let x_shape = x.shape();
        if x_shape.rank() < 3 {
            return Err(invalid("Input dimension cannot be less than 3."));
        }
        let x_dims: Vec<i64> = x_shape.dims().iter().map(|&d| d as i64).collect();
        let mut pads = self.attrs.pads.clone();
        let output_dims = self.attrs.set_output_size(x_shape, x_dims[1], &mut pads)?;
        if !(1..=3).contains(&self.attrs.kernel_shape.len()) {
            return Err(invalid("Unsupported pooling size : "));
        }
        let geometry = self.geometry(&x_dims, &output_dims, &self.attrs.kernel_shape, &pads);
        let x_data = x.as_slice::<T>()?;
        let parallel = ctx.parallel();
        let shape = shape_of(&output_dims)?;
        let (x_step, y_step) = (steps(&x_dims), steps(&output_dims));
        let total_channels = (x_dims[0] * x_dims[1]) as usize;
        let wants_indices = ctx.output_type(1).is_some() && self.output_count > 1;
        let mut indices =
            if wants_indices { vec![0i64; total_channels * y_step] } else { Vec::new() };
        let storage_order = self.attrs.storage_order;
        let y = ctx.required_output(0, shape)?.as_mut_slice::<T>()?;
        run_channels(
            parallel,
            (total_channels, y_step),
            &self.attrs.kernel_shape,
            y,
            wants_indices.then_some(indices.as_mut_slice()),
            &|c, y_d, i_d| {
                let x_d = &x_data[c * x_step..(c + 1) * x_step];
                max_pool_task(&geometry, (c as i64, x_step as i64, storage_order), x_d, y_d, i_d);
            },
        );
        if wants_indices && let Some(i) = ctx.output(1, shape)? {
            i.as_mut_slice::<i64>()?.copy_from_slice(&indices);
        }
        Ok(())
    }

    /// The original's `LpPoolV18<float>::Compute`.
    fn lp_pool_v18(&self, ctx: &mut KernelContext<'_>, p: i64) -> Result<(), KernelError> {
        let x = ctx.required_input(0)?;
        let x_shape = x.shape();
        if x_shape.rank() < 3 {
            return Err(invalid("Input dimension cannot be less than 3."));
        }
        let x_dims: Vec<i64> = x_shape.dims().iter().map(|&d| d as i64).collect();
        let mut pads = self.attrs.pads.clone();
        let output_dims = self.attrs.set_output_size(x_shape, x_dims[1], &mut pads)?;
        let kernel_dims = self.attrs.kernel_shape.len();
        if !(1..=3).contains(&kernel_dims) {
            return Err(invalid(format!("Unsupported kernel dimension : {kernel_dims}")));
        }
        let geometry = self.geometry(&x_dims, &output_dims, &self.attrs.kernel_shape, &pads);
        let x_data = x.as_slice::<f32>()?;
        let parallel = ctx.parallel();
        let y = ctx.required_output(0, shape_of(&output_dims)?)?.as_mut_slice::<f32>()?;
        let (x_step, y_step) = (steps(&x_dims), steps(&output_dims));
        let total_channels = (x_dims[0] * x_dims[1]) as usize;
        let kernel_shape = &self.attrs.kernel_shape;
        run_channels(parallel, (total_channels, y_step), kernel_shape, y, None, &|c, y_d, _| {
            lp_pool_task(&geometry, p, &x_data[c * x_step..(c + 1) * x_step], y_d);
        });
        Ok(())
    }
}

/// The elements of one channel of `dims` (`N`, `C`, then the spatial dimensions).
fn steps(dims: &[i64]) -> usize {
    dims[2..].iter().map(|&d| usize::try_from(d).unwrap_or(0)).product()
}

impl OpKernel for PoolKernel {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        match self.kind {
            Kind::Pool(PoolType::Max) => self.pool_base_compute(ctx, PoolKind::Maximum),
            Kind::Pool(PoolType::Average { count_include_pad }) => {
                if self.attrs.ceil_mode == 1 && count_include_pad && !self.attrs.global_pooling {
                    return self.average_pool_reference(ctx);
                }
                let kind = if count_include_pad {
                    PoolKind::AverageIncludePad
                } else {
                    PoolKind::AverageExcludePad
                };
                self.pool_base_compute(ctx, kind)
            }
            Kind::Pool(pool @ PoolType::Lp { .. }) => self.pool_compute(ctx, pool),
            Kind::AveragePoolV19 => self.average_pool_reference(ctx),
            Kind::LpPoolV18 { p } => self.lp_pool_v18(ctx, p),
            Kind::MaxPoolV8 => match ctx.required_input(0)?.dtype() {
                DataType::F32 => self.max_pool_v8::<f32>(ctx),
                DataType::F64 => self.max_pool_v8::<f64>(ctx),
                DataType::I8 => self.max_pool_v8::<i8>(ctx),
                DataType::U8 => self.max_pool_v8::<u8>(ctx),
                other => Err(invalid(format!("MaxPool: type {other} is not supported"))),
            },
        }
    }
}

/// Builds the kernel of the node: its attributes as the original's `PoolBase` reads them, and `p` for LpPool and
/// GlobalLpPool.
fn create(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    let op_name = info.node().op_type.as_str();
    let start_version = info.def().since_version().0;
    let attrs = PoolAttributes::new(info, op_name, start_version)?;
    let p = || info.attr_int_or("p", 2);
    let kind = match (op_name, start_version) {
        ("AveragePool", v) if v >= 19 => Kind::AveragePoolV19,
        ("AveragePool" | "GlobalAveragePool", _) => {
            Kind::Pool(PoolType::Average { count_include_pad: attrs.count_include_pad })
        }
        ("MaxPool", v) if v >= 8 => Kind::MaxPoolV8,
        ("MaxPool" | "GlobalMaxPool", _) => Kind::Pool(PoolType::Max),
        ("LpPool", v) if v >= 18 => Kind::LpPoolV18 { p: p()? },
        ("LpPool" | "GlobalLpPool", _) => Kind::Pool(PoolType::Lp { p: p()? }),
        _ => return Err(invalid(format!("{op_name} is not a pooling"))),
    };
    Ok(Box::new(PoolKernel { kind, attrs, output_count: info.output_count() }))
}

/// The definition of a kernel of `op` for `range` with `constraints`.
fn def_with(
    op: &'static str,
    range: Range,
    constraints: &[(&'static str, &[DataType])],
) -> KernelDef {
    let builder = KernelDef::builder(op);
    let mut builder = match range {
        (start, Some(end)) => builder.since_versions(start, end),
        (start, None) => builder.since_version(start),
    };
    for &(name, types) in constraints {
        builder = builder.type_constraint(name, types);
    }
    builder.build()
}

/// The kernels the original registers, with their ranges and types.
const KERNELS: &[(&str, Range, &[DataType])] = &[
    ("AveragePool", (7, Some(9)), FLOAT),
    ("AveragePool", (10, Some(10)), FLOAT),
    ("AveragePool", (11, Some(18)), FLOAT),
    ("AveragePool", (19, Some(21)), FLOAT),
    ("AveragePool", (22, None), FLOAT),
    ("MaxPool", (1, Some(7)), FLOAT),
    ("MaxPool", (8, Some(11)), MAX_POOL_8),
    ("MaxPool", (12, Some(21)), MAX_POOL_12),
    ("MaxPool", (22, None), MAX_POOL_12),
    ("LpPool", (2, Some(10)), FLOAT),
    ("LpPool", (11, Some(17)), FLOAT),
    ("LpPool", (18, Some(21)), FLOAT),
    ("LpPool", (22, None), FLOAT),
    ("GlobalLpPool", (2, None), FLOAT),
    ("GlobalAveragePool", (1, Some(21)), FLOAT),
    ("GlobalAveragePool", (22, None), FLOAT),
    ("GlobalMaxPool", (1, Some(21)), FLOAT),
    ("GlobalMaxPool", (22, None), FLOAT),
];

/// Registers the kernels of the poolings.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    for &(op, range, types) in KERNELS {
        let def = if op == "MaxPool" && range.0 >= 8 {
            def_with(op, range, &[("T", types), ("I", INDICES)])
        } else {
            def_with(op, range, &[("T", types)])
        };
        registry.register(def, create)?;
    }
    Ok(())
}
