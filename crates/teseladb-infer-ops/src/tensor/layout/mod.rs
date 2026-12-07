// Origin: 35fd2e6572891ebf6302f71bb93973f77e10b7ef73b673ee0b317c98e32c80c6
// Origin: fa525e560855bb1639674a818b7aa231b92176993c769cae3c492905ef80fd19
// Origin: b366d775d99c5a2f86f898c11dd6ffb35aef444b630eddae81cabc969b0cd21f
// Origin: ca79f3eca15ef81da06adf46e040a6ffeac9dc2e921f80bd65a1fbf3a37eb817
//! The shape and layout operators (026 T244, FR-117), from the original's kernels on the CPU
//! (`core/providers/cpu/tensor`, and `nn` for Flatten): Shape, Size, Identity and Flatten here, and each other family
//! in its own module (Reshape, Squeeze and Unsqueeze in `reshape`).
//!
//! Flatten copies its input into a matrix whose rows are the dimensions before `axis` (1 by default) and whose columns
//! are those from it; a negative axis counts from the end, and an axis above the rank is refused.
//!
//! Shape gives the dimensions of its input as int64, from `start` (0 by default) to `end` (the rank by default), each
//! one counted from the end when negative and clamped to the rank. Size gives the number of elements of its input as
//! an int64 scalar. Identity copies its input. The kernels are registered as the original registers them, by operator
//! and version range, for every element type of contracts/graph-runtime.md; strings, sequences and optional values
//! stay out with their types.

use teseladb_infer::exec::{
    KernelContext, KernelDef, KernelError, KernelInfo, KernelRegistry, KernelRegistryError,
    OpKernel,
};
use teseladb_infer::tensor::{DataType, Element, Tensor, TensorError, TensorShape};

/// Runs `$body` with `$E` the element type of `$dtype`, a [`DataType`] in scope where it is called.
macro_rules! with_element {
    ($dtype:expr, $E:ident => $body:expr) => {
        with_element!(@ $dtype, $E, $body, F32 f32, F64 f64, Bool bool, I8 i8, U8 u8, I16 i16, U16 u16,
            I32 i32, U32 u32, I64 i64, U64 u64)
    };
    (@ $dtype:expr, $E:ident, $body:expr, $($variant:ident $t:ty),*) => {
        match $dtype {
            $(DataType::$variant => {
                type $E = $t;
                $body
            })*
        }
    };
}

/// A version range as the original registers it: closed, or open at its end (`None`).
type Range = (i64, Option<i64>);

/// The type constraint of the data input.
const T: &str = "T";
/// The type constraint of the int64 output of Shape and Size.
const T1: &str = "T1";
/// The type constraint of Identity from opset 14, which also takes sequences and optional values.
const V: &str = "V";

const SHAPE_RANGES: &[Range] = &[
    (1, Some(12)),
    (13, Some(14)),
    (15, Some(18)),
    (19, Some(20)),
    (21, Some(22)),
    (23, Some(23)),
    (24, Some(24)),
    (25, None),
];
const SIZE_RANGES: &[Range] = &[
    (1, Some(12)),
    (13, Some(18)),
    (19, Some(20)),
    (21, Some(22)),
    (23, Some(23)),
    (24, Some(24)),
    (25, None),
];
const FLATTEN_RANGES: &[Range] = &[
    (1, Some(8)),
    (9, Some(10)),
    (11, Some(12)),
    (13, Some(20)),
    (21, Some(22)),
    (23, Some(23)),
    (24, Some(24)),
    (25, None),
];
const IDENTITY_T_RANGES: &[Range] = &[(1, Some(12)), (13, Some(13))];
const IDENTITY_V_RANGES: &[Range] = &[
    (14, Some(15)),
    (16, Some(18)),
    (19, Some(20)),
    (21, Some(22)),
    (23, Some(23)),
    (24, Some(24)),
    (25, None),
];

/// The definition of a kernel of `op` for `range`, with `constraints`.
fn def(op: &'static str, range: Range, constraints: &[(&'static str, &[DataType])]) -> KernelDef {
    let builder = KernelDef::builder(op);
    let builder = match range {
        (start, Some(end)) => builder.since_versions(start, end),
        (start, None) => builder.since_version(start),
    };
    constraints.iter().fold(builder, |b, (name, types)| b.type_constraint(name, types)).build()
}

/// The shape of `dims`.
fn shape_of(dims: &[usize]) -> Result<TensorShape, KernelError> {
    TensorShape::new(dims).map_err(TensorError::from).map_err(KernelError::Tensor)
}

/// A dimension or a count as the int64 the operators give.
fn as_i64(value: usize) -> Result<i64, KernelError> {
    i64::try_from(value).map_err(|_| KernelError::Invalid(format!("{value} does not fit in int64")))
}

/// The kernel of Shape: the slice `[start, end)` of the input's dimensions.
struct Shape {
    start: i64,
    end: i64,
}

/// `index` counted from the end of `rank` when negative, then clamped to `[0, rank]`, as the original's Shape.
fn clamp_to_rank(index: i64, rank: i64) -> i64 {
    let index = if index < 0 { index + rank } else { index };
    index.clamp(0, rank)
}

impl OpKernel for Shape {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let dims = ctx.required_input(0)?.shape().dims().to_vec();
        let rank = as_i64(dims.len())?;
        let (start, end) = (clamp_to_rank(self.start, rank), clamp_to_rank(self.end, rank));
        // Both clamped to [0, rank], so the slice is within the dimensions when it is not empty.
        let slice = if end > start { &dims[start as usize..end as usize] } else { &[][..] };
        let values: Vec<i64> = slice.iter().map(|&d| as_i64(d)).collect::<Result<_, _>>()?;
        let output = ctx.required_output(0, shape_of(&[values.len()])?)?;
        output.as_mut_slice::<i64>()?.copy_from_slice(&values);
        Ok(())
    }
}

