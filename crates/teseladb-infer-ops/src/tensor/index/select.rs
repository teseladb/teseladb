// Origin: 6a283f8244ab4c495f779e8bc8671637b67a56c8e13db4e62cf4137090e91c3d
// Origin: e19845be986c95df13d14e892925fa74a1225fe1e49d31c3e9521dad8089ce78
// Origin: 7bbb7724d525fd7fa62b8a5828f3b925a107e5357b47e3782d7ed842e4c6c055
// Origin: d50908d0da2eb2b9384ab56908a403da60652bf677aae1b057db494345fbf73c
// Origin: dfeccdcf677e16ac0c78f9a27aa6a42facc1b784a20f1b425629052400c26380
// Origin: ca1436c7f26a79e20275d22666273700bcbd8afc9898eb6f7fa0735c1e46d786
//! Compress, NonZero and Unique (026 T246, FR-117), from the original's kernels on the CPU (`compress`, `nonzero_op`
//! and `unique` of `core/providers/cpu/tensor`).
//!
//! Compress keeps the slices along `axis` (the elements of the flattened input without it) whose condition is true; a
//! condition longer than the axis is read only as far as the axis goes. NonZero gives the coordinates of the elements
//! other than zero, one row per dimension (one row for a scalar). Unique gives the distinct elements (the distinct
//! slices along `axis` when it is given) sorted, or in the order they first appear when `sorted` is 0, with the index
//! of the first appearance of each, the place of each input element among them and how many times each appears.

use std::cmp::Ordering;

use teseladb_infer::exec::{
    KernelContext, KernelError, KernelInfo, KernelRegistry, KernelRegistryError, OpKernel,
};
use teseladb_infer::tensor::{DataType, Element, Tensor};

use super::{Range, T, as_i64, def, handle_negative_axis, shape_of};

const COMPRESS_RANGES: &[Range] = &[(9, Some(10)), (11, None)];
const NON_ZERO_RANGES: &[Range] = &[(9, Some(12)), (13, None)];
const UNIQUE_RANGES: &[Range] = &[(11, None)];
/// The type constraint of Compress's condition.
const T1: &str = "T1";
/// The element types of NonZero's kernels.
const NON_ZERO_TYPES: &[DataType] =
    &[DataType::Bool, DataType::F32, DataType::I32, DataType::I64, DataType::U8];
/// The element types of Unique's kernels.
const UNIQUE_TYPES: &[DataType] = &[DataType::F32, DataType::I64, DataType::I8, DataType::F64];

/// The kernel of Compress: its attribute `axis`, when given.
struct Compress {
    axis: Option<i64>,
}

impl OpKernel for Compress {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let input = ctx.required_input(0)?;
        let condition = ctx.required_input(1)?.as_slice::<bool>()?;
        let dims = input.shape().dims();
        let axis = self.axis.map(|a| handle_negative_axis(a, dims.len())).transpose()?;
        let length = axis.map_or(input.len(), |a| dims[a]);
        let kept: Vec<usize> = (0..length.min(condition.len())).filter(|&i| condition[i]).collect();
        let out_dims = match axis {
            Some(a) => {
                dims.iter().enumerate().map(|(d, &n)| if d == a { kept.len() } else { n }).collect()
            }
            None => vec![kept.len()],
        };
        let output = ctx.required_output(0, shape_of(&out_dims)?)?;
        if kept.is_empty() {
            return Ok(());
        }
        let (outer, inner) = match axis {
            Some(a) => (dims[..a].iter().product(), dims[a + 1..].iter().product()),
            None => (1, 1),
        };
        with_element!(input.dtype(), E => {
            let src = input.as_slice::<E>()?;
            let dst = output.as_mut_slice::<E>()?;
            let mut at = 0;
            for o in 0..outer {
                for &k in &kept {
                    let from = (o * length + k) * inner;
                    dst[at..at + inner].copy_from_slice(&src[from..from + inner]);
                    at += inner;
                }
            }
            Ok(())
        })
    }
}

fn create_compress(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    let axis = info.attribute("axis").map(|_| info.attr_int("axis")).transpose()?;
    Ok(Box::new(Compress { axis }))
}

/// The kernel of NonZero.
struct NonZero;

/// The flat positions of the elements of `values` other than zero.
fn non_zero_positions<E: Element>(values: &[E]) -> Vec<usize> {
    let zero = E::default();
    values.iter().enumerate().filter(|(_, v)| **v != zero).map(|(i, _)| i).collect()
}

impl OpKernel for NonZero {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let input = ctx.required_input(0)?;
        let positions =
            with_element!(input.dtype(), E => non_zero_positions::<E>(input.as_slice::<E>()?));
        let dims = input.shape().dims();
        let rank = dims.len().max(1);
        let output = ctx.required_output(0, shape_of(&[rank, positions.len()])?)?;
        let rows = output.as_mut_slice::<i64>()?;
        let count = positions.len();
        for (column, &flat) in positions.iter().enumerate() {
            let mut remain = flat;
            for d in (0..dims.len()).rev() {
                rows[d * count + column] = as_i64(remain % dims[d])?;
                remain /= dims[d];
            }
        }
        Ok(())
    }
}

fn create_non_zero(_info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(NonZero))
}

/// The kernel of Unique: its attributes `axis`, when given, and `sorted`.
struct Unique {
    axis: Option<i64>,
    sorted: bool,
}

