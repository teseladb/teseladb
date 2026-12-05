// Origin: b5fdea05104f5131fdce878d613cbfbe3dcce299cda40781794fcba18a51a15e
// Origin: 16b1a6abe6804b4dd54f7a92aca29486a3e897078d7a7f381b85336e6f46e26e
// Origin: c26dd238fa736e6cb7979d7b7e8ae977e78de4b3ecc50fcd4f596c9ceb3d4756
// Origin: 2dc252b155df5695305ff5a01f6339e49bf306391f0536f98f0753bac2f31406
//! Einsum (026 T250, FR-117), from the original's kernel on the CPU (`einsum.cc`, `einsum.h` and the preprocessor of
//! `einsum_utils/einsum_compute_preprocessor` of `core/providers/cpu/math`).
//!
//! The equation is read as the original's preprocessor reads it: spaces dropped, the subscripts of each input
//! (letters, upper case after lower case, and one ellipsis of the same number of dimensions in every input that has
//! it), each label's dimension the same in every input or 1 there (broadcast), and the output subscript given after
//! `->` or, in the implicit form, the ellipsis followed by the labels seen once in the order of their index. Each
//! element of the output is then the sum, over the labels that leave the output, of the product of the inputs'
//! elements; a label repeated in one input takes its diagonal. The original reaches the same sums through its own
//! sequence of diagonals, transposes, matrix products and reductions (`einsum_typed_compute_processor` and
//! `einsum_auxiliary_ops`), which are not translated: the sums here run in the order of the labels, and integers wrap.

use teseladb_infer::exec::{
    KernelContext, KernelError, KernelInfo, KernelRegistry, KernelRegistryError, OpKernel,
};
use teseladb_infer::tensor::{DataType, Element, TensorShape};

use super::{Range, T, def_with};

const RANGES: &[Range] = &[(12, None)];
const TYPES: &[DataType] = &[DataType::F32, DataType::F64, DataType::I64, DataType::I32];
/// Letters a subscript may hold: `a` to `z` and `A` to `Z` (`EinsumOp::num_of_letters`).
const NUM_OF_LETTERS: usize = 52;

fn invalid(message: impl Into<String>) -> KernelError {
    KernelError::Invalid(message.into())
}

/// The original's `LetterToIndex`.
fn letter_to_index(ch: u8) -> Option<usize> {
    match ch {
        b'a'..=b'z' => Some(usize::from(ch - b'a')),
        b'A'..=b'Z' => Some(26 + usize::from(ch - b'A')),
        _ => None,
    }
}

/// The equation read against the inputs' shapes: every label (letters, then the dimensions of the ellipsis) with its
/// dimension, the labels of each input in its order, and those of the output.
#[derive(Debug)]
struct Plan {
    dims: Vec<usize>,
    inputs: Vec<Vec<usize>>,
    output: Vec<usize>,
}

/// One subscript of an input read: its labels, the ellipsis marked by `None` for each of its dimensions.
fn read_subscript(
    subscript: &[u8],
    rank: usize,
    input: usize,
    ellipsis_dims: &mut Option<usize>,
) -> Result<Vec<Option<u8>>, KernelError> {
    let mut labels = Vec::with_capacity(rank);
    let mut dots = 0;
    for &ch in subscript {
        if ch == b'.' {
            dots += 1;
            if dots > 3 {
                return Err(invalid(format!(
                    "Found a '.' not part of an ellipsis in input: {input}"
                )));
            }
            if dots == 3 {
                let current = (rank + 3).checked_sub(subscript.len()).ok_or_else(|| {
                    invalid(
                        "Einsum subscripts string contains too many subscript labels when compared to the rank of \
                         the input",
                    )
                })?;
                if current != 0 {
                    match *ellipsis_dims {
                        Some(known) if known != current => {
                            return Err(invalid(
                                "Ellipsis must indicate a fixed number of dimensions across all inputs",
                            ));
                        }
                        _ => *ellipsis_dims = Some(current),
                    }
                    labels.extend(std::iter::repeat_n(None, current));
                }
            }
            continue;
        }
        if dots % 3 != 0 {
            return Err(invalid(format!("Found '.' not part of an ellipsis in input: {input}")));
        }
        if letter_to_index(ch).is_none() {
            return Err(invalid(
                "The only subscript labels allowed are lower-cased letters (a-z) and upper-cased letters (A-Z)",
            ));
        }
        labels.push(Some(ch));
        if labels.len() > rank {
            return Err(invalid(format!(
                "Einsum subscripts string contains too many subscript labels when compared to the rank of the \
                 input {input}"
            )));
        }
    }
    Ok(labels)
}

