// Origin: b5fdea05104f5131fdce878d613cbfbe3dcce299cda40781794fcba18a51a15e
// Origin: 16b1a6abe6804b4dd54f7a92aca29486a3e897078d7a7f381b85336e6f46e26e
// Origin: c26dd238fa736e6cb7979d7b7e8ae977e78de4b3ecc50fcd4f596c9ceb3d4756
// Origin: 2dc252b155df5695305ff5a01f6339e49bf306391f0536f98f0753bac2f31406
//! Einsum (026 T250, FR-117), from the original's kernel on the CPU (`einsum.cc`, `einsum.h` and the preprocessor of
//! `einsum_utils/einsum_compute_preprocessor` of `core/providers/cpu/math`).
//!
//! The equation is read as the original's preprocessor reads it: spaces dropped, the subscripts of each input
//! (letters, and one ellipsis of the same number of dimensions in every input that has it), each label numbered in
//! the order it is first seen, after the dimensions of the ellipsis, each label's dimension the same in every input or
//! 1 there (broadcast), and the output subscript given after `->` or, in the implicit form, the ellipsis followed by
//! the letters seen once in alphabetical order. Each input is then homogenized: the diagonal of a label repeated in it
//! taken, its axes put in the order of the labels and a dimension of 1 for each label it lacks. The computation that
//! follows, pair by pair of operands, is that of [`super::einsum_typed_compute_processor`].

use std::borrow::Cow;

use teseladb_infer::exec::{
    KernelContext, KernelError, KernelInfo, KernelRegistry, KernelRegistryError, OpKernel, Parallel,
};
use teseladb_infer::tensor::{DataType, TensorError, TensorShape};
use teseladb_infer_math::platform::FloatKernel;

use super::einsum_auxiliary_ops::{Operand, Value, diagonal, is_transpose_required, transpose};
use super::einsum_typed_compute_processor::EinsumTypedComputeProcessor;
use super::{Range, T, def_with};

const RANGES: &[Range] = &[(12, None)];
const TYPES: &[DataType] = &[DataType::F32, DataType::F64, DataType::I64, DataType::I32];
/// Letters a subscript may hold: `a` to `z` and `A` to `Z` (`EinsumOp::num_of_letters`).
const NUM_OF_LETTERS: usize = 52;
/// The label of the subscripts that marks a dimension of the ellipsis before its labels are numbered.
const ELLIPSIS: usize = NUM_OF_LETTERS;
const LETTERS_ONLY: &str =
    "The only subscript labels allowed are lower-cased letters (a-z) and upper-cased letters (A-Z)";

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

/// The original's `EinsumEquationPreprocessor`: the equation without spaces, split into the subscripts of the inputs
/// and, in the explicit form, that of the output.
struct EinsumEquationPreprocessor {
    left_equation_split: Vec<Vec<u8>>,
    right_equation: Vec<u8>,
    is_explicit: bool,
}

impl EinsumEquationPreprocessor {
    fn new(equation: &[u8]) -> EinsumEquationPreprocessor {
        let equation: Vec<u8> = equation.iter().copied().filter(|&c| c != b' ').collect();
        let mid = equation.windows(2).position(|w| w == b"->");
        let (left, right, is_explicit) = match mid {
            Some(mid) => (&equation[..mid], equation[mid + 2..].to_vec(), true),
            None => (&equation[..], Vec::new(), false),
        };
        let left_equation_split = left.split(|&c| c == b',').map(<[u8]>::to_vec).collect();
        EinsumEquationPreprocessor { left_equation_split, right_equation: right, is_explicit }
    }
}

