// Origin: 6ef8a2fa8b19007758fa4b4173c070ab1378488f76856de0556fd4242b533aff
// Origin: 67e022a464de9e46330b083a5b62f15b9c5a9cc55094db30b47d0f7387322875
// Origin: 7cd65c0dd26774bafb2a93b44369ed043087bdd6f99ea9578dc249a48400899b
//! Softmax, LogSoftmax and Hardmax (026 T242, FR-117), from the original's kernels on the CPU: each takes rows of the
//! input. Before version 13 a row is the 2-D view of the input whose rows start at axis `axis` (1 by default); from
//! version 13 a row runs along axis `axis` alone (the last by default), which the original reaches by moving that
//! axis last, computing, and moving it back, and which here reads and writes each row at its stride.
//!
//! The rows of float go with the job's threads to the softmax of `teseladb-infer-math`, which splits them as the
//! original's `MlasComputeSoftmax` (T280); those of double follow the original's `SoftmaxCPU`: the row's maximum, its
//! difference from each element as a product of the rows by one column with the job's threads (`math::Gemm<double>`
//! with the pool), the exponentials and their sum on the calling thread, then the quotient or, for the logarithm, the
//! difference less the logarithm of the sum (at least 1e-20). Hardmax puts 1
//! at the first element equal to the row's maximum and 0 elsewhere.

use teseladb_infer::exec::{
    KernelContext, KernelCreateFn, KernelError, KernelInfo, KernelRegistry, KernelRegistryError,
    OpKernel, Parallel,
};
use teseladb_infer::tensor::{DataType, Element};
use teseladb_infer_math::func::{self, SoftmaxMode};
use teseladb_infer_math::gemm::{Gemm, Transpose, gemm_batch};
use teseladb_infer_math::platform::FloatKernel;

use crate::math::unary::{Range, def, elements};

/// The operators of the family.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Softmax,
    LogSoftmax,
    Hardmax,
}

/// A kernel of the family: its operator, its axis as the node gives it, and whether the version is 13 or later.
struct RowKernel {
    kind: Kind,
    axis: i64,
    from_13: bool,
    kernel: FloatKernel,
}

/// The rows of a tensor: `count` rows of `width` elements, the elements of a row `stride` apart.
struct Rows {
    count: usize,
    width: usize,
    /// Elements between two consecutive elements of a row: 1 for contiguous rows.
    stride: usize,
    /// The size of the input's last axis when the original swaps the row's axis with it (version 13 and an axis
    /// before the last), else `stride`.
    last: usize,
}

impl Rows {
    /// The index in the tensor of element `k` of row `row`.
    fn at(&self, row: usize, k: usize) -> usize {
        let (outer, inner) = (row / self.stride, row % self.stride);
        outer * self.width * self.stride + k * self.stride + inner
    }

    /// The place of row `row` among the rows of the original's buffer. The original swaps the row's axis with the
    /// last one, so the axes after the row's axis run with the last one first, where here they keep their order.
    fn original_row(&self, row: usize) -> usize {
        if self.last == 0 || self.last == self.stride {
            return row;
        }
        let (outer, inner) = (row / self.stride, row % self.stride);
        let middle = self.stride / self.last;
        outer * self.stride + (inner % self.last) * middle + inner / self.last
    }
}

impl RowKernel {
    /// The rows of an input of `dims`.
    fn rows(&self, dims: &[usize]) -> Result<Rows, KernelError> {
        let rank = dims.len() as i64;
        let axis = if self.axis < 0 { self.axis + rank } else { self.axis };
        if axis < 0 || axis >= rank {
            return Err(KernelError::Invalid(format!(
                "axis {} is outside the rank {rank} of the input",
                self.axis
            )));
        }
        let axis = axis as usize;
        let before: usize = dims[..axis].iter().product();
        if !self.from_13 {
            return Ok(Rows {
                count: before,
                width: dims[axis..].iter().product(),
                stride: 1,
                last: 1,
            });
        }
        let after: usize = dims[axis + 1..].iter().product();
        let last = if axis + 1 < dims.len() { dims[dims.len() - 1] } else { after };
        Ok(Rows { count: before * after, width: dims[axis], stride: after, last })
    }

    /// Gathers the rows of `x` contiguous, computes them with `f` and scatters them into `y`.
    fn by_rows<E: Element>(
        rows: &Rows,
        x: &[E],
        y: &mut [E],
        f: impl FnOnce(&[E], &mut [E]) -> Result<(), KernelError>,
    ) -> Result<(), KernelError> {
        if rows.stride == 1 {
            return f(x, y);
        }
        let len = rows.count * rows.width;
        let gathered: Vec<E> =
            (0..len).map(|i| x[rows.at(i / rows.width, i % rows.width)]).collect();
        let mut out = vec![E::default(); len];
        f(&gathered, &mut out)?;
        for (i, v) in out.into_iter().enumerate() {
            y[rows.at(i / rows.width, i % rows.width)] = v;
        }
        Ok(())
    }

