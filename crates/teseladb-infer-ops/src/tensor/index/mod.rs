//! The index-selection operators (026 T246, FR-117), from the original's kernels on the CPU
//! (`core/providers/cpu/tensor`, `math` for TopK and `llm` for TensorScatter): the gathers in `gather`, the scatters in
//! `scatter`, Compress, NonZero and Unique in `select`, and TopK in `top_k`. ArgMax and ArgMin, whose kernels the
//! original keeps with the reductions, are in `reduction`.
//!
//! An index counts from the end of its axis when negative; one outside `[-dim, dim)` fails the job with the original's
//! reason, before anything is written. The kernels are registered as the original registers them, by operator and
//! version range, for the element types of contracts/graph-runtime.md the original takes; strings and 16-bit floats
//! stay out with their types.

use teseladb_infer::exec::{KernelDef, KernelError, KernelRegistry, KernelRegistryError};
use teseladb_infer::tensor::{DataType, Tensor, TensorError, TensorShape};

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
/// The type constraint of the indices input.
const TIND: &str = "Tind";
/// The two index types the original's kernels take.
const INDEX_TYPES: &[DataType] = &[DataType::I32, DataType::I64];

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

/// The original's `HandleNegativeAxis`: `axis` counted from the end when negative, refused outside `[-rank, rank)`.
fn handle_negative_axis(axis: i64, rank: usize) -> Result<usize, KernelError> {
    let rank = as_i64(rank)?;
    if axis < -rank || axis > rank - 1 {
        return Err(KernelError::Invalid(format!(
            "axis {axis} is not in valid range [-{rank},{}]",
            rank - 1
        )));
    }
    Ok((if axis < 0 { axis + rank } else { axis }) as usize)
}

/// The elements of an int32 or int64 tensor of indices, as int64.
fn indices_of(indices: &Tensor<'_>) -> Result<Vec<i64>, KernelError> {
    match indices.dtype() {
        DataType::I32 => Ok(indices.as_slice::<i32>()?.iter().map(|&i| i64::from(i)).collect()),
        DataType::I64 => Ok(indices.as_slice::<i64>()?.to_vec()),
        _ => Err(KernelError::Invalid("Indices type is not supported.".into())),
    }
}

/// Copies the elements of `src` into `dst`, of the same element type and number of elements.
fn layout_copy(src: &Tensor<'_>, dst: &mut Tensor<'static>) -> Result<(), KernelError> {
    with_element!(src.dtype(), E => {
        dst.as_mut_slice::<E>()?.copy_from_slice(src.as_slice::<E>()?);
        Ok(())
    })
}

/// `dims` as the original prints a shape: `{d0,d1,...}`.
fn shape_text(dims: &[usize]) -> String {
    let dims: Vec<String> = dims.iter().map(ToString::to_string).collect();
    format!("{{{}}}", dims.join(","))
}

/// Registers the kernels of the family.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    gather::register(registry)?;
    scatter::register(registry)?;
    select::register(registry)?;
    top_k::register(registry)?;
    Ok(())
}

pub(crate) use gather::create_gather_nd;

mod gather;
mod scatter;
mod select;
mod top_k;

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod gather_refusal_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod scatter_refusal_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod scatter_type_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod top_k_refusal_tests;