/// The original's order of its map of distinct items: the items compared one by one with `<`, two of them equal when
/// neither is below the other.
fn lexicographic<E: PartialOrd>(a: &[E], b: &[E]) -> Ordering {
    for (x, y) in a.iter().zip(b) {
        if x < y {
            return Ordering::Less;
        }
        if y < x {
            return Ordering::Greater;
        }
    }
    a.len().cmp(&b.len())
}

/// The distinct items of `items` in the order they first appear, the positions of each, the place of each item among
/// them, and the order of the distinct items sorted.
struct Distinct {
    first_seen: Vec<usize>,
    positions: Vec<Vec<usize>>,
    inverse: Vec<usize>,
    sorted: Vec<usize>,
}

fn distinct<E: Element + PartialOrd>(items: &[Vec<E>]) -> Distinct {
    let mut found = Distinct {
        first_seen: Vec::new(),
        positions: Vec::new(),
        inverse: Vec::new(),
        sorted: Vec::new(),
    };
    for (i, item) in items.iter().enumerate() {
        let search =
            found.sorted.binary_search_by(|&u| lexicographic(&items[found.first_seen[u]], item));
        let unique = match search {
            Ok(at) => found.sorted[at],
            Err(at) => {
                let unique = found.first_seen.len();
                found.first_seen.push(i);
                found.positions.push(Vec::new());
                found.sorted.insert(at, unique);
                unique
            }
        };
        found.positions[unique].push(i);
        found.inverse.push(unique);
    }
    found
}

impl Unique {
    fn run<E: Element + PartialOrd>(
        &self,
        ctx: &mut KernelContext<'_>,
        input: &Tensor<'_>,
    ) -> Result<(), KernelError> {
        let values = input.as_slice::<E>()?;
        let dims = input.shape().dims();
        let axis = self.axis.map(|a| handle_negative_axis(a, dims.len())).transpose()?;
        let (rows, n_axis, columns) = match axis {
            Some(a) => (
                dims[..a].iter().product::<usize>(),
                dims[a],
                dims[a + 1..].iter().product::<usize>(),
            ),
            None => (1, values.len(), 1),
        };
        let items: Vec<Vec<E>> = (0..n_axis)
            .map(|idx| {
                (0..rows)
                    .flat_map(|r| {
                        values[(r * n_axis + idx) * columns..(r * n_axis + idx + 1) * columns]
                            .to_vec()
                    })
                    .collect()
            })
            .collect();
        let found = distinct(&items);
        let count = found.first_seen.len();
        // The place in the output of each distinct item, by the order of first appearance.
        let mut place = vec![0; count];
        for (rank, &u) in found.sorted.iter().enumerate() {
            place[u] = if self.sorted { rank } else { u };
        }
        let y_dims: Vec<usize> = match axis {
            Some(a) => {
                dims.iter().enumerate().map(|(d, &n)| if d == a { count } else { n }).collect()
            }
            None => vec![count],
        };
        let y = ctx.required_output(0, shape_of(&y_dims)?)?.as_mut_slice::<E>()?;
        for u in 0..count {
            for (r, run) in items[found.first_seen[u]].chunks(columns.max(1)).enumerate() {
                let at = (r * count + place[u]) * columns;
                y[at..at + columns].copy_from_slice(run);
            }
        }
        let by_place = |value: &dyn Fn(usize) -> usize| -> Result<Vec<i64>, KernelError> {
            let mut out = vec![0; count];
            for u in 0..count {
                out[place[u]] = as_i64(value(u))?;
            }
            Ok(out)
        };
        let first = by_place(&|u| found.first_seen[u])?;
        let counts = by_place(&|u| found.positions[u].len())?;
        if let Some(t) = ctx.output(1, shape_of(&[count])?)? {
            t.as_mut_slice::<i64>()?.copy_from_slice(&first);
        }
        if let Some(t) = ctx.output(2, shape_of(&[found.inverse.len()])?)? {
            for (y, &u) in t.as_mut_slice::<i64>()?.iter_mut().zip(&found.inverse) {
                *y = as_i64(place[u])?;
            }
        }
        if let Some(t) = ctx.output(3, shape_of(&[count])?)? {
            t.as_mut_slice::<i64>()?.copy_from_slice(&counts);
        }
        Ok(())
    }
}

impl OpKernel for Unique {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let input = ctx.required_input(0)?;
        match input.dtype() {
            DataType::F32 => self.run::<f32>(ctx, input),
            DataType::F64 => self.run::<f64>(ctx, input),
            DataType::I8 => self.run::<i8>(ctx, input),
            DataType::I64 => self.run::<i64>(ctx, input),
            other => Err(KernelError::Invalid(format!("Unsupported tensor type of {other}"))),
        }
    }
}

fn create_unique(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    let axis = info.attribute("axis").map(|_| info.attr_int("axis")).transpose()?;
    Ok(Box::new(Unique { axis, sorted: info.attr_int_or("sorted", 1)? == 1 }))
}

/// Registers the kernels of Compress, NonZero and Unique.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    let bool_only: &[DataType] = &[DataType::Bool];
    for &range in COMPRESS_RANGES {
        registry.register(
            def("Compress", range, &[(T, &DataType::ALL), (T1, bool_only)]),
            create_compress,
        )?;
    }
    for &range in NON_ZERO_RANGES {
        registry.register(def("NonZero", range, &[(T, NON_ZERO_TYPES)]), create_non_zero)?;
    }
    for &range in UNIQUE_RANGES {
        registry.register(def("Unique", range, &[(T, UNIQUE_TYPES)]), create_unique)?;
    }
    Ok(())
}