/// The original's `EinsumComputePreprocessor`: the subscripts, the broadcast dimensions and the output subscript.
fn plan(equation: &[u8], shapes: &[&TensorShape]) -> Result<Plan, KernelError> {
    let equation: Vec<u8> = equation.iter().copied().filter(|&c| c != b' ').collect();
    let text = String::from_utf8_lossy(&equation).into_owned();
    let (left, right) = match text.split_once("->") {
        Some((left, right)) => (left.to_string(), Some(right.to_string())),
        None => (text, None),
    };
    let terms: Vec<&str> = left.split(',').collect();
    if terms.len() != shapes.len() {
        return Err(invalid(
            "Number of subscripts in the input equation does not match number of input tensors",
        ));
    }
    let mut ellipsis_dims = None;
    let mut read = Vec::with_capacity(terms.len());
    for (input, (term, shape)) in terms.iter().zip(shapes).enumerate() {
        let labels = read_subscript(term.as_bytes(), shape.rank(), input, &mut ellipsis_dims)?;
        if ellipsis_dims.is_none() && labels.len() != shape.rank() {
            return Err(invalid(format!(
                "Einsum subscripts does not contain enough subscript labels and there is no ellipsis for input \
                 {input}"
            )));
        }
        read.push(labels);
    }
    let ellipsis = ellipsis_dims.unwrap_or(0);
    // Labels: the letters by their index, then the dimensions of the ellipsis.
    let mut dims: Vec<Option<usize>> = vec![None; NUM_OF_LETTERS + ellipsis];
    let mut count = [0usize; NUM_OF_LETTERS];
    let mut inputs = Vec::with_capacity(read.len());
    for (input, (labels, shape)) in read.iter().zip(shapes).enumerate() {
        let mut ids = Vec::with_capacity(labels.len());
        let mut ellipsis_seen = 0;
        for (d, label) in labels.iter().enumerate() {
            let id = match label {
                Some(ch) => {
                    let letter = letter_to_index(*ch).unwrap_or_default();
                    count[letter] += 1;
                    letter
                }
                None => {
                    ellipsis_seen += 1;
                    NUM_OF_LETTERS + ellipsis_seen - 1
                }
            };
            let dim = shape.dims()[d];
            match dims[id] {
                None => dims[id] = Some(dim),
                Some(known) if known == dim => {}
                Some(1) => dims[id] = Some(dim),
                Some(known) if dim != 1 => {
                    return Err(invalid(format!(
                        "Einsum operands could not be broadcast together. Please check input shapes/equation \
                         provided.Input shape of operand {input} is incompatible in the dimension {d}. The shape \
                         is: {shape}Another operand has a dim value of {known} in the same dimension"
                    )));
                }
                Some(_) => {}
            }
            ids.push(id);
        }
        inputs.push(ids);
    }
    let output = match right {
        Some(right) => explicit_output(right.as_bytes(), &count, ellipsis)?,
        None => {
            let mut output: Vec<usize> = (0..ellipsis).map(|i| NUM_OF_LETTERS + i).collect();
            // The original writes `'a' + index` for each letter seen once, which for an upper-case letter is no
            // letter at all; that output subscript is then refused.
            for (letter, &seen) in count.iter().enumerate() {
                if seen == 1 {
                    let ch = b'a' + u8::try_from(letter).unwrap_or(u8::MAX - b'a');
                    output.push(letter_to_index(ch).ok_or_else(|| {
                        invalid(
                            "The only subscript labels allowed are lower-cased letters (a-z) and upper-cased letters \
                             (A-Z)",
                        )
                    })?);
                }
            }
            output
        }
    };
    let dims = dims.into_iter().map(|d| d.unwrap_or(1)).collect();
    Ok(Plan { dims, inputs, output })
}

/// The output subscript of the explicit form, as the original's `CalculateOutputShape` checks it.
fn explicit_output(
    right: &[u8],
    count: &[usize],
    ellipsis: usize,
) -> Result<Vec<usize>, KernelError> {
    let mut output = Vec::new();
    let mut seen = [false; NUM_OF_LETTERS];
    let mut dots = 0;
    for &ch in right {
        if ch == b'.' {
            dots += 1;
            if dots > 3 {
                return Err(invalid(
                    "Found a '.' not part of an ellipsis in the output subscript provided",
                ));
            }
            if dots == 3 {
                output.extend((0..ellipsis).map(|i| NUM_OF_LETTERS + i));
            }
            continue;
        }
        if dots % 3 != 0 {
            return Err(invalid(
                "Found '.' not part of an ellipsis in the output subscript provided",
            ));
        }
        let letter = letter_to_index(ch).ok_or_else(|| {
            invalid("The only subscript labels allowed are lower-cased letters (a-z) and upper-cased letters (A-Z)")
        })?;
        if seen[letter] {
            return Err(invalid("Output subscript contains repeated letters"));
        }
        seen[letter] = true;
        if count[letter] == 0 {
            return Err(invalid("Output subscript contains letters not seen in the inputs"));
        }
        output.push(letter);
    }
    Ok(output)
}

/// An element of the sums: added and multiplied in its type, integers wrapping.
trait Value: Element + Copy + Default {
    fn one() -> Self;
    fn add(self, other: Self) -> Self;
    fn mul(self, other: Self) -> Self;
}