    fn compute_typed<E: RowFloat>(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let input = ctx.required_input(0)?;
        let rows = self.rows(input.shape().dims())?;
        let x = elements::<E>(input)?;
        let parallel = ctx.parallel();
        let y = ctx.required_output(0, *input.shape())?.as_mut_slice::<E>()?;
        if x.is_empty() {
            return Ok(());
        }
        let (kind, kernel, width) = (self.kind, self.kernel, rows.width);
        Self::by_rows(&rows, x, y, |x, y| match kind {
            Kind::Hardmax => {
                hardmax(x, y, width, |row| rows.original_row(row));
                Ok(())
            }
            Kind::Softmax | Kind::LogSoftmax => {
                E::softmax(parallel, kernel, x, y, width, kind == Kind::LogSoftmax)
            }
        })
    }
}

/// Hardmax of each row of `width` elements of `x` into `y`: 1 at the first element equal to the row's maximum as the
/// original computes it (`row_max`), and 0 elsewhere. A maximum that is NaN equals no element and leaves the row all
/// zeros, as in the original. `original_row` gives the place of each row in the original's buffer.
fn hardmax<E: RowFloat>(x: &[E], y: &mut [E], width: usize, original_row: impl Fn(usize) -> usize) {
    for (row_index, (row, out)) in x.chunks_exact(width).zip(y.chunks_exact_mut(width)).enumerate()
    {
        let max = row_max(row, original_row(row_index) * width);
        out.fill(E::default());
        if let Some(k) = row.iter().position(|v| *v == max) {
            out[k] = E::ONE;
        }
    }
}

/// Elements of a packet of the original's row maximum on x86_64 (four floats, the build without AVX).
const LANES: usize = 4;

/// The maximum of two elements as the original takes it, in the scalar and in the packet form alike: the second when
/// the first is less, else the first. A NaN first stays; a NaN second is dropped.
fn max_keep_first<E: RowFloat>(a: E, b: E) -> E {
    if a < b { b } else { a }
}

/// The maximum of `row`, which starts `offset` elements into a buffer aligned to a packet, as the original's
/// `math::RowwiseMax` computes it on x86_64: each row is a column of a matrix whose maximum is a vectorized reduction
/// of its library of linear algebra. With no NaN that is the largest element. With NaN the result depends on where
/// each NaN falls, and so does the original's: the elements before the first aligned packet (the head) and after the
/// last whole packet (the tail) are left out of the packets; the packets go in two accumulators, element by element,
/// that are then combined, plus a last single packet; the four lanes fold in halves (lane 0 with 2 and 1 with 3, then
/// 0 with 1); then the head and the tail fold in, in that order. A row with no whole packet folds left to right. Every
/// step is `max_keep_first`, so a NaN survives only where it is the first operand. Measured against the original
/// built with its pinned library on x86_64 (lane e026-ix): the same maximum on every one of 1,831 rows, NaN or not, of
/// widths 1 to 40. The original on aarch64 differs, as its packet maximum keeps any NaN; the port follows x86_64.
fn row_max<E: RowFloat>(row: &[E], offset: usize) -> E {
    let size = row.len();
    let start = ((LANES - offset % LANES) % LANES).min(size);
    let packets = (size - start) / LANES;
    if packets == 0 {
        return row[1..].iter().fold(row[0], |m, &v| max_keep_first(m, v));
    }
    let end = start + packets * LANES;
    let packet =
        |p: usize| -> [E; LANES] { std::array::from_fn(|lane| row[start + p * LANES + lane]) };
    let combine = |a: [E; LANES], b: [E; LANES]| -> [E; LANES] {
        std::array::from_fn(|lane| max_keep_first(a[lane], b[lane]))
    };
    let mut first = packet(0);
    if packets > 1 {
        let pairs = packets / 2;
        let mut second = packet(1);
        for pair in 1..pairs {
            first = combine(first, packet(2 * pair));
            second = combine(second, packet(2 * pair + 1));
        }
        first = combine(first, second);
        if packets % 2 == 1 {
            first = combine(first, packet(packets - 1));
        }
    }
    let halves = [max_keep_first(first[0], first[2]), max_keep_first(first[1], first[3])];
    let lanes = max_keep_first(halves[0], halves[1]);
    row[..start].iter().chain(&row[end..]).fold(lanes, |m, &v| max_keep_first(m, v))
}

/// The floats of the family.
trait RowFloat: Element + PartialOrd + Sync + Send {
    const ONE: Self;
    /// The softmax, or its logarithm, of each row of `width` elements of `x` into `y`.
    fn softmax(
        parallel: &dyn Parallel,
        kernel: FloatKernel,
        x: &[Self],
        y: &mut [Self],
        width: usize,
        log: bool,
    ) -> Result<(), KernelError>;
}