fn create_shape(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(Shape {
        start: info.attr_int_or("start", 0)?,
        end: info.attr_int_or("end", i64::MAX)?,
    }))
}

/// The kernel of Size: the number of elements of the input, as a scalar.
struct Size;

impl OpKernel for Size {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let count = as_i64(ctx.required_input(0)?.len())?;
        let output = ctx.required_output(0, shape_of(&[])?)?;
        output.as_mut_slice::<i64>()?[0] = count;
        Ok(())
    }
}

fn create_size(_info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(Size))
}

/// Copies the elements of `src` into `dst`, both of element type `E` and of the same number of elements.
fn copy_as<E: Element>(src: &Tensor<'_>, dst: &mut Tensor<'static>) -> Result<(), KernelError> {
    dst.as_mut_slice::<E>()?.copy_from_slice(src.as_slice::<E>()?);
    Ok(())
}

/// Copies the elements of `src` into `dst`, of the same element type and number of elements, whatever the type.
pub(crate) fn copy_elements(
    src: &Tensor<'_>,
    dst: &mut Tensor<'static>,
) -> Result<(), KernelError> {
    match src.dtype() {
        DataType::F32 => copy_as::<f32>(src, dst),
        DataType::F64 => copy_as::<f64>(src, dst),
        DataType::Bool => copy_as::<bool>(src, dst),
        DataType::I8 => copy_as::<i8>(src, dst),
        DataType::U8 => copy_as::<u8>(src, dst),
        DataType::I16 => copy_as::<i16>(src, dst),
        DataType::U16 => copy_as::<u16>(src, dst),
        DataType::I32 => copy_as::<i32>(src, dst),
        DataType::U32 => copy_as::<u32>(src, dst),
        DataType::I64 => copy_as::<i64>(src, dst),
        DataType::U64 => copy_as::<u64>(src, dst),
    }
}

/// The kernel of Identity: the output is a copy of the input.
struct Identity;

impl OpKernel for Identity {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let input = ctx.required_input(0)?;
        let output = ctx.required_output(0, *input.shape())?;
        copy_elements(input, output)
    }
}

fn create_identity(_info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(Identity))
}

/// The kernel of Flatten: its attribute `axis`.
struct Flatten {
    axis: i64,
}

impl OpKernel for Flatten {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let input = ctx.required_input(0)?;
        let dims = input.shape().dims();
        let rank = as_i64(dims.len())?;
        // The valid axes are [-rank, rank]; a negative one counts from the end.
        let axis = if self.axis < 0 { self.axis + rank } else { self.axis };
        if axis < 0 || axis > rank {
            return Err(KernelError::Invalid(format!(
                "Flatten: axis {} is outside [-{rank}, {rank}], the rank of the input tensor must be >= axis",
                self.axis
            )));
        }
        let (rows, columns) = dims.split_at(axis as usize);
        let shape = shape_of(&[rows.iter().product(), columns.iter().product()])?;
        let output = ctx.required_output(0, shape)?;
        copy_elements(input, output)
    }
}

fn create_flatten(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(Flatten { axis: info.attr_int_or("axis", 1)? }))
}

/// Registers the kernels of the family.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    let int64: &[DataType] = &[DataType::I64];
    for &range in SHAPE_RANGES {
        registry
            .register(def("Shape", range, &[(T, &DataType::ALL), (T1, int64)]), create_shape)?;
    }
    for &range in SIZE_RANGES {
        registry.register(def("Size", range, &[(T, &DataType::ALL), (T1, int64)]), create_size)?;
    }
    for &range in IDENTITY_T_RANGES {
        registry.register(def("Identity", range, &[(T, &DataType::ALL)]), create_identity)?;
    }
    for &range in FLATTEN_RANGES {
        registry.register(def("Flatten", range, &[(T, &DataType::ALL)]), create_flatten)?;
    }
    for &range in IDENTITY_V_RANGES {
        registry.register(def("Identity", range, &[(V, &DataType::ALL)]), create_identity)?;
    }
    reshape::register(registry)?;
    bit_cast::register(registry)?;
    cast::register(registry)?;
    concat_split::register(registry)?;
    constant_of_shape::register(registry)?;
    dropout::register(registry)?;
    expand::register(registry)?;
    eye_like::register(registry)?;
    one_hot::register(registry)?;
    pad::register(registry)?;
    range::register(registry)?;
    reverse_sequence::register(registry)?;
    slice::register(registry)?;
    tile::register(registry)?;
    transpose::register(registry)?;
    trilu::register(registry)?;
    Ok(())
}

pub(crate) use concat_split::concat_shape;
pub(crate) use pad::create_dynamic as create_pad;
pub(crate) use range::create_range;
pub(crate) use trilu::create_trilu;

mod bit_cast;
mod cast;
mod concat_split;
mod constant_of_shape;
mod dropout;
mod expand;
mod eye_like;
mod one_hot;
mod pad;
mod range;
mod reshape;
mod reverse_sequence;
pub(crate) mod slice;
pub(crate) mod strided_copy;
mod tile;
mod transpose;
mod trilu;

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod bit_cast_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod cast_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod concat_split_refusal_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod concat_split_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod constant_of_shape_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod dropout_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod expand_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod eye_like_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod one_hot_refusal_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod one_hot_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod pad_refusal_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod pad_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod range_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod reshape_refusal_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod reshape_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod reverse_sequence_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod slice_refusal_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod slice_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod split_kernel_refusal_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tile_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod transpose_edges_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod transpose_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod trilu_tests;