macro_rules! float {
    ($($t:ty),*) => {$(
        impl Value for $t {
            fn one() -> $t { 1.0 }
            fn add(self, other: $t) -> $t { self + other }
            fn mul(self, other: $t) -> $t { self * other }
        }
    )*};
}
macro_rules! integer {
    ($($t:ty),*) => {$(
        impl Value for $t {
            fn one() -> $t { 1 }
            fn add(self, other: $t) -> $t { self.wrapping_add(other) }
            fn mul(self, other: $t) -> $t { self.wrapping_mul(other) }
        }
    )*};
}
float!(f32, f64);
integer!(i32, i64);

/// For each input, the step of each label: its stride, the strides of a repeated label added (its diagonal), and 0
/// where the input's dimension is 1 (broadcast) or the label is not in it.
fn steps(plan: &Plan, shapes: &[&TensorShape]) -> Vec<Vec<usize>> {
    plan.inputs
        .iter()
        .zip(shapes)
        .map(|(ids, shape)| {
            let dims = shape.dims();
            let mut stride = 1;
            let mut step = vec![0usize; plan.dims.len()];
            for (d, &id) in ids.iter().enumerate().rev() {
                if dims[d] != 1 {
                    step[id] += stride;
                }
                stride *= dims[d];
            }
            step
        })
        .collect()
}

/// Every element of the output: the sum over the labels that are not in it.
fn contract<V: Value>(plan: &Plan, inputs: &[&[V]], steps: &[Vec<usize>], y: &mut [V]) {
    let reduced: Vec<usize> = (0..plan.dims.len())
        .filter(|id| !plan.output.contains(id) && plan.inputs.iter().any(|ids| ids.contains(id)))
        .collect();
    let reduced_count: usize = reduced.iter().map(|&id| plan.dims[id]).product();
    let mut out_index = vec![0usize; plan.output.len()];
    for out in y.iter_mut() {
        let base: Vec<usize> = steps
            .iter()
            .map(|step| plan.output.iter().zip(&out_index).map(|(&id, &i)| step[id] * i).sum())
            .collect();
        let mut red_index = vec![0usize; reduced.len()];
        let mut sum = V::default();
        for _ in 0..reduced_count {
            let mut product = V::one();
            for ((x, step), &b) in inputs.iter().zip(steps).zip(&base) {
                let at =
                    b + reduced.iter().zip(&red_index).map(|(&id, &i)| step[id] * i).sum::<usize>();
                product = product.mul(x[at]);
            }
            sum = sum.add(product);
            advance(&mut red_index, reduced.iter().map(|&id| plan.dims[id]));
        }
        *out = sum;
        advance(&mut out_index, plan.output.iter().map(|&id| plan.dims[id]));
    }
}

/// The next index of an odometer over `dims`, the last dimension fastest.
fn advance(index: &mut [usize], dims: impl DoubleEndedIterator<Item = usize> + ExactSizeIterator) {
    for (i, dim) in index.iter_mut().zip(dims).rev() {
        *i += 1;
        if *i < dim {
            return;
        }
        *i = 0;
    }
}

/// The kernel of Einsum.
struct Einsum {
    equation: Vec<u8>,
}

impl Einsum {
    fn run<V: Value>(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let count = ctx.input_count();
        if count == 0 {
            return Err(invalid("Einsum op: There must be atleast one input"));
        }
        let tensors = (0..count).map(|i| ctx.required_input(i)).collect::<Result<Vec<_>, _>>()?;
        let shapes: Vec<&TensorShape> = tensors.iter().map(|t| t.shape()).collect();
        let plan = plan(&self.equation, &shapes)?;
        let out_dims: Vec<usize> = plan.output.iter().map(|&id| plan.dims[id]).collect();
        let shape = TensorShape::new(&out_dims).map_err(|e| KernelError::Tensor(e.into()))?;
        let inputs = tensors.iter().map(|t| t.as_slice::<V>()).collect::<Result<Vec<_>, _>>()?;
        let steps = steps(&plan, &shapes);
        let y = ctx.required_output(0, shape)?.as_mut_slice::<V>()?;
        if y.is_empty() {
            return Ok(());
        }
        contract(&plan, &inputs, &steps, y);
        Ok(())
    }
}

impl OpKernel for Einsum {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        match ctx.required_input(0)?.dtype() {
            DataType::F32 => self.run::<f32>(ctx),
            DataType::F64 => self.run::<f64>(ctx),
            DataType::I32 => self.run::<i32>(ctx),
            DataType::I64 => self.run::<i64>(ctx),
            other => Err(invalid(format!("Einsum: type {other} is not supported"))),
        }
    }
}

fn create(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    let equation =
        info.attr_string("equation").map_err(|_| invalid("Missing 'equation' attribute"))?.to_vec();
    Ok(Box::new(Einsum { equation }))
}

/// Registers the kernel of Einsum.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    for &range in RANGES {
        registry.register(def_with("Einsum", range, &[(T, TYPES)]), create)?;
    }
    Ok(())
}