impl RowFloat for f32 {
    const ONE: f32 = 1.0;
    fn softmax(
        parallel: &dyn Parallel,
        kernel: FloatKernel,
        x: &[f32],
        y: &mut [f32],
        width: usize,
        log: bool,
    ) -> Result<(), KernelError> {
        let mode = SoftmaxMode { log, smooth: false, sink: 0.0 };
        func::softmax_threaded(parallel, kernel, x, y, width, mode)
            .map_err(|e| KernelError::Invalid(e.to_string()))
    }
}

impl RowFloat for f64 {
    const ONE: f64 = 1.0;
    fn softmax(
        parallel: &dyn Parallel,
        kernel: FloatKernel,
        x: &[f64],
        y: &mut [f64],
        width: usize,
        log: bool,
    ) -> Result<(), KernelError> {
        let rows = x.len() / width.max(1);
        let rowmax: Vec<f64> = x
            .chunks_exact(width)
            .map(|row| row.iter().copied().fold(row[0], |m, v| if m < v { v } else { m }))
            .collect();
        // `softmax_shared.cc:56-61`: X copied into Y, then Y - rowmax · 1ᵀ as a product of `rows × width × 1` with the
        // pool.
        y.copy_from_slice(x);
        let ones = vec![1.0f64; width];
        let product = Gemm {
            trans_a: Transpose::No,
            trans_b: Transpose::No,
            m: rows,
            n: width,
            k: 1,
            alpha: -1.0,
            a: &rowmax,
            lda: 1,
            b: &ones,
            ldb: width,
            beta: 1.0,
        };
        gemm_batch(parallel, kernel, &[product], vec![&mut *y], width)
            .map_err(|e| KernelError::Invalid(e.to_string()))?;
        for ((row, out), max) in x.chunks_exact(width).zip(y.chunks_exact_mut(width)).zip(rowmax) {
            for o in out.iter_mut() {
                *o = o.exp();
            }
            let sum: f64 = out.iter().sum();
            if log {
                let log_sum = sum.max(1e-20).ln();
                for (o, &v) in out.iter_mut().zip(row) {
                    *o = v - max - log_sum;
                }
            } else {
                for o in out.iter_mut() {
                    *o /= sum;
                }
            }
        }
        Ok(())
    }
}

impl OpKernel for RowKernel {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        match ctx.required_input(0)?.dtype() {
            DataType::F32 => self.compute_typed::<f32>(ctx),
            DataType::F64 if self.kind != Kind::Hardmax => self.compute_typed::<f64>(ctx),
            other => Err(KernelError::Invalid(format!("{} of {other}", ctx.op_type()))),
        }
    }

    fn math_kernels(&self) -> (Option<&'static str>, Option<&'static str>) {
        (Some(self.kernel.name()), None)
    }
}

fn create(
    info: &KernelInfo<'_>,
    kind: Kind,
    from_13: bool,
) -> Result<Box<dyn OpKernel>, KernelError> {
    let axis = info.attr_int_or("axis", if from_13 { -1 } else { 1 })?;
    Ok(Box::new(RowKernel { kind, axis, from_13, kernel: crate::cpu::float_kernel(info) }))
}

fn create_softmax(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    create(info, Kind::Softmax, false)
}

fn create_softmax_13(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    create(info, Kind::Softmax, true)
}

fn create_log_softmax(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    create(info, Kind::LogSoftmax, false)
}

fn create_log_softmax_13(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    create(info, Kind::LogSoftmax, true)
}

fn create_hardmax(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    create(info, Kind::Hardmax, false)
}

fn create_hardmax_13(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    create(info, Kind::Hardmax, true)
}

/// Registers Softmax, LogSoftmax and Hardmax in `registry`.
///
/// # Errors
///
/// [`KernelRegistryError::Conflict`] for a kernel already registered.
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    let floats: &[DataType] = &[DataType::F32, DataType::F64];
    let float: &[DataType] = &[DataType::F32];
    let ops: [(&str, &[DataType], KernelCreateFn, KernelCreateFn); 3] = [
        ("Softmax", floats, create_softmax, create_softmax_13),
        ("LogSoftmax", floats, create_log_softmax, create_log_softmax_13),
        ("Hardmax", float, create_hardmax, create_hardmax_13),
    ];
    for (op, types, before_13, from_13) in ops {
        let ranges: [(Range, KernelCreateFn); 3] =
            [((1, Some(10)), before_13), ((11, Some(12)), before_13), ((13, None), from_13)];
        for (range, create) in ranges {
            registry.register(def(op, range, &[("T", types)]), create)?;
        }
    }
    Ok(())
}