/// The original's `EinsumComputePreprocessor`: the labels of the equation against the inputs' shapes, the output's
/// shape and the homogenized inputs.
pub(super) struct EinsumComputePreprocessor<'a, V: Value> {
    num_of_ellipsis_dims: usize,
    letter_to_count: [usize; NUM_OF_LETTERS],
    letter_to_index: [Option<usize>; NUM_OF_LETTERS],
    subscript_indices_to_dim_value: Vec<Option<usize>>,
    input_subscript_indices: Vec<Vec<usize>>,
    /// The number of labels, those of the ellipsis included.
    pub(super) num_subscript_indices: usize,
    /// For each label, the last input it is seen in, or `None` when it is in the output.
    pub(super) subscript_indices_to_last_input: Vec<Option<usize>>,
    /// For each label, its axis in the output, or `None` when it is summed away.
    pub(super) subscript_indices_to_output_indices: Vec<Option<usize>>,
    /// The output's dimensions.
    pub(super) output_dims: Vec<usize>,
    /// For each label, its dimension once the inputs are checked against each other: every input has it there or 1.
    pub(super) label_dims: Vec<usize>,
    /// Each input homogenized: its elements (preprocessed or as given) with one dimension for each label.
    pub(super) inputs: Vec<Operand<'a, V>>,
    /// Whether an input has no element.
    pub(super) has_empty_input: bool,
}

impl<'a, V: Value> EinsumComputePreprocessor<'a, V> {
    /// The original's `Run`: the five steps of the preprocessor.
    fn run(
        equation: &EinsumEquationPreprocessor,
        inputs: &[(&'a [V], &TensorShape)],
    ) -> Result<EinsumComputePreprocessor<'a, V>, KernelError> {
        let mut pre = EinsumComputePreprocessor {
            num_of_ellipsis_dims: 0,
            letter_to_count: [0; NUM_OF_LETTERS],
            letter_to_index: [None; NUM_OF_LETTERS],
            subscript_indices_to_dim_value: Vec::new(),
            input_subscript_indices: Vec::new(),
            num_subscript_indices: 0,
            subscript_indices_to_last_input: Vec::new(),
            subscript_indices_to_output_indices: Vec::new(),
            output_dims: Vec::new(),
            label_dims: Vec::new(),
            inputs: Vec::new(),
            has_empty_input: inputs.iter().any(|(_, shape)| shape.dims().contains(&0)),
        };
        pre.process_subscripts(equation, inputs)?;
        pre.post_process_broadcasted_dims(inputs)?;
        let right_equation = pre.parse_or_create_output_subscript(equation)?;
        pre.calculate_output_shape(&right_equation)?;
        pre.preprocess_inputs(inputs)?;
        pre.label_dims =
            pre.subscript_indices_to_dim_value.iter().map(|d| d.unwrap_or(1)).collect();
        Ok(pre)
    }

    /// The original's `ProcessSubscripts`.
    fn process_subscripts(
        &mut self,
        equation: &EinsumEquationPreprocessor,
        inputs: &[(&'a [V], &TensorShape)],
    ) -> Result<(), KernelError> {
        if equation.left_equation_split.len() != inputs.len() {
            return Err(invalid(
                "Number of subscripts in the input equation does not match number of input tensors",
            ));
        }
        for (input_index, (subscript, (_, shape))) in
            equation.left_equation_split.iter().zip(inputs).enumerate()
        {
            let dims = shape.dims();
            let rank = dims.len();
            let mut dim_counter = 0usize;
            let mut current_subscript_indices = Vec::with_capacity(rank);
            let mut is_in_middle_of_ellipsis = false;
            let mut ellipsis_char_count = 0;
            for &subscript_label in subscript {
                if subscript_label == b'.' {
                    is_in_middle_of_ellipsis = true;
                    ellipsis_char_count += 1;
                    if ellipsis_char_count > 3 {
                        return Err(invalid(format!(
                            "Found a '.' not part of an ellipsis in input: {input_index}"
                        )));
                    }
                    if ellipsis_char_count == 3 {
                        is_in_middle_of_ellipsis = false;
                        let current = (rank + 3).checked_sub(subscript.len()).ok_or_else(|| {
                            invalid(
                                "Einsum subscripts string contains too many subscript labels when compared to \
                                 the rank of the input",
                            )
                        })?;
                        if current != 0 {
                            if self.num_of_ellipsis_dims != 0 {
                                if self.num_of_ellipsis_dims != current {
                                    return Err(invalid(
                                        "Ellipsis must indicate a fixed number of dimensions across all inputs",
                                    ));
                                }
                            } else {
                                self.num_of_ellipsis_dims = current;
                            }
                            current_subscript_indices
                                .extend(std::iter::repeat_n(ELLIPSIS, self.num_of_ellipsis_dims));
                            dim_counter += self.num_of_ellipsis_dims;
                        }
                    }
                    continue;
                }
                if is_in_middle_of_ellipsis {
                    return Err(invalid(format!(
                        "Found '.' not part of an ellipsis in input: {input_index}"
                    )));
                }
                let letter_index =
                    letter_to_index(subscript_label).ok_or_else(|| invalid(LETTERS_ONLY))?;
                let too_many = || {
                    invalid(format!(
                        "Einsum subscripts string contains too many subscript labels when compared to the rank \
                         of the input {input_index}"
                    ))
                };
                let dim_value = *dims.get(dim_counter).ok_or_else(too_many)?;
                let mapped_index = match self.letter_to_index[letter_index] {
                    None => {
                        let index = self.num_subscript_indices;
                        self.num_subscript_indices += 1;
                        self.letter_to_index[letter_index] = Some(index);
                        self.subscript_indices_to_dim_value.push(Some(dim_value));
                        self.subscript_indices_to_last_input.push(Some(input_index));
                        index
                    }
                    Some(index) => {
                        self.subscript_indices_to_last_input[index] = Some(input_index);
                        let known = &mut self.subscript_indices_to_dim_value[index];
                        if *known != Some(dim_value) {
                            if *known == Some(1) {
                                *known = Some(dim_value);
                            } else if dim_value != 1 {
                                return Err(invalid(format!(
                                    "Einsum operands could not be broadcast together. Please check input \
                                     shapes/equation provided.Input shape of operand {input_index} is \
                                     incompatible in the dimension {dim_counter}. The shape is: {shape}Another \
                                     operand has a dim value of {} in the same dimension",
                                    known.unwrap_or_default()
                                )));
                            }
                        }
                        index
                    }
                };
                self.letter_to_count[letter_index] += 1;
                current_subscript_indices.push(mapped_index);
                dim_counter += 1;
                if dim_counter > rank {
                    return Err(too_many());
                }
            }
            if self.num_of_ellipsis_dims == 0 && dim_counter != rank {
                return Err(invalid(format!(
                    "Einsum subscripts does not contain enough subscript labels and there is no ellipsis for \
                     input {input_index}"
                )));
            }
            self.input_subscript_indices.push(current_subscript_indices);
        }
        Ok(())
    }

    /// The original's `PostProcessBroadcastedDims`: the dimensions of the ellipsis become the first labels.
    fn post_process_broadcasted_dims(
        &mut self,
        inputs: &[(&'a [V], &TensorShape)],
    ) -> Result<(), KernelError> {
        let ellipsis = self.num_of_ellipsis_dims;
        if ellipsis == 0 {
            return Ok(());
        }
        self.num_subscript_indices += ellipsis;
        for index in self.letter_to_index.iter_mut().flatten() {
            *index += ellipsis;
        }
        let mut last_input = vec![None; ellipsis];
        last_input.append(&mut self.subscript_indices_to_last_input);
        self.subscript_indices_to_last_input = last_input;
        let mut dim_value = vec![None; ellipsis];
        dim_value.append(&mut self.subscript_indices_to_dim_value);
        self.subscript_indices_to_dim_value = dim_value;
        for (i, (indices, (_, shape))) in
            self.input_subscript_indices.iter_mut().zip(inputs).enumerate()
        {
            let dims = shape.dims();
            let mut num_broadcasted_indices = 0;
            for (dim_iter, value) in indices.iter_mut().enumerate() {
                if *value != ELLIPSIS {
                    *value += ellipsis;
                    continue;
                }
                *value = num_broadcasted_indices;
                self.subscript_indices_to_last_input[num_broadcasted_indices] = Some(i);
                let known = &mut self.subscript_indices_to_dim_value[num_broadcasted_indices];
                match *known {
                    None => *known = Some(dims[dim_iter]),
                    Some(v) if v == dims[dim_iter] => {}
                    Some(1) => *known = Some(dims[dim_iter]),
                    Some(_) if dims[dim_iter] != 1 => {
                        return Err(invalid(
                            "The broadcasted dimensions of the inputs are incompatible",
                        ));
                    }
                    Some(_) => {}
                }
                num_broadcasted_indices += 1;
            }
        }
        Ok(())
    }

    /// The original's `ParseOrCreateOutputSubscript`: the output subscript given, or that of the implicit form.
    fn parse_or_create_output_subscript(
        &self,
        equation: &EinsumEquationPreprocessor,
    ) -> Result<Vec<u8>, KernelError> {
        if equation.is_explicit {
            if self.num_of_ellipsis_dims > 0
                && !equation.right_equation.windows(3).any(|w| w == b"...")
            {
                return Err(invalid(
                    "Inputs have ellipses in them but the provided output subscript does not contain an ellipsis",
                ));
            }
            return Ok(equation.right_equation.clone());
        }
        let mut output = Vec::new();
        if self.num_of_ellipsis_dims > 0 {
            output.extend_from_slice(b"...");
        }
        // As the original, `'a' + index` for each letter seen once, which for an upper-case letter is no letter.
        for (iter, &count) in self.letter_to_count.iter().enumerate() {
            if count == 1 {
                output.push(b'a'.saturating_add(u8::try_from(iter).unwrap_or(u8::MAX)));
            }
        }
        Ok(output)
    }

    /// The original's `CalculateOutputShape`.
    fn calculate_output_shape(&mut self, right_equation: &[u8]) -> Result<(), KernelError> {
        let mut is_in_middle_of_ellipsis = false;
        let mut ellipsis_char_count = 0;
        self.subscript_indices_to_output_indices = vec![None; self.num_subscript_indices];
        let mut output_letter_to_count = [0usize; NUM_OF_LETTERS];
        let mut output_dim_counter = 0;
        for &subscript_label in right_equation {
            if subscript_label == b'.' {
                is_in_middle_of_ellipsis = true;
                ellipsis_char_count += 1;
                if ellipsis_char_count > 3 {
                    return Err(invalid(
                        "Found a '.' not part of an ellipsis in the output subscript provided",
                    ));
                }
                if ellipsis_char_count == 3 {
                    is_in_middle_of_ellipsis = false;
                    for i in 0..self.num_of_ellipsis_dims {
                        self.output_dims.push(self.subscript_indices_to_dim_value[i].unwrap_or(1));
                        self.subscript_indices_to_last_input[i] = None;
                        self.subscript_indices_to_output_indices[i] = Some(output_dim_counter);
                        output_dim_counter += 1;
                    }
                }
                continue;
            }
            if is_in_middle_of_ellipsis {
                return Err(invalid(
                    "Found '.' not part of an ellipsis in the output subscript provided",
                ));
            }
            let letter_index =
                letter_to_index(subscript_label).ok_or_else(|| invalid(LETTERS_ONLY))?;
            if output_letter_to_count[letter_index] != 0 {
                return Err(invalid("Output subscript contains repeated letters"));
            }
            output_letter_to_count[letter_index] += 1;
            let mapped_index = self.letter_to_index[letter_index].ok_or_else(|| {
                invalid("Output subscript contains letters not seen in the inputs")
            })?;
            self.output_dims.push(self.subscript_indices_to_dim_value[mapped_index].unwrap_or(1));
            self.subscript_indices_to_last_input[mapped_index] = None;
            self.subscript_indices_to_output_indices[mapped_index] = Some(output_dim_counter);
            output_dim_counter += 1;
        }
        Ok(())
    }

    /// The original's `PreprocessInputs`: each input with the diagonals of its repeated labels, its axes in the order
    /// of the labels and a dimension for each label.
    fn preprocess_inputs(&mut self, inputs: &[(&'a [V], &TensorShape)]) -> Result<(), KernelError> {
        for ((data, shape), indices) in inputs.iter().zip(&self.input_subscript_indices) {
            let input_dims = shape.dims();
            if input_dims.len() != indices.len() {
                return Err(invalid(
                    "Rank of the input must match number of subscript labels corresponding to the input",
                ));
            }
            let mut preprocessed: Option<Operand<'static, V>> = None;
            let mut subscript_indices_to_input_index = vec![None; self.num_subscript_indices];
            let mut homogenized_input_dims = vec![1usize; self.num_subscript_indices];
            let mut dim_index_in_preprocessed_input = 0;
            for (dim_index_in_original_input, &subscript_index) in indices.iter().enumerate() {
                match subscript_indices_to_input_index[subscript_index] {
                    None => {
                        subscript_indices_to_input_index[subscript_index] =
                            Some(dim_index_in_preprocessed_input);
                        dim_index_in_preprocessed_input += 1;
                        homogenized_input_dims[subscript_index] =
                            input_dims[dim_index_in_original_input];
                    }
                    Some(first) => {
                        let (source, dims): (&[V], &[usize]) = match &preprocessed {
                            Some(p) => (&p.data, &p.dims),
                            None => (data, input_dims),
                        };
                        preprocessed =
                            Some(diagonal(source, dims, first, dim_index_in_preprocessed_input)?);
                    }
                }
            }
            let permutation: Vec<usize> =
                subscript_indices_to_input_index.iter().flatten().copied().collect();
            let (source, dims): (&[V], &[usize]) = match &preprocessed {
                Some(p) => (&p.data, &p.dims),
                None => (data, input_dims),
            };
            if is_transpose_required(dims.len(), &permutation)? {
                preprocessed = Some(transpose(source, dims, &permutation)?);
            }
            let operand = match preprocessed {
                Some(p) => Operand { data: p.data, dims: homogenized_input_dims },
                None => Operand { data: Cow::Borrowed(*data), dims: homogenized_input_dims },
            };
            self.inputs.push(operand);
        }
        Ok(())
    }
}

/// Einsum of `equation` over `inputs`, on the job's threads: the output's dimensions and elements.
///
/// # Errors
///
/// [`KernelError`] for an equation the inputs do not fit.
pub(crate) fn einsum<V: Value>(
    equation: &[u8],
    inputs: &[(&[V], &TensorShape)],
    parallel: &dyn Parallel,
    kernel: FloatKernel,
) -> Result<(Vec<usize>, Vec<V>), KernelError> {
    let equation = EinsumEquationPreprocessor::new(equation);
    let preprocessor = EinsumComputePreprocessor::run(&equation, inputs)?;
    let processor = EinsumTypedComputeProcessor { parallel, kernel, preprocessor: &preprocessor };
    let output = processor.run()?;
    Ok((preprocessor.output_dims, output))
}

/// The calls of the matrix product of Einsum on this thread.
#[cfg(test)]
pub(crate) fn mat_mul_calls() -> usize {
    super::einsum_auxiliary_ops::MAT_MUL_CALLS.with(std::cell::Cell::get)
}

/// The kernel of Einsum.
struct Einsum {
    equation: Vec<u8>,
    kernel: FloatKernel,
}

impl Einsum {
    fn run<V: Value>(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let count = ctx.input_count();
        if count == 0 {
            return Err(invalid("Einsum op: There must be atleast one input"));
        }
        let tensors = (0..count).map(|i| ctx.required_input(i)).collect::<Result<Vec<_>, _>>()?;
        let inputs = tensors
            .iter()
            .map(|t| Ok((t.as_slice::<V>()?, t.shape())))
            .collect::<Result<Vec<_>, KernelError>>()?;
        let parallel = ctx.parallel();
        let (dims, output) = einsum(&self.equation, &inputs, parallel, self.kernel)?;
        let shape =
            TensorShape::new(&dims).map_err(TensorError::from).map_err(KernelError::Tensor)?;
        let y = ctx.required_output(0, shape)?.as_mut_slice::<V>()?;
        y.copy_from_slice(&output);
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
            other => Err(invalid(format!(
                "Einsum op: An implementation for the input type {other} is not supported yet"
            ))),
        }
    }

    fn math_kernels(&self) -> (Option<&'static str>, Option<&'static str>) {
        (Some(self.kernel.name()), None)
    }
}

fn create(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    let equation =
        info.attr_string("equation").map_err(|_| invalid("Missing 'equation' attribute"))?.to_vec();
    Ok(Box::new(Einsum { equation, kernel: crate::cpu::float_kernel(info) }))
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
